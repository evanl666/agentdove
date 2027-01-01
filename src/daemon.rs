use std::{os::unix::io::AsRawFd, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use iroh::{Endpoint, endpoint::presets, protocol::Router};
use tracing::{info, warn};

use crate::{
    api,
    config::{self, Paths},
    ipc::{self, CtlResp},
    node::{Handler, Node, prune_backups},
    proto::ALPN,
    store::Store,
};

/// Holds an exclusive lock on the daemon lock file for the process lifetime.
struct DaemonLock(#[allow(dead_code)] std::fs::File);

async fn acquire_lock(paths: &Paths) -> Result<DaemonLock> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.lock())?;
    // A previous daemon may still be shutting down; give it time to exit.
    for _ in 0..100 {
        if ipc::daemon_running(paths).await {
            break;
        }
        // SAFETY: valid fd owned by `f`.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            // Our pid, so a daemon that cannot be reached can be named.
            use std::io::Write;
            let mut f = f;
            let _ = f.set_len(0);
            let _ = write!(f, "{}", std::process::id());
            return Ok(DaemonLock(f));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("{ALREADY_RUNNING} for {}", paths.home.display())
}

pub const ALREADY_RUNNING: &str = "another agentdove daemon is already running";

pub async fn run(paths: Paths) -> Result<()> {
    paths.ensure()?;
    let _lock = match acquire_lock(&paths).await {
        Ok(l) => l,
        // Exit successfully so service managers (launchd KeepAlive) do not
        // keep restarting a duplicate.
        Err(e) if e.to_string().starts_with(ALREADY_RUNNING) => {
            eprintln!("{e}");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let cfg = config::load_config(&paths)?;
    let key = config::load_or_create_key(&paths)?;
    let store = Store::open(&paths.db()).with_context(|| format!("opening {}", paths.db().display()))?;
    sweep_temps(&store);
    prune_backups(&paths, 14 * 86400);

    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(key)
        .alpns(vec![ALPN.to_vec()]);
    let relays = cfg.relay_urls()?;
    let relay_count = if relays.is_empty() { iroh::RelayMode::Default.relay_map().len() } else { relays.len() };
    if !relays.is_empty() {
        info!("using custom relays: {relays:?}");
        builder = builder.relay_mode(iroh::RelayMode::custom(relays));
    }
    if std::env::var_os("AGENTDOVE_RELAY_ONLY").is_some() {
        // Test aid: force traffic through the relay, as between two NATed machines.
        builder = builder.clear_ip_transports();
    }
    // Networks whose only way out is an HTTP(S) proxy: reach relays through it.
    let (proxy, proxy_warnings) = config::proxy(&cfg);
    for w in &proxy_warnings {
        warn!("{w}");
    }
    if let Some((url, source)) = &proxy {
        info!("reaching relays through the proxy from {source}");
        builder = builder.proxy_url(url.clone());
    }
    let endpoint = builder.bind().await.context("starting network endpoint")?;
    let node = Arc::new(Node::new(paths.clone(), cfg.name.clone(), endpoint.clone(), store));
    let router = Router::builder(endpoint.clone())
        .accept(ALPN, Handler(node.clone()))
        .spawn();
    info!("agentdove node '{}' id {}", node.name, node.id());

    let listener = ipc::bind(&paths.socket())?;
    let mut ipc_task = tokio::spawn(serve_ipc(listener, node.clone()));
    // If the socket file disappears (deleted by hand or a cleanup tool), bind
    // it again: otherwise the daemon keeps running but nothing can reach or
    // stop it.
    let watchdog = {
        let node = node.clone();
        let sock = paths.socket();
        tokio::spawn(async move {
            use std::os::unix::fs::MetadataExt;
            let id = |p: &std::path::Path| std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()));
            let mut bound = id(&sock);
            let mut warned = false;
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if id(&sock).is_some() && id(&sock) == bound {
                    continue;
                }
                match ipc::bind(&sock) {
                    Ok(l) => {
                        warn!("the control socket {} was removed; recreated it", sock.display());
                        ipc_task.abort();
                        ipc_task = tokio::spawn(serve_ipc(l, node.clone()));
                        bound = id(&sock);
                        warned = false;
                    }
                    Err(e) if !warned => {
                        warn!("could not recreate the control socket: {e:#}");
                        warned = true;
                    }
                    Err(_) => {}
                }
            }
        })
    };

    tokio::spawn(node.clone().outbox_loop());
    tokio::spawn(node.clone().mirror_loop());
    tokio::spawn(node.clone().responder_loop());
    tokio::spawn(node.clone().relay_guard(relay_count));
    {
        let ep = endpoint.clone();
        tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_secs(60), ep.online()).await.is_err() {
                warn!("not connected to a relay yet; peers outside your network may not reach you");
            } else {
                info!("online via relay");
            }
        });
    }
    node.outbox_kick.notify_one();

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // A closed terminal (SIGHUP) stops cleanly too, instead of killing the
    // daemon mid-transfer.
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        _ = hup.recv() => {}
        _ = node.shutdown.notified() => {}
    }
    info!("shutting down");
    watchdog.abort();
    let _ = std::fs::remove_file(paths.socket());
    let _ = tokio::time::timeout(Duration::from_secs(5), router.shutdown()).await;
    Ok(())
}

