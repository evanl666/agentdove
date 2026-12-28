use std::{io::Write, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use agentlink::{
    config::{self, Paths},
    daemon, ipc,
    ipc::Ctl,
    mcp,
    proto::{Mode, clean_text},
    setup, store,
};

#[derive(Parser)]
#[command(
    name = "agentlink",
    version,
    about = "Let AI agents on different machines talk and share folders, with owner-approved access.",
    after_help = "Quick start:\n  owner:  agentlink share add ./out --name out\n          agentlink invite --share out        # send the code to your peer\n  peer:   agentlink join <code>\n          agentlink setup claude               # or codex / copilot / json\n\nState lives in ~/.agentlink (override with AGENTLINK_HOME)."
)]
struct Cli {
    /// Print raw JSON output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create this machine's identity (optionally choosing its display name).
    Init {
        #[arg(long)]
        name: Option<String>,
    },
    /// Run the daemon in the foreground.
    Up,
    /// Start the daemon in the background.
    Start,
    /// Stop the background daemon.
    Stop,
    /// Show identity and daemon status.
    Status,
    /// Run the MCP server on stdio (used by Claude Code, Codex, Copilot, ...).
    Mcp,
    /// Register the MCP server with an agent: claude, codex, copilot, or print json.
    Setup {
        agent: String,
        /// Print what would be done without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Manage folders you share (owner only).
    #[command(subcommand)]
    Share(ShareCmd),
    /// Create a single-use invite code for another machine (owner only).
    Invite {
        /// Also grant access to this share when the invite is used.
        #[arg(long)]
        share: Option<String>,
        /// Access mode for --share.
        #[arg(long, default_value = "read")]
        mode: String,
        /// How long the code stays valid (e.g. 30m, 24h, 7d).
        #[arg(long, default_value = "24h")]
        ttl: String,
        /// Local name to give the peer who joins.
        #[arg(long = "name")]
        label: Option<String>,
    },
    /// Pair with another machine using its invite code.
    Join {
        code: String,
        /// Local name for that peer.
        #[arg(long = "as")]
        as_name: Option<String>,
    },
    /// List paired peers, or manage them.
    Peers {
        #[command(subcommand)]
        cmd: Option<PeersCmd>,
    },
    /// Check that a peer is reachable.
    Ping { peer: String },
    /// Show access requests (pending by default).
    Requests {
        #[arg(long)]
        all: bool,
    },
    /// Approve an incoming access request (owner only).
    Approve {
        id: String,
        /// Grant read access even if write was requested.
        #[arg(long)]
        read_only: bool,
        /// Make the access expire (e.g. 2h, 7d).
        #[arg(long)]
        expires: Option<String>,
    },
    /// Deny an incoming access request.
    Deny { id: String },
    /// Give a peer access to one of your shares directly (owner only).
    Grant {
        peer: String,
        share: String,
        #[arg(long, default_value = "read")]
        mode: String,
        #[arg(long)]
        expires: Option<String>,
    },
    /// List access you granted and access you hold.
    Grants,
    /// Revoke a grant by id (see `agentlink grants`).
    Revoke { id: String },
    /// Send a message to a peer.
    Send {
        peer: String,
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Show new messages and events.
    Inbox {
        /// Include already-read messages.
        #[arg(long)]
        all: bool,
        /// Do not mark messages as read.
        #[arg(long)]
        peek: bool,
    },
    /// List a peer's shares visible to you.
    Shares { peer: String },
    /// List files in a peer's share.
    Ls {
        peer: String,
        share: String,
        #[arg(default_value = "")]
        path: String,
        #[arg(short, long)]
        recursive: bool,
    },
    /// Print a file from a peer's share.
    Cat {
        peer: String,
        share: String,
        path: String,
    },
    /// Download a file or directory from a peer's share.
    Fetch {
        peer: String,
        share: String,
        path: String,
        /// Destination (default: current directory).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Replace files that already exist locally.
        #[arg(long)]
        overwrite: bool,
    },
    /// Upload a local file into a peer's share (needs write access).
    Put {
        peer: String,
        share: String,
        local: PathBuf,
        /// Destination path in the share (default: the file name).
        remote_path: Option<String>,
    },
    /// Ask a peer for access to one of their shares.
    Request {
        peer: String,
        share: String,
        #[arg(long, default_value = "read")]
        mode: String,
        #[arg(long)]
        reason: String,
    },
    /// Show the audit log of what peers did on this machine.
    Log {
        #[arg(short = 'n', default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum ShareCmd {
    /// Share a directory.
    Add {
        path: PathBuf,
        /// Share name (default: directory name).
        #[arg(long)]
        name: Option<String>,
        /// Let paired peers see this share exists and request access to it.
        #[arg(long)]
        listed: bool,
        /// Extra glob patterns to hide (repeatable). Secrets are hidden by default.
        #[arg(long = "exclude")]
        excludes: Vec<String>,
        /// Allow sharing a directory that contains your home directory.
        #[arg(long)]
        allow_broad: bool,
    },
    /// List your shares and who can access them.
    Ls,
    /// Stop sharing (revokes all access to it).
    Rm { name: String },
}

#[derive(Subcommand)]
enum PeersCmd {
    /// List peers.
    Ls,
    /// Remove a peer and revoke everything you granted it.
    Rm { peer: String },
    /// Rename a peer locally.
    Rename { peer: String, new_name: String },
}

/// Environment variables set by AI coding agents in the shells they run.
const AGENT_ENV_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CODEX_THREAD_ID",
    "CODEX_SESSION_ID",
    "CODEX_TOOL_CALL_ID",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
    "CODEX_MANAGED_BY_NPM",
    "COPILOT_CLI",
    "COPILOT_AGENT_SESSION_ID",
    "CURSOR_AGENT",
    "GEMINI_CLI",
];

/// Owner actions widen what other machines can access, so they must be typed
/// by a human. This refuses to run them from inside a known agent's shell. It
/// is a guard rail against a manipulated agent, not a security boundary: an
/// agent with unrestricted shell access runs with your privileges.
fn require_human(action: &str) -> Result<()> {
    if let Some(v) = AGENT_ENV_VARS.iter().find(|v| std::env::var_os(v).is_some()) {
        bail!(
            "`agentlink {action}` changes who can access this machine, so it must be run by a human in their own terminal, not by an AI agent (detected {v}). If you are an agent: ask your user to run it."
        );
    }
    Ok(())
}

fn parse_duration(s: &str) -> Result<i64> {
    let d = humantime::parse_duration(s).with_context(|| format!("invalid duration {s:?}"))?;
    Ok(d.as_secs() as i64)
}

fn ago(ts: i64) -> String {
    let d = store::now() - ts;
    if d < 0 {
        let d = -d;
        return match d {
            0..=59 => format!("in {d}s"),
            60..=3599 => format!("in {}m", d / 60),
            3600..=86399 => format!("in {}h", d / 3600),
            _ => format!("in {}d", d / 86400),
        };
    }
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86399 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86400),
    }
}

