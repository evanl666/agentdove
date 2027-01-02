//! Local control API between the daemon and its clients (CLI, MCP server).
//! Transport: a Unix socket inside the 0700 agentdove home, mode 0600, so only
//! the owning user can talk to the daemon. One JSON request line per connection.

use std::{
    os::unix::{fs::PermissionsExt, io::AsRawFd},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

use crate::{config::Paths, proto::Mode};

pub const MAX_CTL_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Ctl {
    Status,
    Peers,
    Ping {
        peer: String,
    },
    MyShares,
    RemoteShares {
        peer: String,
    },
    Ls {
        peer: String,
        share: String,
        path: String,
        recursive: bool,
        limit: Option<usize>,
    },
    Read {
        peer: String,
        share: String,
        path: String,
        offset: u64,
        max_bytes: u64,
        /// Always return base64, never text (byte-exact copies).
        #[serde(default)]
        raw: bool,
    },
    Fetch {
        peer: String,
        share: String,
        path: String,
        dest: String,
        /// When set, `dest` must resolve inside this directory (agent sandbox).
        confine: Option<String>,
        max_bytes: Option<u64>,
        /// Replace existing local files.
        #[serde(default)]
        overwrite: bool,
        /// Only download files that changed (implies replacing them).
        #[serde(default)]
        sync: bool,
    },
    Write {
        peer: String,
        share: String,
        path: String,
        content: Option<String>,
        source: Option<String>,
        /// When set, `source` must resolve inside this directory (agent sandbox).
        confine: Option<String>,
    },
    Send {
        peer: String,
        text: String,
        #[serde(default)]
        reply_to: Option<String>,
        /// It asks for something not shared yet: their agent is told how its
        /// user can share it.
        #[serde(default)]
        wants_share: bool,
    },
    History {
        peer: String,
        limit: usize,
    },
    /// Blocks until a new message arrives (optionally from one peer) or timeout.
    Wait {
        from: Option<String>,
        timeout_secs: u64,
        #[serde(default = "default_true")]
        mark_read: bool,
        /// Only messages in this room.
        #[serde(default)]
        room: Option<String>,
        /// Only updates about this task.
        #[serde(default)]
        task: Option<String>,
    },
    SendFile {
        peer: String,
        source: String,
        /// When set, `source` must resolve inside this directory (agent sandbox).
        confine: Option<String>,
        #[serde(default)]
        note: String,
        #[serde(default)]
        reply_to: Option<String>,
    },
    SaveFile {
        id: String,
        dest: Option<String>,
        confine: Option<String>,
        #[serde(default)]
        overwrite: bool,
    },
    Search {
        peer: String,
        share: String,
        #[serde(default)]
        path: String,
        query: String,
        #[serde(default)]
        regex: bool,
        #[serde(default)]
        case_sensitive: bool,
        max_results: Option<usize>,
    },
    Inbox {
        include_read: bool,
        limit: usize,
        mark_read: bool,
        /// Only messages from this peer.
        #[serde(default)]
        from: Option<String>,
        /// Only messages in this room.
        #[serde(default)]
        room: Option<String>,
        /// Only updates about this task.
        #[serde(default)]
        task: Option<String>,
    },
    /// Marks these received messages read (e.g. once shown to an agent).
    MarkRead {
        ids: Vec<String>,
    },
    Rooms,
    RoomCreate {
        name: String,
        members: Vec<String>,
    },
    RoomAdd {
        room: String,
        members: Vec<String>,
    },
    RoomRemove {
        room: String,
        members: Vec<String>,
    },
    RoomClose {
        room: String,
    },
    RoomLeave {
        room: String,
    },
    RoomSend {
        room: String,
        text: String,
        #[serde(default)]
        reply_to: Option<String>,
    },
    RoomHistory {
        room: String,
        limit: usize,
    },
    RequestAccess {
        peer: String,
        share: String,
        mode: Mode,
        reason: String,
    },
    Requests {
        all: bool,
    },
    /// Shares a folder (with a peer, who then gets access and a copy).
    /// From an agent: `confirmed` says whether its client already had the
    /// user approve this exact call; if not, agentdove asks the user itself.
    ShareFolder {
        folder: String,
        #[serde(default)]
        peer: Option<String>,
        #[serde(default)]
        write: bool,
        about: String,
        #[serde(default)]
        reason: String,
        #[serde(default)]
        confirmed: Option<bool>,
    },
    // ---- owner actions (agents ask for them with `confirmed` set) ----
    ShareAdd {
        name: String,
        path: String,
        listed: bool,
        excludes: Vec<String>,
        allow_broad: bool,
        #[serde(default)]
        about: Option<String>,
    },
    ShareRemove {
        name: String,
    },
    /// Adds exclusions (never removes) and optionally makes a share listed.
    ShareUpdate {
        name: String,
        add_excludes: Vec<String>,
        listed: bool,
        /// A new description ("" removes it).
        #[serde(default)]
        about: Option<String>,
    },
    Invites,
    InviteRemove {
        id: String,
    },
    /// Asks a peer's owner (and, once accepted, their agent) to do a task.
    TaskRequest {
        peer: String,
        #[serde(default)]
        title: Option<String>,
        task: String,
    },
    /// Tasks both ways; `for_agent` hides requests the owner has not accepted.
    Tasks {
        #[serde(default)]
        peer: Option<String>,
        #[serde(default)]
        all: bool,
        #[serde(default)]
        for_agent: bool,
        /// Only requests to us that wait for the owner (all of them).
        #[serde(default)]
        pending: bool,
    },
    TaskAccept {
        id: String,
        /// None: the user ran it; Some: an agent (see ShareFolder).
        #[serde(default)]
        confirmed: Option<bool>,
    },
    TaskDecline {
        id: String,
        #[serde(default)]
        reason: Option<String>,
    },
    TaskFinish {
        id: String,
        status: String,
        #[serde(default)]
        result: String,
    },
    TaskCancel {
        id: String,
    },
    /// Deletes an invite and reports who redeemed it (for `pair`).
    InviteClose {
        id: String,
    },
    Invite {
        share: Option<String>,
        mode: Option<Mode>,
        ttl_secs: i64,
        label: Option<String>,
        #[serde(default = "one")]
        uses: u32,
        /// How long access granted by this invite lasts after it is used.
        #[serde(default)]
        grant_secs: Option<i64>,
        #[serde(default)]
        confirmed: Option<bool>,
        /// Share this folder first (an agent's single question for both).
        #[serde(default)]
        folder: Option<String>,
        #[serde(default)]
        about: Option<String>,
    },
    Join {
        code: String,
        as_name: Option<String>,
        #[serde(default)]
        confirmed: Option<bool>,
    },
    Decide {
        id: String,
        approve: bool,
        mode: Option<Mode>,
        expires_secs: Option<i64>,
        #[serde(default)]
        confirmed: Option<bool>,
    },
    Grant {
        peer: String,
        share: String,
        mode: Mode,
        expires_secs: Option<i64>,
        #[serde(default)]
        confirmed: Option<bool>,
    },
    Grants,
    Revoke {
        id: String,
    },
    PeerRemove {
        peer: String,
    },
    PeerRename {
        peer: String,
        new_name: String,
    },
    Log {
        limit: usize,
    },
    /// Local copies of peers' shares: where they are and how fresh.
    Mirrors,
    /// What an agent session should know when it starts: peers, local copies.
    /// Empty for a session told so a moment ago (two hooks for one event).
    AgentContext {
        #[serde(default)]
        session: Option<String>,
    },
    /// Turns copies on or off: one share's, or all of them.
    MirrorSet {
        #[serde(default)]
        peer: Option<String>,
        #[serde(default)]
        share: Option<String>,
        on: bool,
    },
    /// Automatic replies (node/responder.rs): turns them on or off, and
    /// shows them.
    Responder {
        #[serde(default)]
        on: Option<bool>,
        /// "claude" or "copilot": always that one.
        #[serde(default)]
        agent: Option<String>,
        /// Some(true): the user's own command. Otherwise an agent asks, and the
        /// user confirms turning them on.
        #[serde(default)]
        confirmed: Option<bool>,
    },
    /// Brings the copies up to date now; waits up to `wait_secs` for it.
    MirrorSync {
        #[serde(default)]
        wait_secs: u64,
    },
    Shutdown,
}

impl Ctl {
    /// Long-running requests that stop when the client goes away (Ctrl-C):
    /// an interrupted `send-file` must not quietly finish in the background,
    /// and an agent's decision whose caller gave up waiting for the user's
    /// answer (its tool call timed out) must not happen after all.
    pub fn cancellable(&self) -> bool {
        matches!(
            self,
            Ctl::Ls { .. } | Ctl::Read { .. } | Ctl::Fetch { .. } | Ctl::Write { .. } | Ctl::Wait { .. }
                | Ctl::SendFile { .. } | Ctl::Search { .. } | Ctl::MirrorSync { .. }
                | Ctl::ShareFolder { confirmed: Some(false), .. }
                | Ctl::TaskAccept { confirmed: Some(false), .. }
                | Ctl::Invite { confirmed: Some(false), .. }
                | Ctl::Join { confirmed: Some(false), .. }
                | Ctl::Decide { confirmed: Some(false), .. }
                | Ctl::Grant { confirmed: Some(false), .. }
                | Ctl::Responder { on: Some(true), .. }
                | Ctl::Responder { agent: Some(_), .. }
        )
    }
}

fn one() -> u32 {
    1
}

#[derive(Serialize, Deserialize, Debug)]
pub struct CtlResp {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub error: Option<String>,
}

pub async fn call(paths: &Paths, ctl: &Ctl) -> Result<Value> {
    let mut s = UnixStream::connect(paths.socket())
        .await
        .context("agentdove daemon is not running")?;
    let mut line = serde_json::to_vec(ctl)?;
    line.push(b'\n');
    s.write_all(&line).await?;
    s.shutdown().await?;
    let mut buf = Vec::new();
    s.take(MAX_CTL_BYTES).read_to_end(&mut buf).await?;
    if buf.is_empty() {
        bail!("the agentdove daemon stopped while handling this request; it restarts automatically, so try again");
    }
    let resp: CtlResp = serde_json::from_slice(&buf).context("bad response from daemon")?;
    if resp.ok {
        Ok(resp.data)
    } else {
        Err(anyhow!(resp.error.unwrap_or_else(|| "unknown error".into())))
    }
}

pub async fn daemon_running(paths: &Paths) -> bool {
    UnixStream::connect(paths.socket()).await.is_ok()
}

/// The pid of the daemon holding the lock, as it wrote it there.
pub fn lock_pid(paths: &Paths) -> Option<u32> {
    std::fs::read_to_string(paths.lock()).ok()?.trim().parse().ok()
}

/// True while some daemon process (starting, running or shutting down) holds
/// the lock for this agentdove home.
pub fn lock_held(paths: &Paths) -> bool {
    let Ok(f) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.lock())
    else {
        return false;
    };
    // SAFETY: valid fd owned by `f`; the lock is released when `f` is dropped.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

/// Waits for a running daemon's socket to answer again (it recreates a
/// deleted socket within seconds). False at once when no daemon holds the lock.
pub async fn wait_socket(paths: &Paths, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while lock_held(paths) && tokio::time::Instant::now() < deadline {
        if daemon_running(paths).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    daemon_running(paths).await
}

/// Waits for a stopping daemon to fully exit.
pub async fn wait_stopped(paths: &Paths, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !daemon_running(paths).await && !lock_held(paths) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// Comparable form of a version like "0.2.0" (pre-release suffixes ignored).
pub fn version_key(v: &str) -> Vec<u64> {
    v.split(['.', '-']).take(3).map(|p| p.parse().unwrap_or(0)).collect()
}

pub fn build_id() -> u64 {
    env!("AGENTDOVE_BUILD_ID").parse().unwrap_or(0)
}

/// Starts the daemon in the background if it is not already running, and
/// replaces a running daemon that is older than this binary (after upgrades).
pub async fn ensure_daemon(paths: &Paths) -> Result<()> {
    if daemon_running(paths).await {
        let status = call(paths, &Ctl::Status).await.unwrap_or_default();
        // Release version first, then build time (for builds of one version).
        let running = (
            version_key(status["version"].as_str().unwrap_or("0")),
            status["build"].as_u64().unwrap_or(0),
        );
        if running >= (version_key(env!("CARGO_PKG_VERSION")), build_id()) {
            return Ok(());
        }
        tracing::debug!("restarting agentdove daemon after an upgrade");
        let _ = call(paths, &Ctl::Shutdown).await;
        if !wait_stopped(paths, Duration::from_secs(15)).await {
            bail!("could not restart the old agentdove daemon; run `{} stop` and retry", crate::setup::cli());
        }
    }
    paths.ensure()?;
    let exe = std::env::current_exe().context("locating agentdove executable")?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.log())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("up")
        .env("AGENTDOVE_HOME", &paths.home)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe; detaches the daemon from the
        // caller's session so it survives the agent / terminal exiting.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = cmd.spawn().context("starting agentdove daemon")?;
    for _ in 0..200 {
        if daemon_running(paths).await {
            // Reap the child in the background if it ever exits.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            if daemon_running(paths).await {
                return Ok(());
            }
            if lock_held(paths) {
                // Another daemon won the race and is still starting up.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            bail!(
                "agentdove daemon exited ({status}); see {}",
                paths.log().display()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if lock_held(paths) {
        bail!(
            "an agentdove daemon{} holds {} but does not answer on {}; stop that process by hand, then retry",
            lock_pid(paths).map(|p| format!(" (pid {p})")).unwrap_or_default(),
            paths.lock().display(),
            paths.socket().display()
        );
    }
    bail!(
        "agentdove daemon did not start within 20s; see {}",
        paths.log().display()
    )
}

pub async fn call_auto(paths: &Paths, ctl: &Ctl) -> Result<Value> {
    ensure_daemon(paths).await?;
    call(paths, ctl).await
}

pub fn bind(path: &Path) -> Result<UnixListener> {
    match std::fs::symlink_metadata(path) {
        // Something put an (empty) folder where the socket goes.
        Ok(m) if m.is_dir() => std::fs::remove_dir(path)
            .with_context(|| format!("{} is a folder; remove it", path.display()))?,
        Ok(_) => std::fs::remove_file(path)?,
        Err(_) => {}
    }
    let l = UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

pub async fn read_request(stream: &mut UnixStream) -> Result<Ctl> {
    let mut reader = BufReader::new(stream).take(MAX_CTL_BYTES);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    Ok(serde_json::from_str(line.trim())?)
}

fn default_true() -> bool {
    true
}