/// Answers local CLI / MCP requests on one listening socket.
async fn serve_ipc(listener: tokio::net::UnixListener, node: Arc<Node>) {
    let my_uid = unsafe { libc::getuid() };
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            continue;
        };
        // Defense in depth on top of the 0600 socket permissions.
        match stream.peer_cred() {
            Ok(c) if c.uid() == my_uid => {}
            _ => continue,
        }
        let node = node.clone();
        tokio::spawn(async move {
            let resp = match ipc::read_request(&mut stream).await {
                Ok(ctl) => match if ctl.cancellable() {
                    let fd = stream.as_raw_fd();
                    tokio::select! {
                        r = api::handle(&node, ctl) => r,
                        _ = client_gone(fd) => return,
                    }
                } else {
                    api::handle(&node, ctl).await
                } {
                    Ok(data) => CtlResp { ok: true, data, error: None },
                    Err(e) => CtlResp {
                        ok: false,
                        data: serde_json::Value::Null,
                        // Defense in depth: never pass control characters on.
                        error: Some(crate::proto::clean_text(&format!("{e:#}"), 2000)),
                    },
                },
                Err(e) => CtlResp {
                    ok: false,
                    data: serde_json::Value::Null,
                    error: Some(format!("bad request: {e:#}")),
                },
            };
            use tokio::io::AsyncWriteExt;
            if let Ok(buf) = serde_json::to_vec(&resp) {
                let _ = stream.write_all(&buf).await;
                let _ = stream.shutdown().await;
            }
        });
    }
}

/// Deletes temp files a crashed run left behind (uploads into shares, saves),
/// recorded while they were written. Only our own `.agentdove-tmp-*` files.
fn sweep_temps(store: &Store) {
    for p in store.take_temps().unwrap_or_default() {
        let p = std::path::Path::new(&p);
        let ours = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".agentdove-tmp-"));
        // The path was recorded with its folder's real (canonical) path: if a
        // folder on the way has since been moved or replaced by a link, the
        // name may now point at someone else's file. Leave it alone.
        let same_folder = p
            .parent()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .is_some_and(|real| Some(real.as_path()) == p.parent());
        if !same_folder {
            if ours {
                warn!("not removing {}: its folder was moved or replaced since the crash", p.display());
            }
            continue;
        }
        if ours && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) {
            match std::fs::remove_file(p) {
                Ok(()) => info!("removed {} left by an interrupted transfer", p.display()),
                Err(e) => warn!("could not remove {}: {e}", p.display()),
            }
        }
    }
}

/// Resolves once the IPC client has gone away entirely (exited, killed,
/// Ctrl-C). Clients half-close after sending their request, so EOF alone
/// means nothing; a full close shows as POLLHUP (macOS and Linux).
async fn client_gone(fd: std::os::unix::io::RawFd) {
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut p = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
        // SAFETY: one valid pollfd for an open socket, zero timeout.
        let n = unsafe { libc::poll(&mut p, 1, 0) };
        if n > 0 && p.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return;
        }
    }
}