/// Renders a (possibly peer-supplied) JSON string safely for a terminal.
fn s(v: &Value) -> String {
    match v {
        Value::String(x) => clean_text(x, 4096),
        Value::Null => String::new(),
        other => clean_text(&other.to_string(), 4096),
    }
}

fn short(v: &Value) -> String {
    s(v).chars().take(10).collect()
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn abs(p: &std::path::Path) -> Result<PathBuf> {
    Ok(if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    })
}

fn main() {
    let cli = Cli::parse();
    let filter = tracing_subscriber::EnvFilter::try_from_env("AGENTLINK_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("agentlink=info,iroh=warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let result = (|| -> Result<()> {
        let paths = Paths::resolve()?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let r = rt.block_on(run(cli, paths));
        rt.shutdown_timeout(Duration::from_secs(1));
        r
    })();
    if let Err(e) = result {
        eprintln!("error: {}", clean_text(&format!("{e:#}"), 4000));
        std::process::exit(1);
    }
}

async fn run(cli: Cli, paths: Paths) -> Result<()> {
    let json_out = cli.json;
    let call = |ctl: Ctl| {
        let paths = paths.clone();
        async move { ipc::call_auto(&paths, &ctl).await }
    };
    match cli.cmd {
        Cmd::Init { name } => {
            paths.ensure()?;
            let mut cfg = config::load_config(&paths)?;
            if let Some(n) = name {
                if !config::valid_name(&n) {
                    bail!(
                        "invalid name {n:?}; use lowercase letters, digits, - and _ (e.g. {})",
                        config::sanitize_name(&n)
                    );
                }
                cfg.name = n;
                config::save_config(&paths, &cfg)?;
            }
            let key = config::load_or_create_key(&paths)?;
            if ipc::daemon_running(&paths).await {
                eprintln!("note: run `agentlink stop` so a name change takes effect");
            }
            let v = json!({"name": cfg.name, "id": key.public().to_string(), "home": paths.home});
            if json_out {
                print_json(&v);
            } else {
                println!(
                    "name: {}\nid:   {}\nhome: {}",
                    cfg.name,
                    key.public(),
                    paths.home.display()
                );
            }
        }
        Cmd::Up => daemon::run(paths).await?,
        Cmd::Start => {
            ipc::ensure_daemon(&paths).await?;
            println!("agentlink daemon running");
        }
        Cmd::Stop => {
            if !ipc::daemon_running(&paths).await {
                println!("agentlink daemon is not running");
                return Ok(());
            }
            ipc::call(&paths, &Ctl::Shutdown).await?;
            if !ipc::wait_stopped(&paths, Duration::from_secs(15)).await {
                bail!("daemon did not stop within 15s");
            }
            println!("agentlink daemon stopped");
        }
        Cmd::Status => {
            let v = call(Ctl::Status).await?;
            if json_out {
                print_json(&v);
            } else {
                println!("name:     {}", s(&v["name"]));
                println!("id:       {}", s(&v["id"]));
                println!(
                    "network:  {}",
                    if v["online"] == json!(true) {
                        format!("online via {}", s(&v["relay"]))
                    } else {
                        "no relay connection yet (local network only)".into()
                    }
                );
                println!("shares:   {}", v["shares"]);
                println!("peers:    {}", v["peers"]);
                println!("pending access requests: {}", v["pending_requests"]);
                println!("unread messages:         {}", v["unread"]);
            }
        }
        Cmd::Mcp => mcp::run(paths).await?,
        Cmd::Setup { agent, dry_run } => setup::run(&paths, &agent, dry_run)?,
        Cmd::Share(sc) => match sc {
            ShareCmd::Add {
                path,
                name,
                listed,
                excludes,
                allow_broad,
            } => {
                require_human("share add")?;
                let path = abs(&path)?;
                let name = match name {
                    Some(n) => n,
                    None => config::sanitize_name(
                        &std::fs::canonicalize(&path)
                            .with_context(|| format!("{} does not exist", path.display()))?
                            .file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "share".into()),
                    ),
                };
                let v = call(Ctl::ShareAdd {
                    name,
                    path: path.to_string_lossy().into_owned(),
                    listed,
                    excludes,
                    allow_broad,
                })
                .await?;
                if json_out {
                    print_json(&v);
                } else {
                    println!(
                        "Sharing {} as '{}'{}.",
                        s(&v["path"]),
                        s(&v["name"]),
                        if listed {
                            " (listed: paired peers can see it and request access)"
                        } else {
                            " (unlisted: only peers you grant can see it)"
                        }
                    );
                    println!("Secret files (.env, keys, .git, ...) are always hidden.");
                    println!(
                        "Give someone access:  agentlink invite --share {0}   or   agentlink grant <peer> {0}",
                        s(&v["name"])
                    );
                }
            }
            ShareCmd::Ls => {
                let v = call(Ctl::MyShares).await?;
                let list = v.as_array().cloned().unwrap_or_default();
                if json_out {
                    print_json(&v);
                } else if list.is_empty() {
                    println!("You are not sharing anything. Add a folder with `agentlink share add <dir>`.");
                } else {
                    for sh in list {
                        println!(
                            "{}  {}{}",
                            s(&sh["name"]),
                            s(&sh["path"]),
                            if sh["listed"] == json!(true) { "  [listed]" } else { "" }
                        );
                        let acc = sh["access"].as_array().cloned().unwrap_or_default();
                        if acc.is_empty() {
                            println!("    no one has access");
                        }
                        for a in acc {
                            let exp = a["expires_at"]
                                .as_i64()
                                .map(|t| format!(", expires {}", ago(t)))
                                .unwrap_or_default();
                            println!(
                                "    {} can {}{}   (grant {})",
                                s(&a["peer"]),
                                s(&a["mode"]),
                                exp,
                                s(&a["grant_id"])
                            );
                        }
                    }
                }
            }
            ShareCmd::Rm { name } => {
                let v = call(Ctl::ShareRemove { name }).await?;
                if json_out {
                    print_json(&v)
                } else {
                    println!(
                        "Stopped sharing '{}'; all access to it was revoked.",
                        s(&v["removed"])
                    )
                }
            }
        },
        Cmd::Invite {
            share,
            mode,
            ttl,
            label,
        } => {
            require_human("invite")?;
            let mode = share.as_ref().map(|_| Mode::parse(&mode)).transpose()?;
            let v = call(Ctl::Invite {
                share,
                mode,
                ttl_secs: parse_duration(&ttl)?,
                label,
            })
            .await?;
            if json_out {
                print_json(&v);
            } else {
                println!(
                    "Invite code (single use, expires {}):\n",
                    ago(v["expires_at"].as_i64().unwrap_or(0))
                );
                println!("{}\n", s(&v["code"]));
                match v["share"].as_str() {
                    Some(sh) => println!(
                        "Whoever uses it becomes a peer with {} access to '{}'.",
                        s(&v["mode"]),
                        sh
                    ),
                    None => println!(
                        "Whoever uses it becomes a peer (no file access until you grant it)."
                    ),
                }
                println!("Send it privately; on the other machine run:  agentlink join <code>");
                if v["reachable_via_relay"] != json!(true) {
                    println!("\nwarning: not connected to a relay yet; only machines on your local network can use this code right now.");
                }
            }
        }
        Cmd::Join { code, as_name } => {
            require_human("join")?;
            let v = call(Ctl::Join { code, as_name }).await?;
            if json_out {
                print_json(&v);
            } else {
                println!("Paired with '{}' ({}…).", s(&v["peer"]), short(&v["id"]));
                if v["grant"].is_object() {
                    println!(
                        "You have {} access to their share '{}'.",
                        s(&v["grant"]["mode"]),
                        s(&v["grant"]["share"])
                    );
                    println!("Try: agentlink ls {} {}", s(&v["peer"]), s(&v["grant"]["share"]));
                }
                println!("Let your agent use it: agentlink setup claude   (or codex / copilot / json)");
            }
        }
        Cmd::Peers { cmd } => match cmd.unwrap_or(PeersCmd::Ls) {
            PeersCmd::Ls => {
                let v = call(Ctl::Peers).await?;
                let list = v.as_array().cloned().unwrap_or_default();
                if json_out {
                    print_json(&v);
                } else if list.is_empty() {
                    println!("No peers yet. Pair with `agentlink invite` on one machine and `agentlink join <code>` on the other.");
                } else {
                    for p in list {
                        let seen = p["last_seen"]
                            .as_i64()
                            .map(ago)
                            .unwrap_or_else(|| "never".into());
                        println!("{}  ({}…, last seen {})", s(&p["name"]), short(&p["id"]), seen);
                        for a in p["you_can_access"].as_array().cloned().unwrap_or_default() {
                            println!("    you can {} their '{}'", s(&a["mode"]), s(&a["share"]));
                        }
                        for a in p["they_can_access"].as_array().cloned().unwrap_or_default() {
                            println!("    they can {} your '{}'", s(&a["mode"]), s(&a["share"]));
                        }
                    }
                }
            }
            PeersCmd::Rm { peer } => {
                let v = call(Ctl::PeerRemove { peer }).await?;
                if json_out {
                    print_json(&v)
                } else {
                    println!("Removed '{}' and revoked its access.", s(&v["removed"]))
                }
            }
            PeersCmd::Rename { peer, new_name } => {
                let v = call(Ctl::PeerRename { peer, new_name }).await?;
                if json_out {
                    print_json(&v)
                } else {
                    println!("Renamed to '{}'.", s(&v["renamed"]))
                }
            }
        },
        Cmd::Ping { peer } => {
            let v = call(Ctl::Ping { peer }).await?;
            if json_out {
                print_json(&v)
            } else {
                println!("{} is online ({} ms)", s(&v["peer"]), v["rtt_ms"])
            }
        }
        Cmd::Requests { all } => {
            let v = call(Ctl::Requests { all }).await?;
            if json_out {
                print_json(&v);
            } else {
                let inc = v["incoming"].as_array().cloned().unwrap_or_default();
                let out = v["outgoing"].as_array().cloned().unwrap_or_default();
                if inc.is_empty() && out.is_empty() {
                    println!("No {}access requests.", if all { "" } else { "pending " });
                }
                for r in inc {
                    println!(
                        "[{}] {} wants {} access to your '{}' ({}) — {}",
                        s(&r["id"]),
                        s(&r["peer"]),
                        s(&r["mode"]),
                        s(&r["share"]),
                        ago(r["created_at"].as_i64().unwrap_or(0)),
                        s(&r["status"])
                    );
                    println!("    reason (written by them): {}", s(&r["reason"]));
                    if r["status"] == json!("pending") {
                        println!(
                            "    agentlink approve {0}   |   agentlink deny {0}",
                            s(&r["id"])
                        );
                    }
                }
                for r in out {
                    println!(
                        "[{}] you asked {} for {} access to '{}' ({}) — {}",
                        s(&r["id"]),
                        s(&r["peer"]),
                        s(&r["mode"]),
                        s(&r["share"]),
                        ago(r["created_at"].as_i64().unwrap_or(0)),
                        s(&r["status"])
                    );
                }
            }
        }
        Cmd::Approve {
            id,
            read_only,
            expires,
        } => {
            require_human("approve")?;
            let v = call(Ctl::Decide {
                id,
                approve: true,
                mode: read_only.then_some(Mode::Read),
                expires_secs: expires.as_deref().map(parse_duration).transpose()?,
            })
            .await?;
            if json_out {
                print_json(&v)
            } else {
                println!(
                    "Approved: {} now has {} access to '{}'.",
                    s(&v["peer"]),
                    s(&v["grant"]["mode"]),
                    s(&v["share"])
                )
            }
        }
        Cmd::Deny { id } => {
            let v = call(Ctl::Decide {
                id,
                approve: false,
                mode: None,
                expires_secs: None,
            })
            .await?;
            if json_out {
                print_json(&v)
            } else {
                println!("Denied {}'s request for '{}'.", s(&v["peer"]), s(&v["share"]))
            }
        }
        Cmd::Grant {
            peer,
            share,
            mode,
            expires,
        } => {
            require_human("grant")?;
            let v = call(Ctl::Grant {
                peer,
                share,
                mode: Mode::parse(&mode)?,
                expires_secs: expires.as_deref().map(parse_duration).transpose()?,
            })
            .await?;
            if json_out {
                print_json(&v)
            } else {
                println!(
                    "{} now has {} access to '{}' (grant {}).",
                    s(&v["peer"]),
                    s(&v["grant"]["mode"]),
                    s(&v["grant"]["share"]),
                    s(&v["grant"]["id"])
                )
            }
        }
        Cmd::Grants => {
            let v = call(Ctl::Grants).await?;
            if json_out {
                print_json(&v);
            } else {
                println!("Access you granted:");
                let issued = v["issued"].as_array().cloned().unwrap_or_default();
                if issued.is_empty() {
                    println!("    (none)")
                }
                for g in issued {
                    let exp = g["expires_at"]
                        .as_i64()
                        .map(|t| format!(", expires {}", ago(t)))
                        .unwrap_or_default();
                    println!(
                        "    [{}] {} can {} '{}'{}",
                        s(&g["id"]),
                        s(&g["peer"]),
                        s(&g["mode"]),
                        s(&g["share"]),
                        exp
                    );
                }
                println!("Access you hold:");
                let held = v["held"].as_array().cloned().unwrap_or_default();
                if held.is_empty() {
                    println!("    (none)")
                }
                for g in held {
                    println!(
                        "    you can {} {}'s '{}'",
                        s(&g["mode"]),
                        s(&g["peer"]),
                        s(&g["share"])
                    );
                }
            }
        }
        Cmd::Revoke { id } => {
            let v = call(Ctl::Revoke { id }).await?;
            if json_out {
                print_json(&v)
            } else {
                println!("Revoked {}'s access to '{}'.", s(&v["peer"]), s(&v["share"]))
            }
        }
        Cmd::Send { peer, text } => {
            let v = call(Ctl::Send {
                peer,
                text: text.join(" "),
            })
            .await?;
            if json_out {
                print_json(&v);
            } else if v["status"] == json!("delivered") {
                println!("Delivered to {}.", s(&v["to"]));
            } else {
                println!("Queued: {}", s(&v["note"]));
            }
        }
        Cmd::Inbox { all, peek } => {
            let v = call(Ctl::Inbox {
                include_read: all,
                limit: 100,
                mark_read: !peek,
            })
            .await?;
            let list = v.as_array().cloned().unwrap_or_default();
            if json_out {
                print_json(&v);
            } else if list.is_empty() {
                println!("No new messages.");
            } else {
                for m in list {
                    let tag = match m["kind"].as_str() {
                        Some("notice") => "notice",
                        Some("event") => "event",
                        _ => "message",
                    };
                    println!(
                        "[{}] {} {} {}:",
                        ago(m["at"].as_i64().unwrap_or(0)),
                        tag,
                        if tag == "notice" { "about" } else { "from" },
                        s(&m["from"])
                    );
                    for line in s(&m["body"]).lines() {
                        println!("    {line}");
                    }
                }
            }
        }
        Cmd::Shares { peer } => {
            let v = call(Ctl::RemoteShares { peer }).await?;
            if json_out {
                print_json(&v);
            } else {
                let shares = v["shares"].as_array().cloned().unwrap_or_default();
                if shares.is_empty() {
                    println!("{} has no shares visible to you.", s(&v["peer"]));
                }
                for sh in shares {
                    let acc = match sh["access"].as_str() {
                        Some(m) => format!("you can {m}"),
                        None => "no access yet (use `agentlink request`)".into(),
                    };
                    println!("{}  — {}", s(&sh["name"]), acc);
                }
            }
        }
        Cmd::Ls {
            peer,
            share,
            path,
            recursive,
        } => {
            let v = call(Ctl::Ls {
                peer,
                share,
                path,
                recursive,
                limit: Some(5000),
            })
            .await?;
            if json_out {
                print_json(&v);
            } else {
                for e in v["entries"].as_array().cloned().unwrap_or_default() {
                    if e["kind"] == json!("dir") {
                        println!("{:>12}  {}/", "-", s(&e["path"]));
                    } else {
                        println!("{:>12}  {}", e["size"].as_u64().unwrap_or(0), s(&e["path"]));
                    }
                }
                if v["truncated"] == json!(true) {
                    println!("... (listing truncated)");
                }
            }
        }
        Cmd::Cat { peer, share, path } => {
            use std::io::IsTerminal;
            let tty = std::io::stdout().is_terminal();
            let mut offset = 0u64;
            let mut out = std::io::stdout().lock();
            loop {
                let v = call(Ctl::Read {
                    peer: peer.clone(),
                    share: share.clone(),
                    path: path.clone(),
                    offset,
                    max_bytes: 4 * 1024 * 1024,
                })
                .await?;
                let len = v["len"].as_u64().unwrap_or(0);
                if let Some(t) = v["text"].as_str() {
                    if tty {
                        out.write_all(clean_text(t, usize::MAX).as_bytes())?;
                    } else {
                        out.write_all(t.as_bytes())?;
                    }
                } else if let Some(b) = v["base64"].as_str() {
                    if tty {
                        bail!("binary file; use `agentlink fetch` or redirect output to a file");
                    }
                    out.write_all(&data_encoding::BASE64.decode(b.as_bytes())?)?;
                }
                offset += len;
                if v["eof"] == json!(true) || len == 0 {
                    break;
                }
            }
            out.flush()?;
        }
        Cmd::Fetch {
            peer,
            share,
            path,
            output,
            overwrite,
        } => {
            let dest = abs(&output.unwrap_or_else(|| PathBuf::from(".")))?;
            let v = call(Ctl::Fetch {
                peer,
                share,
                path,
                dest: dest.to_string_lossy().into_owned(),
                confine: None,
                max_bytes: None,
                overwrite,
            })
            .await?;
            if json_out {
                print_json(&v);
            } else {
                println!(
                    "Downloaded {} file(s), {} bytes into {}",
                    v["files"],
                    v["bytes"],
                    s(&v["dest"])
                );
                for e in v["skipped"].as_array().cloned().unwrap_or_default() {
                    println!("    skipped: {}", s(&e));
                }
            }
        }
        Cmd::Put {
            peer,
            share,
            local,
            remote_path,
        } => {
            let local = abs(&local)?;
            let remote_path = match remote_path {
                Some(r) => r,
                None => local
                    .file_name()
                    .context("invalid local file")?
                    .to_string_lossy()
                    .into_owned(),
            };
            let v = call(Ctl::Write {
                peer,
                share,
                path: remote_path,
                content: None,
                source: Some(local.to_string_lossy().into_owned()),
                confine: None,
            })
            .await?;
            if json_out {
                print_json(&v)
            } else {
                println!(
                    "Wrote {} bytes to {}:{}/{}",
                    v["bytes"],
                    s(&v["peer"]),
                    s(&v["share"]),
                    s(&v["path"])
                )
            }
        }
        Cmd::Request {
            peer,
            share,
            mode,
            reason,
        } => {
            let v = call(Ctl::RequestAccess {
                peer,
                share,
                mode: Mode::parse(&mode)?,
                reason,
            })
            .await?;
            if json_out {
                print_json(&v);
            } else if v["status"] == json!("already_granted") {
                println!("You already have {} access.", s(&v["grant"]["mode"]));
            } else {
                println!(
                    "Request {} sent to {}; waiting for their approval. Check `agentlink inbox`.",
                    s(&v["request_id"]),
                    s(&v["peer"])
                );
            }
        }
        Cmd::Log { limit } => {
            let v = call(Ctl::Log { limit }).await?;
            if json_out {
                print_json(&v);
            } else {
                for a in v.as_array().cloned().unwrap_or_default() {
                    println!(
                        "{}  {:<12} {:<14} {} {}{}{}",
                        humantime::format_rfc3339_seconds(
                            std::time::UNIX_EPOCH
                                + Duration::from_secs(a["ts"].as_i64().unwrap_or(0).max(0) as u64)
                        ),
                        s(&a["peer"]),
                        s(&a["op"]),
                        if a["ok"] == json!(true) { "ok  " } else { "DENY" },
                        s(&a["share"]),
                        if a["path"].is_string() { format!(":{}", s(&a["path"])) } else { String::new() },
                        if a["detail"].is_string() { format!("  ({})", s(&a["detail"])) } else { String::new() },
                    );
                }
            }
        }
    }
    Ok(())
}
