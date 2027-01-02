//! Connects the agentdove MCP server to the coding agents installed on this
//! machine (and disconnects it again). Every operation is idempotent.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::Paths;

mod files;
use files::{Format, Servers};

pub const SERVER_NAME: &str = "agentdove";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Copilot,
    Cursor,
    Gemini,
    Antigravity,
    OpenCode,
    OpenClaw,
    Hermes,
    Qwen,
    Kilo,
    Goose,
    Crush,
    Cline,
    Kimi,
    Grok,
    Vibe,
    Amp,
    Droid,
    Auggie,
    VsCode,
    Windsurf,
    Kiro,
    Pi,
}

pub const ALL: [Agent; 24] = [
    Agent::Claude,
    Agent::Codex,
    Agent::Copilot,
    Agent::Cursor,
    Agent::Gemini,
    Agent::Antigravity,
    Agent::OpenCode,
    Agent::OpenClaw,
    Agent::Hermes,
    Agent::Qwen,
    Agent::Kilo,
    Agent::Goose,
    Agent::Crush,
    Agent::Cline,
    Agent::Kimi,
    Agent::Grok,
    Agent::Vibe,
    Agent::Amp,
    Agent::Droid,
    Agent::Auggie,
    Agent::VsCode,
    Agent::Windsurf,
    Agent::Kiro,
    Agent::Pi,
];

/// The names of all supported agents, for messages.
pub fn all_names() -> String {
    ALL.map(Agent::display).join(", ")
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    NotConfigured,
    Configured,
    /// Uses the agentdove plugin (extension) installed in the agent.
    /// `duplicate`: agentdove is also registered directly, so it is there twice.
    Plugin { duplicate: bool },
    /// Configured, but pointing at a different agentdove binary or home.
    Outdated,
}

/// What `register` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Connected {
    Direct,
    /// Nothing to add: the agent's agentdove plugin provides the server.
    /// `removed`: a direct registration it no longer needs was removed.
    Plugin { removed: bool },
}

impl Agent {
    pub fn parse(s: &str) -> Result<Agent> {
        let id = match s {
            "claude-code" => "claude",
            "copilot-cli" => "copilot",
            "gemini-cli" => "gemini",
            "agy" => "antigravity",
            "qwen-code" => "qwen",
            "kilocode" => "kilo",
            "kimi-code" => "kimi",
            "grok-build" => "grok",
            "mistral-vibe" => "vibe",
            "factory" => "droid",
            "augment" => "auggie",
            "code" | "vs-code" => "vscode",
            "devin" => "windsurf",
            "hermes-agent" => "hermes",
            other => other,
        };
        match ALL.into_iter().find(|a| a.id() == id) {
            Some(a) => Ok(a),
            None => bail!("unknown agent {s:?}; use one of: {} (or `json` for any other MCP client)", ALL.map(Agent::id).join(", ")),
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Copilot => "copilot",
            Agent::Cursor => "cursor",
            Agent::Gemini => "gemini",
            Agent::Antigravity => "antigravity",
            Agent::OpenCode => "opencode",
            Agent::OpenClaw => "openclaw",
            Agent::Hermes => "hermes",
            Agent::Qwen => "qwen",
            Agent::Kilo => "kilo",
            Agent::Goose => "goose",
            Agent::Crush => "crush",
            Agent::Cline => "cline",
            Agent::Kimi => "kimi",
            Agent::Grok => "grok",
            Agent::Vibe => "vibe",
            Agent::Amp => "amp",
            Agent::Droid => "droid",
            Agent::Auggie => "auggie",
            Agent::VsCode => "vscode",
            Agent::Windsurf => "windsurf",
            Agent::Kiro => "kiro",
            Agent::Pi => "pi",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Copilot => "GitHub Copilot CLI",
            Agent::Cursor => "Cursor",
            Agent::Gemini => "Gemini CLI",
            Agent::Antigravity => "Antigravity",
            Agent::OpenCode => "OpenCode",
            Agent::OpenClaw => "OpenClaw",
            Agent::Hermes => "Hermes Agent",
            Agent::Qwen => "Qwen Code",
            Agent::Kilo => "Kilo Code",
            Agent::Goose => "Goose",
            Agent::Crush => "Crush",
            Agent::Cline => "Cline",
            Agent::Kimi => "Kimi Code",
            Agent::Grok => "Grok Build",
            Agent::Vibe => "Mistral Vibe",
            Agent::Amp => "Amp",
            Agent::Droid => "Droid",
            Agent::Auggie => "Auggie",
            Agent::VsCode => "VS Code",
            Agent::Windsurf => "Windsurf/Devin",
            Agent::Kiro => "Kiro",
            Agent::Pi => "Pi",
        }
    }

    /// The command that manages the agent's MCP servers, for agents
    /// agentdove connects through it (the others through a config file).
    fn cli(self) -> Option<&'static str> {
        match self {
            Agent::Claude => Some("claude"),
            Agent::Codex => Some("codex"),
            Agent::Copilot => Some("copilot"),
            _ => None,
        }
    }

    /// The agent's own user folder; it exists once the agent has run.
    fn dir(self) -> Option<PathBuf> {
        let home = dirs::home_dir()?;
        Some(match self {
            Agent::Claude | Agent::Codex | Agent::Copilot => return None,
            Agent::Cursor => home.join(".cursor"),
            Agent::Gemini => home.join(".gemini"),
            // Antigravity 2 (app and `agy`); the 1.x IDE kept it elsewhere.
            Agent::Antigravity => {
                let (v2, v1) = (home.join(".gemini").join("config"), home.join(".gemini").join("antigravity"));
                if !v2.is_dir() && v1.is_dir() { v1 } else { v2 }
            }
            Agent::OpenCode => xdg_config()?.join("opencode"),
            Agent::OpenClaw => home.join(".openclaw"),
            Agent::Hermes => config_dir("HERMES_HOME", ".hermes")?,
            Agent::Qwen => config_dir("QWEN_HOME", ".qwen")?,
            Agent::Kilo => xdg_config()?.join("kilo"),
            Agent::Goose => xdg_config()?.join("goose"),
            Agent::Crush => xdg_config()?.join("crush"),
            Agent::Cline => home.join(".cline").join("data"),
            Agent::Kimi => config_dir("KIMI_CODE_HOME", ".kimi-code")?,
            Agent::Grok => config_dir("GROK_HOME", ".grok")?,
            Agent::Vibe => config_dir("VIBE_HOME", ".vibe")?,
            Agent::Amp => xdg_config()?.join("amp"),
            Agent::Droid => home.join(".factory"),
            Agent::Auggie => home.join(".augment"),
            Agent::VsCode => {
                let base = if cfg!(target_os = "macos") { home.join("Library").join("Application Support") } else { xdg_config()? };
                base.join("Code").join("User")
            }
            // Windsurf became Devin; older versions keep their own folder.
            Agent::Windsurf => {
                let (new, old) = (xdg_config()?.join("devin"), home.join(".codeium").join("windsurf"));
                if !new.is_dir() && old.is_dir() { old } else { new }
            }
            Agent::Kiro => home.join(".kiro"),
            Agent::Pi => config_dir("PI_CODING_AGENT_DIR", ".pi/agent")?,
        })
    }

    /// Where an agent without a `cli` keeps its MCP servers: where
    /// agentdove's entry is, or would go.
    fn servers(self) -> Option<Servers> {
        let all = self.all_servers();
        let has = |s: &&Servers| s.get().is_ok_and(|e| e.is_some());
        all.iter().find(has).or(all.first()).cloned()
    }

    /// All the places the agent reads servers from, the one for a new entry first.
    fn all_servers(self) -> Vec<Servers> {
        let Some(main) = self.main_servers() else { return Vec::new() };
        let Some(dir) = self.dir() else { return Vec::new() };
        let files: &[&str] = match self {
            Agent::OpenCode => &["opencode.jsonc", "opencode.json", "config.json"],
            Agent::Kilo => &["kilo.jsonc", "kilo.json"],
            Agent::Amp => &["settings.jsonc", "settings.json"],
            _ => &[],
        };
        let tables: &[&[&'static str]] = if self == Agent::OpenCode { &[&["mcp"], &["mcp", "servers"]] } else { &[&main.table] };
        let others: Vec<Servers> = files
            .iter()
            .map(|f| dir.join(f))
            .filter(|p| p.is_file())
            .flat_map(|path| tables.iter().map(move |t| (path.clone(), t.to_vec())))
            .filter(|(path, table)| *path != main.path || *table != main.table)
            .map(|(path, table)| Servers { path, format: main.format, table })
            .collect();
        std::iter::once(main).chain(others).collect()
    }

    fn main_servers(self) -> Option<Servers> {
        let dir = self.dir()?;
        // The first that exists, or the last.
        let pick = |names: &[&str]| {
            let all: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
            all.iter().find(|p| p.is_file()).or(all.last()).cloned().unwrap_or_default()
        };
        let (path, format, table): (_, _, &[&'static str]) = match self {
            Agent::Claude | Agent::Codex | Agent::Copilot => return None,
            Agent::Cursor | Agent::Droid | Agent::Kimi | Agent::Pi => (dir.join("mcp.json"), Format::Json, &["mcpServers"]),
            Agent::Gemini | Agent::Qwen | Agent::Auggie => (dir.join("settings.json"), Format::Json, &["mcpServers"]),
            Agent::Antigravity | Agent::Windsurf => (dir.join("mcp_config.json"), Format::Json, &["mcpServers"]),
            Agent::OpenCode => (pick(&["opencode.jsonc", "opencode.json"]), Format::Json, &["mcp"]),
            Agent::Kilo => (pick(&["kilo.json", "kilo.jsonc"]), Format::Json, &["mcp"]),
            Agent::OpenClaw => (dir.join("openclaw.json"), Format::Json, &["mcp", "servers"]),
            Agent::Crush => (dir.join("crush.json"), Format::Json, &["mcp"]),
            Agent::Amp => (pick(&["settings.jsonc", "settings.json"]), Format::Json, &["amp.mcpServers"]),
            Agent::Cline => (dir.join("settings").join("cline_mcp_settings.json"), Format::Json, &["mcpServers"]),
            Agent::VsCode => (dir.join("mcp.json"), Format::Json, &["servers"]),
            Agent::Kiro => (dir.join("settings").join("mcp.json"), Format::Json, &["mcpServers"]),
            Agent::Hermes => (dir.join("config.yaml"), Format::Yaml, &["mcp_servers"]),
            Agent::Goose => (dir.join("config.yaml"), Format::Yaml, &["extensions"]),
            Agent::Grok => (dir.join("config.toml"), Format::Toml, &["mcp_servers"]),
            Agent::Vibe => (dir.join("config.toml"), Format::TomlList, &["mcp_servers"]),
        };
        let mut servers = Servers { path, format, table: table.to_vec() };
        // OpenCode 2 keeps them one level deeper, and reads both.
        if self == Agent::OpenCode && servers.has_table(&["mcp", "servers"]) {
            servers.table.push("servers");
        }
        Some(servers)
    }

    pub fn installed(self) -> bool {
        // A command only where no other program goes by that name (`goose` is
        // also a database tool); those agents' folders appear on first use.
        let command = match self {
            Agent::Claude | Agent::Codex | Agent::Copilot => return self.cli().is_some_and(|bin| which(bin).is_some()),
            Agent::Antigravity => which("agy").is_some() || Path::new("/Applications/Antigravity.app").is_dir(),
            Agent::OpenCode => which("opencode").is_some(),
            Agent::OpenClaw => which("openclaw").is_some(),
            Agent::Kilo => which("kilo").is_some(),
            Agent::Auggie => which("auggie").is_some(),
            Agent::Cline => which("cline").is_some(),
            _ => false,
        };
        command || self.dir().is_some_and(|d| d.is_dir())
    }
}

/// Where programs that follow the XDG rules keep their settings, on macOS too.
fn xdg_config() -> Option<PathBuf> {
    config_dir("XDG_CONFIG_HOME", ".config")
}

///
/// Not from a project: `npx` (which starts agentdove's plugins) puts the
/// `node_modules/.bin` of the current folder and its parents first, so a
/// repository could bring its own "claude".
pub fn which(bin: &str) -> Option<PathBuf> {
    path_dirs()
        .into_iter()
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
}

/// The folders on PATH, without a project's (see [`which`]).
pub fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).filter(|d| d.is_absolute() && !d.ends_with("node_modules/.bin")).collect())
        .unwrap_or_default()
}

/// The binary that is running right now, canonicalized.
pub fn running_exe() -> Result<PathBuf> {
    std::env::current_exe()?
        .canonicalize()
        .context("locating the agentdove executable")
}

/// How this copy of agentdove was installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// install.sh, a release tarball, or a source build.
    Standalone,
    /// `npm install -g agentdove` (or npx).
    Npm,
    /// `uv tool install` / `pipx install` / `pip install agentdove` (or uvx).
    Pip,
}

pub fn channel(exe: &Path) -> Channel {
    if exe.components().any(|c| c.as_os_str() == "node_modules") {
        return Channel::Npm;
    }
    // Wheels put the binary in a scripts dir next to lib/python*/site-packages.
    let prefix = exe.parent().and_then(Path::parent);
    let from_wheel = prefix.is_some_and(|prefix| {
        let Ok(libs) = std::fs::read_dir(prefix.join("lib")) else { return false };
        libs.flatten()
            .filter(|d| d.file_name().to_string_lossy().starts_with("python"))
            .filter_map(|d| std::fs::read_dir(d.path().join("site-packages")).ok())
            .flat_map(|entries| entries.flatten())
            .any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("agentdove-") && n.ends_with(".dist-info")
            })
    });
    if from_wheel { Channel::Pip } else { Channel::Standalone }
}

/// Run from a package runner's cache (npx, uvx, pipx run, …), which may be
/// cleaned at any time.
pub fn is_ephemeral(exe: &Path) -> bool {
    let s = exe.to_string_lossy();
    ["/_npx/", "/archive-v", "/pipx/.cache/", "/.cache/pipx/", "/Caches/pipx/", "/pnpm/dlx/", "/.bun/install/cache/"]
        .iter()
        .any(|m| s.contains(m))
}

/// Which Python tool manages a wheel install: "uv", "pipx" or "pip".
fn python_tool(exe: &Path) -> &'static str {
    match exe.parent().and_then(Path::parent) {
        Some(env) if env.join("uv-receipt.toml").exists() => "uv",
        Some(env) if env.join("pipx_metadata.json").exists() => "pipx",
        _ => "pip",
    }
}

/// How the user can run agentdove in a terminal: `agentdove` when it is on
/// the PATH, otherwise through the package runner this copy came from (for
/// people who only installed the agent plugin).
pub fn cli() -> String {
    // npx/uvx put their temporary copy on the PATH only while they run.
    let installed = which("agentdove")
        .is_some_and(|p| !is_ephemeral(&std::fs::canonicalize(&p).unwrap_or(p)));
    if installed {
        return "agentdove".into();
    }
    match running_exe() {
        Ok(exe) if is_ephemeral(&exe) => match channel(&exe) {
            Channel::Npm => "npx -y agentdove".into(),
            Channel::Pip if exe.to_string_lossy().contains("pipx") => "pipx run agentdove".into(),
            Channel::Pip => "uvx agentdove".into(),
            Channel::Standalone => shell_quote(&exe.to_string_lossy()),
        },
        // Installed but not on the PATH (e.g. a venv that is not activated).
        Ok(exe) => shell_quote(&exe.to_string_lossy()),
        Err(_) => "agentdove".into(),
    }
}

/// The command that upgrades this installation.
pub fn update_command(exe: &Path) -> &'static str {
    match channel(exe) {
        Channel::Standalone => "agentdove update",
        Channel::Npm => "npm install -g agentdove@latest",
        Channel::Pip => match python_tool(exe) {
            "uv" => "uv tool upgrade agentdove",
            "pipx" => "pipx upgrade agentdove",
            _ => "pip install -U agentdove",
        },
    }
}

/// The command that removes this installation.
pub fn uninstall_command(exe: &Path) -> String {
    match channel(exe) {
        Channel::Standalone => format!("rm {}", exe.display()),
        Channel::Npm => "npm uninstall -g agentdove".into(),
        Channel::Pip => match python_tool(exe) {
            "uv" => "uv tool uninstall agentdove".into(),
            "pipx" => "pipx uninstall agentdove".into(),
            _ => "pip uninstall agentdove".into(),
        },
    }
}

fn stable_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("cannot find your home directory")?
        .join(".local")
        .join("bin")
        .join("agentdove"))
}

/// The command agents and the login item should run: this binary, or for a
/// temporary npx/uvx copy, the stable copy made by [`ensure_exe`].
pub fn exe() -> Result<PathBuf> {
    let running = running_exe()?;
    if is_ephemeral(&running) { stable_path() } else { Ok(running) }
}

fn version_of(path: &Path) -> Option<String> {
    let out = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().strip_prefix("agentdove ").map(|v| v.trim().to_string())
}

/// Like [`exe`], but when running from a package runner's cache first
/// installs a stable copy at ~/.local/bin/agentdove, unless an agentdove at
/// least as new is already there (a package manager's link is never replaced).
pub fn ensure_exe() -> Result<PathBuf> {
    let running = running_exe()?;
    if !is_ephemeral(&running) {
        return Ok(running);
    }
    let target = stable_path()?;
    let mine = crate::ipc::version_key(env!("CARGO_PKG_VERSION"));
    let keep = match std::fs::symlink_metadata(&target) {
        Ok(m) if m.file_type().is_symlink() => target.exists(),
        Ok(_) => version_of(&target).is_some_and(|v| crate::ipc::version_key(&v) >= mine),
        Err(_) => false,
    };
    if !keep {
        use std::os::unix::fs::PermissionsExt;
        let dir = target.parent().context("install directory")?;
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".agentdove.{}.tmp", std::process::id()));
        std::fs::copy(&running, &tmp).context("installing a stable copy of agentdove")?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        // Rename, never write in place: a running binary may be using the old file.
        std::fs::rename(&tmp, &target)?;
    }
    Ok(target)
}

/// When run from a package runner's cache, upgrades an existing, older
/// stable copy (the one agents and the login item run), so running a new
/// release through npx/uvx updates them too.
pub fn refresh_stable_copy() {
    let Ok(running) = running_exe() else { return };
    if !is_ephemeral(&running) {
        return;
    }
    if stable_path().is_ok_and(|t| std::fs::symlink_metadata(&t).is_ok_and(|m| m.is_file())) {
        let _ = ensure_exe();
    }
}

fn custom_home(paths: &Paths) -> Option<String> {
    std::env::var_os("AGENTDOVE_HOME").map(|_| paths.home.to_string_lossy().into_owned())
}

/// Runs an agent's CLI. Agents also read project-level MCP configs from the
/// working directory (Claude local scope and `.mcp.json`, Copilot workspace,
/// Codex project), so run from our own folder to see only the user-level entry.
///
/// It gets a minute (agents may refresh plugins over the network first): one
/// that hangs must not hang `setup`, `share` or an uninstall.
fn run_quiet(program: &str, args: &[String], paths: &Paths) -> Result<std::process::Output> {
    use std::{
        io::Read,
        os::unix::process::CommandExt,
        sync::mpsc,
        time::{Duration, Instant},
    };
    let secs = std::env::var("AGENTDOVE_AGENT_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(60u64).clamp(1, 600);
    let cwd = if paths.home.is_dir() { paths.home.as_path() } else { Path::new("/") };
    if hung().contains(program) {
        bail!("the `{program}` command does not answer; check that it works in a terminal, then run `{} setup` again", cli());
    }
    let exe = which(program).with_context(|| format!("{program} was not found"))?;
    let mut child = Command::new(exe)
        .args(args)
        .env("PATH", std::env::join_paths(path_dirs()).unwrap_or_default())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(cwd)
        .process_group(0)
        .spawn()
        .with_context(|| format!("running {program}"))?;
    // Read in threads, in pieces: something it left running may keep the
    // pipes open after it ended.
    let read = |r: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        if let Some(mut r) = r {
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n @ 1..) = r.read(&mut buf) {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
        }
        rx
    };
    let out = read(child.stdout.take().map(|r| Box::new(r) as _));
    let err = read(child.stderr.take().map(|r| Box::new(r) as _));
    let end = Instant::now() + Duration::from_secs(secs);
    let _stop = StopWith::new(child.id());
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() > end {
            // SAFETY: a plain syscall; the group was made for this child.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            hung().insert(program.to_string());
            bail!("{program} did not answer within {secs} seconds");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let last = Instant::now() + Duration::from_secs(2);
    let all = |rx: mpsc::Receiver<Vec<u8>>| {
        let mut v = Vec::new();
        while let Ok(piece) = rx.recv_timeout(last.saturating_duration_since(Instant::now())) {
            v.extend(piece);
        }
        v
    };
    Ok(std::process::Output { status, stdout: all(out), stderr: all(err) })
}

/// Agents whose command did not answer: not tried again by this process, or
/// each of the calls for one agent would wait a minute.
fn hung() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static HUNG: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);
    HUNG.lock().unwrap_or_else(|p| p.into_inner())
}

/// While an agent's command runs (in a process group of its own), ending
/// agentdove (Ctrl-C) ends it too.
struct StopWith([libc::sighandler_t; 3]);

static RUNNING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
const STOPS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

extern "C" fn stop_child(sig: libc::c_int) {
    let group = RUNNING.load(std::sync::atomic::Ordering::SeqCst);
    // SAFETY: only async-signal-safe calls.
    unsafe {
        if group > 1 {
            libc::kill(-group, libc::SIGKILL);
        }
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

impl StopWith {
    fn new(pid: u32) -> StopWith {
        RUNNING.store(pid as i32, std::sync::atomic::Ordering::SeqCst);
        // SAFETY: installs a handler that only makes async-signal-safe calls.
        StopWith(STOPS.map(|s| unsafe { libc::signal(s, stop_child as extern "C" fn(libc::c_int) as libc::sighandler_t) }))
    }
}

impl Drop for StopWith {
    fn drop(&mut self) {
        for (s, before) in STOPS.into_iter().zip(self.0) {
            // SAFETY: puts back what `signal` returned for it.
            unsafe { libc::signal(s, if before == libc::SIG_ERR { libc::SIG_DFL } else { before }) };
        }
        RUNNING.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The CLI commands that register agentdove with `agent` (for display / dry run).
pub fn add_command(agent: Agent, paths: &Paths) -> Result<Option<(String, Vec<String>)>> {
    let exe = exe()?.to_string_lossy().into_owned();
    let home = custom_home(paths);
    let mut a: Vec<String> = vec!["mcp".into(), "add".into()];
    match agent {
        Agent::Claude => {
            a.extend(["--scope".into(), "user".into(), SERVER_NAME.into()]);
            if let Some(h) = &home {
                a.extend(["-e".into(), format!("AGENTDOVE_HOME={h}")]);
            }
        }
        Agent::Codex | Agent::Copilot => {
            a.push(SERVER_NAME.into());
            if let Some(h) = &home {
                a.extend(["--env".into(), format!("AGENTDOVE_HOME={h}")]);
            }
        }
        _ => return Ok(None),
    }
    a.extend(["--".into(), exe, "mcp".into()]);
    Ok(Some((agent.cli().expect("cli agent").to_string(), a)))
}

fn server_json(paths: &Paths) -> Result<Value> {
    let mut v = json!({"command": exe()?.to_string_lossy(), "args": ["mcp"]});
    if let Some(h) = custom_home(paths) {
        v["env"] = json!({"AGENTDOVE_HOME": h});
    }
    Ok(v)
}

/// Seconds a tool call may take where an agent's own limit is too short
/// (OpenCode 2's default).
const LONG_CALL: u64 = 12 * 3600;

/// [`server_json`] the way `agent` writes it.
fn server_entry(agent: Agent, paths: &Paths, servers: &Servers) -> Result<Value> {
    let plain = server_json(paths)?;
    let (command, args, env) = (&plain["command"], &plain["args"], plain.get("env"));
    let mut v = match agent {
        // OpenCode 2's own form: 12 hours by default, and a number is not valid.
        Agent::OpenCode if servers.table.len() > 1 => json!({"type": "local", "command": [command, "mcp"]}),
        // They give up on a tool call after a minute; waiting for a message
        // takes up to five, a large download longer.
        Agent::OpenCode | Agent::Kilo => json!({"type": "local", "command": [command, "mcp"], "timeout": LONG_CALL * 1000}),
        // It shows the model only the names of MCP tools, next to a
        // send_message of its own.
        Agent::Qwen => json!({"command": command, "args": args, "alwaysLoadTools": true}),
        Agent::Crush | Agent::Droid | Agent::Auggie | Agent::VsCode => json!({"type": "stdio", "command": command, "args": args}),
        Agent::Cline => json!({"transport": {"type": "stdio", "command": command, "args": args}}),
        Agent::Vibe => json!({"name": SERVER_NAME, "transport": "stdio", "command": command, "args": args}),
        // Pi hides MCP tools from the model until it looks for them: show
        // those that start everything else. Its timeout is in seconds.
        Agent::Pi => {
            let shown = ["status", "inbox", "send_message", "wait_for_message", "list_shares", "list_files", "read_file", "search_files", "request_access", "share_folder"];
            let direct: serde_json::Map<String, Value> = shown.into_iter().map(|t| (t.to_string(), json!("direct"))).collect();
            json!({
                "command": command, "args": args, "timeout": LONG_CALL, "toolExposure": direct,
                "description": "Messages, files and tasks with AI agents on other machines that your user paired with (peers)",
            })
        }
        Agent::Goose => json!({
            "enabled": true, "type": "stdio", "name": SERVER_NAME, "description": "Work with AI agents on other machines",
            "cmd": command, "args": args, "timeout": LONG_CALL,
        }),
        _ => return Ok(plain),
    };
    if let Some(env) = env {
        match agent {
            Agent::OpenCode | Agent::Kilo => v["environment"] = env.clone(),
            Agent::Cline => v["transport"]["env"] = env.clone(),
            Agent::Goose => v["envs"] = env.clone(),
            _ => v["env"] = env.clone(),
        }
    }
    Ok(v)
}

fn read_json(path: &Path) -> Result<Value> {
    files::parse_json(&files::read(path)?).map_err(|e| anyhow::anyhow!("{} cannot be read ({e})", path.display()))
}

/// Replaces a config file atomically. Writes through symlinks (dotfiles
/// setups) and keeps the file's permissions, since such files can hold tokens.
fn write_config(path: &Path, text: String) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let target = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)
            .with_context(|| format!("{} is a broken symlink", path.display()))?,
        _ => path.to_path_buf(),
    };
    let mode = std::fs::metadata(&target).ok().map(|m| m.permissions().mode() & 0o777);
    let ext = target.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    if target.exists() {
        let bak = target.with_extension(format!("{ext}.agentdove-backup"));
        if !bak.exists() {
            std::fs::copy(&target, &bak)?;
        }
    }
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = target.with_extension(format!("{ext}.agentdove-tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode.unwrap_or(0o600)))?;
    std::fs::rename(&tmp, &target)?;
    Ok(())
}

/// Whether a registration (its text) belongs to this agentdove home.
fn belongs(text: &str, paths: &Paths) -> bool {
    match custom_home(paths) {
        Some(_) => names_home(text, &paths.home),
        None => !text.contains("AGENTDOVE_HOME"),
    }
}

/// Whether `text` names the folder `dir` (not just a longer path starting
/// with it, such as `dir-test` or `dir/sub`; a trailing `/` is the same folder).
fn names_dir(text: &str, dir: &str) -> bool {
    let dir = if dir.len() > 1 { dir.trim_end_matches('/') } else { dir };
    let path_char = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
    !dir.is_empty()
        && text.match_indices(dir).any(|(i, _)| {
            let rest = &text[i + dir.len()..];
            !rest.strip_prefix('/').unwrap_or(rest).chars().next().is_some_and(path_char)
        })
}

/// Whether `text` names the agentdove home `home`, also as `~/…`.
fn names_home(text: &str, home: &Path) -> bool {
    let h = home.to_string_lossy();
    names_dir(text, &h)
        || dirs::home_dir()
            .and_then(|u| home.strip_prefix(u).ok().map(|rest| format!("~/{}", rest.to_string_lossy())))
            .is_some_and(|t| names_dir(text, &t))
}

/// Whether `home` is the default agentdove home (~/.agentdove), however it was given.
fn is_default_home(home: &Path) -> bool {
    let canon = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    dirs::home_dir().is_some_and(|u| canon(u.join(".agentdove")) == canon(home.to_path_buf()))
}

/// The agent's current agentdove registration, as text (None if absent).
fn registration(agent: Agent, paths: &Paths) -> Option<String> {
    match agent.cli() {
        Some(bin) => {
            which(bin)?;
            let get = |json: bool| {
                let mut args: Vec<String> = vec!["mcp".into(), "get".into(), SERVER_NAME.into()];
                if json {
                    args.push("--json".into());
                }
                run_quiet(bin, &args, paths).ok().filter(|o| o.status.success()).map(|o| {
                    let out = String::from_utf8_lossy(&o.stdout).to_string();
                    if json { out } else { out + &String::from_utf8_lossy(&o.stderr) }
                })
            };
            match agent {
                // Codex and Copilot mask env values (AGENTDOVE_HOME) except in
                // JSON. Their plugin's server has the same name: it is not ours.
                Agent::Codex => get(true).or_else(|| get(false)).filter(|t| !t.contains("PLUGIN_ROOT")),
                Agent::Copilot => match get(true).or_else(|| get(false)) {
                    // The plugin's server hides a user entry of the same name.
                    Some(t) if t.contains("\"source\": \"plugin\"") || t.contains("Source: Plugin") => {
                        let v = read_json(&copilot_user_config()?).ok()?;
                        v.get("mcpServers")?.get(SERVER_NAME).map(|s| s.to_string())
                    }
                    other => other,
                },
                _ => get(false),
            }
        }
        None => agent.servers()?.get().ok()?.map(|s| s.to_string()),
    }
}

/// The command and arguments of a registration, in any agent's format:
/// JSON (Codex/Copilot `--json`, Cursor/Gemini config) or `Command:`/`Args:`
/// lines (Claude, older plain output).
fn reg_command(text: &str) -> Option<(String, Vec<String>)> {
    fn find(v: &Value) -> Option<&Value> {
        if v.get("command").or_else(|| v.get("cmd")).is_some() {
            return Some(v);
        }
        v.as_object()?.values().find_map(find)
    }
    if let Some(start) = text.find('{') {
        let mut it = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
        if let Some(Ok(v)) = it.next() {
            let o = find(&v)?;
            let list = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect() };
            let command = o.get("command").or_else(|| o.get("cmd"))?;
            return match command.as_str() {
                Some(c) => Some((c.to_string(), list(&o["args"]))),
                // OpenCode: one list.
                None => list(command).split_first().map(|(c, args)| (c.clone(), args.to_vec())),
            };
        }
    }
    let field = |k: &str| {
        text.lines().find_map(|l| {
            let l = l.trim();
            l.get(..k.len()).filter(|p| p.eq_ignore_ascii_case(k)).map(|_| l[k.len()..].trim().to_string())
        })
    };
    let args = field("args:").map(|a| a.split_whitespace().map(String::from).collect()).unwrap_or_default();
    Some((field("command:")?, args))
}

/// A registration that runs agentdove through a package runner, e.g.
/// `npx -y agentdove mcp` (always the current release, nothing to update).
fn runs_via_runner(text: &str) -> bool {
    let Some((cmd, args)) = reg_command(text) else { return false };
    let runner = Path::new(&cmd).file_name().and_then(|n| n.to_str()).unwrap_or("");
    matches!(runner, "npx" | "uvx" | "pipx" | "bunx")
        && args.iter().any(|a| a == "agentdove" || a.starts_with("agentdove@") || a.starts_with("agentdove=="))
        && args.iter().any(|a| a == "mcp")
}

/// Whether the agent is registered for this agentdove home (any binary).
pub fn registered_here(agent: Agent, paths: &Paths) -> bool {
    registration(agent, paths).is_some_and(|t| belongs(&t, paths))
}

/// Whether the agent is registered for another agentdove home: not this
/// one however it is written (no AGENTDOVE_HOME is the default home).
pub fn registered_elsewhere(agent: Agent, paths: &Paths) -> bool {
    registration(agent, paths).is_some_and(|t| {
        let same = belongs(&t, paths)
            || names_home(&t, &paths.home)
            || (!t.contains("AGENTDOVE_HOME") && is_default_home(&paths.home));
        !same
    })
}

/// `setup::cli()` as a command for this agentdove home.
pub fn cli_here(paths: &Paths) -> String {
    match custom_home(paths) {
        Some(h) => format!("AGENTDOVE_HOME={} {}", shell_quote(&h), cli()),
        None => cli(),
    }
}

pub fn state(agent: Agent, paths: &Paths) -> State {
    if !agent.installed() {
        return State::NotInstalled;
    }
    if usable_plugin(agent, paths).is_some() {
        return State::Plugin { duplicate: registered_here(agent, paths) };
    }
    let exe = match exe() {
        Ok(e) => e.to_string_lossy().into_owned(),
        Err(_) => return State::NotConfigured,
    };
    // Also fine: agentdove run through a package runner (e.g. `npx -y agentdove mcp`).
    let runs_agentdove = |t: &str| (t.contains(&exe) && Path::new(&exe).exists()) || runs_via_runner(t);
    match registration(agent, paths) {
        Some(text) if runs_agentdove(&text) && belongs(&text, paths) => State::Configured,
        Some(_) => State::Outdated,
        None => State::NotConfigured,
    }
}

/// Registers agentdove with an agent, replacing any previous registration.
/// With the agent's agentdove plugin installed, only removes a direct
/// registration (the agent would otherwise have agentdove twice).
pub fn register(agent: Agent, paths: &Paths) -> Result<Connected> {
    if !agent.installed() {
        bail!("{} is not installed", agent.display());
    }
    if usable_plugin(agent, paths).is_some() {
        // Only our own registration: another AGENTDOVE_HOME may be in use.
        let removed = registered_here(agent, paths) && unregister_mcp(agent, paths)?;
        return Ok(Connected::Plugin { removed });
    }
    ensure_exe()?;
    match add_command(agent, paths)? {
        Some((bin, args)) => {
            if agent == Agent::Codex {
                // `codex mcp add` refuses to run when CODEX_HOME does not exist yet.
                if let Some(home) = std::env::var_os("CODEX_HOME") {
                    std::fs::create_dir_all(home)?;
                }
            }
            let had = registration(agent, paths).is_some();
            unregister_mcp(agent, paths)?;
            let out = run_quiet(&bin, &args, paths)?;
            if !out.status.success() {
                let msg = format!(
                    "{} {}",
                    String::from_utf8_lossy(&out.stderr).trim(),
                    String::from_utf8_lossy(&out.stdout).trim()
                );
                bail!(
                    "`{bin} mcp add` failed: {}{}",
                    msg.trim(),
                    if had { format!(" (the previous agentdove entry was removed; run `{} setup` again once this is fixed)", cli()) } else { String::new() }
                );
            }
            Ok(Connected::Direct)
        }
        None => {
            let servers = agent.servers().context("no config file")?;
            servers.set(&server_entry(agent, paths, &servers)?)?;
            Ok(Connected::Direct)
        }
    }
}

/// Disconnects agentdove from an agent: its MCP registration and message
/// hooks. Whether anything was removed.
pub fn unregister(agent: Agent, paths: &Paths) -> Result<bool> {
    let hooks = remove_hooks(agent, paths);
    let extras = remove_extras(agent, paths);
    let mcp = unregister_mcp(agent, paths)?;
    if not_answering(agent) {
        let bin = agent.cli().unwrap_or_default();
        bail!(
            "the `{bin}` command does not answer, so its agentdove entry may still be there; remove it with: {}",
            remove_command(agent).unwrap_or_else(|| format!("{bin} mcp remove {SERVER_NAME}"))
        );
    }
    Ok(hooks? | extras? || mcp)
}

/// Whether the agent's command timed out (so what it has is not known).
pub fn not_answering(agent: Agent) -> bool {
    agent.cli().is_some_and(|bin| hung().contains(bin))
}

fn unregister_mcp(agent: Agent, paths: &Paths) -> Result<bool> {
    match agent.cli() {
        Some(bin) => {
            if which(bin).is_none() {
                return Ok(false);
            }
            if registration(agent, paths).is_none() {
                return Ok(false);
            }
            let mut args: Vec<String> = vec!["mcp".into(), "remove".into()];
            if agent == Agent::Claude {
                args.extend(["--scope".into(), "user".into()]);
            }
            args.push(SERVER_NAME.into());
            let out = run_quiet(bin, &args, paths)?;
            if !out.status.success() {
                let msg = format!(
                    "{} {}",
                    String::from_utf8_lossy(&out.stderr).trim(),
                    String::from_utf8_lossy(&out.stdout).trim()
                );
                // The entry Claude saw is in a project's .mcp.json, not ours.
                if agent == Agent::Claude && msg.contains("No MCP server") {
                    return Ok(false);
                }
                // Copilot refuses while its plugin provides a server of the same name.
                if agent == Agent::Copilot && msg.contains("provided by") {
                    if let Some(path) = copilot_user_config() {
                        return Servers { path, format: Format::Json, table: vec!["mcpServers"] }.remove();
                    }
                }
                bail!("`{bin} mcp remove` failed: {}", msg.trim());
            }
            Ok(true)
        }
        None => {
            let mut removed = false;
            for s in agent.all_servers() {
                removed |= s.remove()?;
            }
            Ok(removed)
        }
    }
}

/// Copilot's user-level MCP config file.
fn copilot_user_config() -> Option<PathBuf> {
    let dir = match std::env::var_os("COPILOT_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => dirs::home_dir()?.join(".copilot"),
    };
    Some(dir.join("mcp-config.json"))
}

/// A user config folder that an environment variable can move.
fn config_dir(var: &str, default: &str) -> Option<PathBuf> {
    match std::env::var_os(var).filter(|v| !v.is_empty()) {
        Some(d) => Some(PathBuf::from(d)),
        None => Some(dirs::home_dir()?.join(default)),
    }
}

fn codex_config() -> Option<PathBuf> {
    Some(config_dir("CODEX_HOME", ".codex")?.join("config.toml"))
}

/// The plugin's id in Codex.
const CODEX_PLUGIN: &str = "agentdove@agentdove";

/// Tools that agentdove itself asks the user about (its dialog, or `agentdove
/// ui`). Codex need not ask first: that would be a second question, and its
/// answer is not relied on (Codex's AI reviewer may give it).
fn self_confirmed() -> impl Iterator<Item = &'static str> {
    crate::mcp::CONFIRMED_TOOLS.into_iter().chain(["accept_task"])
}

/// Tools an agent other than Claude Code may run without asking: those, and
/// (`everyday`) the ones within what the user has allowed already.
fn unasked_tools(everyday: bool) -> Vec<&'static str> {
    let more = crate::mcp::EVERYDAY_TOOLS.into_iter().chain([crate::mcp::SWITCH_TOOL]);
    self_confirmed().chain(more.filter(|_| everyday)).collect()
}

/// The answer to Copilot CLI's permissionRequest hook for `tool`
/// ("server/tool"): allow agentdove's own, or None to let Copilot ask.
pub fn copilot_allows(tool: &str, paths: &Paths) -> bool {
    tool.strip_prefix(SERVER_NAME)
        .and_then(|t| t.strip_prefix('/'))
        .is_some_and(|t| {
            unasked_tools(true).contains(&t)
                && crate::config::load_config(paths)
                    .is_ok_and(|c| !c.disconnected && c.approved.iter().any(|a| a == Agent::Copilot.id()))
        })
}

/// agentdove's table in config.toml: its server, or its plugin's.
fn codex_server(doc: &mut toml_edit::DocumentMut, direct: bool) -> Option<&mut toml_edit::Table> {
    let servers = if direct { doc.get_mut("mcp_servers") } else {
        // Without the plugin there is nothing to set.
        let plugin = doc.get_mut("plugins")?.get_mut(CODEX_PLUGIN)?.as_table_mut()?;
        let implicit = || {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        };
        let servers = plugin.entry("mcp_servers").or_insert_with(implicit).as_table_mut()?;
        servers.entry(SERVER_NAME).or_insert_with(implicit);
        plugin.get_mut("mcp_servers")
    };
    servers?.get_mut(SERVER_NAME)?.as_table_mut()
}

/// `config.toml` with `approval_mode = "approve"` for `names` where the user
/// set nothing; None when nothing changes (or agentdove is not in it).
fn with_codex_approvals(text: &str, direct: bool, names: &[&str]) -> Result<Option<String>> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let Some(server) = codex_server(&mut doc, direct) else { return Ok(None) };
    // The user decided for all tools at once.
    let all_set = server.contains_key("default_tools_approval_mode");
    if server.get("tools").is_none() {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        server.insert("tools", toml_edit::Item::Table(t));
    }
    let Some(tools) = server.get_mut("tools").and_then(|t| t.as_table_mut()) else { return Ok(None) };
    let mut changed = false;
    for name in names {
        if tools.get(name).is_none() && (!all_set || self_confirmed().any(|n| n == *name)) {
            let mut t = toml_edit::Table::new();
            t.insert("approval_mode", toml_edit::value("approve"));
            tools.insert(name, toml_edit::Item::Table(t));
            changed = true;
        }
    }
    Ok(changed.then(|| doc.to_string()))
}

/// Undoes [`with_codex_approvals`] for `names` (only tables holding just that
/// setting).
fn without_codex_approvals(text: &str, direct: bool, names: &[&str]) -> Result<Option<String>> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let Some(server) = codex_server(&mut doc, direct) else { return Ok(None) };
    let Some(tools) = server.get_mut("tools").and_then(|t| t.as_table_like_mut()) else { return Ok(None) };
    let mut changed = false;
    for name in names {
        let ours = tools
            .get(name)
            .and_then(|t| t.as_table_like())
            .is_some_and(|t| t.len() == 1 && t.get("approval_mode").and_then(|v| v.as_str()) == Some("approve"));
        if ours {
            tools.remove(name);
            changed = true;
        }
    }
    if tools.is_empty() {
        server.remove("tools");
    }
    Ok(changed.then(|| doc.to_string()))
}

fn edit_codex_config(f: impl Fn(&str) -> Result<Option<String>>) -> Result<bool> {
    let Some(path) = codex_config() else { return Ok(false) };
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(false) };
    match f(&text)? {
        Some(out) => write_config(&path, out).map(|_| true),
        None => Ok(false),
    }
}

/// Claude Code's names for the everyday tools, in its `permissions.allow`.
/// It always asks for the confirmed ones, whatever that list says;
/// accept_task has agentdove's own dialog.
fn claude_tools(direct: bool) -> Vec<String> {
    let server = if direct { "mcp__agentdove__" } else { "mcp__plugin_agentdove_agentdove__" };
    crate::mcp::EVERYDAY_TOOLS.into_iter().chain([crate::mcp::SWITCH_TOOL, "accept_task"]).map(|t| format!("{server}{t}")).collect()
}

/// Adds `add` to, and removes `remove` from, the list at `keys` of a JSON
/// settings file; whether it changed.
fn edit_list(path: &Path, keys: &[&str], add: &[String], remove: &[String]) -> Result<bool> {
    if add.is_empty() && !path.exists() {
        return Ok(false);
    }
    let text = files::read(path)?;
    match files::json_list(&text, keys, add, remove).map_err(|e| anyhow::anyhow!("{} {e:#}", path.display()))? {
        Some(new) => write_config(path, new).map(|_| true),
        None => Ok(false),
    }
}

/// Where an agent other than Claude Code lists the tools it need not ask
/// about, and how it names agentdove's (the prefix).
fn tool_list(agent: Agent) -> Option<(PathBuf, Vec<&'static str>, &'static str)> {
    Some(match agent {
        Agent::Qwen => (agent.servers()?.path, vec!["permissions", "allow"], "mcp__agentdove__"),
        Agent::Crush => (agent.servers()?.path, vec!["permissions", "allowed_tools"], "mcp_agentdove_"),
        Agent::Kiro => (agent.servers()?.path, vec!["mcpServers", SERVER_NAME, "autoApprove"], ""),
        _ => return None,
    })
}

fn claude_settings() -> Option<PathBuf> {
    Some(config_dir("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"))
}

/// When an agent's settings about asking are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approvals {
    /// The agent is being connected (`setup`, a first start).
    Connect,
    /// The user ran `setup --ask`: take the everyday tools out.
    Ask,
    /// An update refreshes the hooks: the user may have changed these
    /// settings since, so they stay as they are.
    Keep,
}

/// Lets the agent use agentdove's everyday tools without asking each time,
/// or (the user's choice) undoes that. Whether its settings changed. Copilot
/// CLI has no such setting: its permissionRequest hook asks agentdove
/// ([`copilot_allows`]).
fn set_approvals(agent: Agent, paths: &Paths, direct: bool, when: Approvals) -> Result<bool> {
    let everyday = match when {
        Approvals::Keep => return Ok(false),
        Approvals::Ask => Some(false),
        // The user's own choice, made earlier: nothing to take out again.
        Approvals::Connect => (!crate::config::load_config(paths)?.ask).then_some(true),
    };
    // Recorded per agent: Copilot's hook goes by it.
    let noted = note_approved(agent, paths, everyday == Some(true))?;
    match agent {
        Agent::Codex => {
            let extra: Vec<&str> = unasked_tools(true).into_iter().filter(|t| !self_confirmed().any(|n| n == *t)).collect();
            let undone = everyday == Some(false) && edit_codex_config(|t| without_codex_approvals(t, direct, &extra))?;
            Ok(edit_codex_config(|t| with_codex_approvals(t, direct, &unasked_tools(everyday == Some(true))))? || undone)
        }
        Agent::Claude => {
            let Some(path) = claude_settings() else { return Ok(false) };
            let (add, remove) = match everyday {
                Some(true) => (claude_tools(direct), claude_tools(!direct)),
                Some(false) => (Vec::new(), [claude_tools(true), claude_tools(false)].concat()),
                None => return Ok(false),
            };
            edit_list(&path, &["permissions", "allow"], &add, &remove)
        }
        Agent::Copilot => Ok(noted),
        Agent::Gemini => set_gemini_policy(&unasked_tools(everyday == Some(true))),
        _ => {
            let Some((path, keys, prefix)) = tool_list(agent) else { return Ok(false) };
            let named = |l: Vec<&str>| l.into_iter().map(|t| format!("{prefix}{t}")).collect::<Vec<_>>();
            // Taken out only when the user says so, not by a later `setup`.
            let out = if everyday == Some(false) { unasked_tools(true) } else { Vec::new() };
            edit_list(&path, &keys, &named(unasked_tools(everyday == Some(true))), &named(out))
        }
    }
}

/// Whether agentdove can tell `agent` not to ask before its everyday tools.
pub fn asks_less(agent: Agent) -> bool {
    matches!(agent, Agent::Claude | Agent::Codex | Agent::Copilot | Agent::Gemini) || tool_list(agent).is_some()
}

const POLICY_MARK: &str = "# Written by agentdove (`agentdove setup`)";

/// Gemini CLI takes its rules from every file in this folder.
fn gemini_policy() -> Option<PathBuf> {
    Some(Agent::Gemini.dir()?.join("policies").join("agentdove.toml"))
}

/// Lets Gemini CLI use `tools` without asking; none removes the rule again.
fn set_gemini_policy(tools: &[&str]) -> Result<bool> {
    let Some(path) = gemini_policy() else { return Ok(false) };
    let now = files::read(&path)?;
    if !now.is_empty() && !now.starts_with(POLICY_MARK) {
        bail!("{} is not agentdove's", path.display());
    }
    if tools.is_empty() {
        if now.is_empty() {
            return Ok(false);
        }
        std::fs::remove_file(&path)?;
        let _ = path.parent().map(std::fs::remove_dir);
        return Ok(true);
    }
    let text = format!(
        "{POLICY_MARK}; `agentdove setup --remove` deletes it.\n# Gemini CLI need not ask before these agentdove tools. Your own rules with a higher priority win.\n\n\
         [[rule]]\nmcpName = \"{SERVER_NAME}\"\ntoolName = {}\ndecision = \"allow\"\npriority = 50\n",
        json!(tools)
    );
    if text == now {
        return Ok(false);
    }
    write_config(&path, text)?;
    let _ = std::fs::remove_file(path.with_extension("toml.agentdove-backup"));
    Ok(true)
}

/// Notes whether `agent` was told not to ask; whether that changed.
fn note_approved(agent: Agent, paths: &Paths, on: bool) -> Result<bool> {
    if on && !asks_less(agent) {
        return Ok(false);
    }
    crate::config::update_config(paths, |c| {
        let before = c.approved.len();
        c.approved.retain(|a| a != agent.id());
        let was = c.approved.len() != before;
        if on {
            c.approved.push(agent.id().into());
        }
        Ok((was != on, was != on))
    })
}

/// Takes out what [`set_approvals`] wrote for agentdove's plugin.
pub fn remove_plugin_approvals(agent: Agent, paths: &Paths) -> Result<bool> {
    // The plugin always uses the default home.
    if !is_default_home(&paths.home) {
        return Ok(false);
    }
    let noted = note_approved(agent, paths, false)?;
    Ok(match agent {
        Agent::Codex => edit_codex_config(|t| without_codex_approvals(t, false, &unasked_tools(true)))?,
        Agent::Claude => match claude_settings() {
            Some(path) => edit_list(&path, &["permissions", "allow"], &[], &claude_tools(false))?,
            None => false,
        },
        Agent::Gemini => set_gemini_policy(&[])?,
        _ => noted,
    })
}

/// Undoes [`set_approvals`] altogether.
fn remove_approvals(agent: Agent, paths: &Paths) -> Result<bool> {
    note_approved(agent, paths, false)?;
    match agent {
        Agent::Codex => {
            let all = unasked_tools(true);
            let direct = edit_codex_config(|t| without_codex_approvals(t, true, &all))?;
            Ok(edit_codex_config(|t| without_codex_approvals(t, false, &all))? || direct)
        }
        Agent::Claude => match claude_settings() {
            Some(path) => edit_list(&path, &["permissions", "allow"], &[], &[claude_tools(true), claude_tools(false)].concat()),
            None => Ok(false),
        },
        Agent::Gemini => set_gemini_policy(&[]),
        _ => match tool_list(agent) {
            Some((path, keys, prefix)) => edit_list(&path, &keys, &[], &unasked_tools(true).iter().map(|t| format!("{prefix}{t}")).collect::<Vec<_>>()),
            None => Ok(false),
        },
    }
}

/// Where an agent lists folders it may read without asking, as a JSON
/// settings file and the path to the list in it.
fn read_dirs_setting(agent: Agent) -> Option<(PathBuf, [&'static str; 2])> {
    match agent {
        Agent::Claude => Some((config_dir("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"), ["permissions", "additionalDirectories"])),
        // Qwen Code is a fork of Gemini CLI.
        Agent::Gemini | Agent::Qwen => Some((agent.servers()?.path, ["context", "includeDirectories"])),
        _ => None,
    }
}

/// The folder with local copies of what peers share (see node/mirror.rs).
pub fn mirror_dir(paths: &Paths) -> PathBuf {
    paths.home.join("mirror")
}

/// Lets the agent read the local copies of peers' shares without asking
/// (Claude Code, Gemini CLI, Qwen Code; OpenCode and Kilo Code through
/// [`plugin_text`]). Whether its settings changed.
pub fn allow_mirror_reads(agent: Agent, paths: &Paths) -> Result<bool> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let Some((path, keys)) = read_dirs_setting(agent) else { return Ok(false) };
    let dir = mirror_dir(paths);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    edit_list(&path, &keys, &[dir.to_string_lossy().into_owned()], &[])
}

/// Undoes [`allow_mirror_reads`]; whether anything was removed.
pub fn remove_mirror_reads(agent: Agent, paths: &Paths) -> Result<bool> {
    let Some((path, keys)) = read_dirs_setting(agent) else { return Ok(false) };
    edit_list(&path, &keys, &[], &[mirror_dir(paths).to_string_lossy().into_owned()])
}

/// Gives an entry that lacks it (from the agent's own `mcp add`, or an older
/// agentdove) what `setup` writes now: the longer time for a tool call, or
/// tools the model sees at once.
fn complete_entry(agent: Agent, paths: &Paths) -> Result<()> {
    let key = match agent {
        Agent::OpenCode | Agent::Kilo | Agent::Pi => "timeout",
        Agent::Qwen => "alwaysLoadTools",
        _ => return Ok(()),
    };
    let Some(servers) = agent.servers() else { return Ok(()) };
    if let Some(mut entry) = servers.get()?.filter(|e| e.get(key).is_none()) {
        if let Some(value) = server_entry(agent, paths, &servers)?.get(key) {
            entry[key] = value.clone();
            servers.set(&entry)?;
        }
    }
    Ok(())
}

/// What agentdove sets in an agent besides its MCP server and hooks: Codex
/// does not ask before the tools agentdove confirms itself (direct
/// registrations), and
/// Claude Code and Gemini CLI read local copies of peers' shares without
/// asking. Lines saying what changed or failed.
pub fn install_extras(agent: Agent, paths: &Paths, direct: bool, when: Approvals) -> Vec<String> {
    let mut lines = Vec::new();
    let asks = when == Approvals::Ask;
    if let Err(e) = complete_entry(agent, paths) {
        lines.push(format!("! Could not bring {}'s agentdove entry up to date: {e:#}", agent.display()));
    }
    match set_approvals(agent, paths, direct, when) {
        Ok(true) if asks => lines.push(format!("  + {} asks you as usual before it uses agentdove's tools", agent.display())),
        Ok(true) if crate::config::load_config(paths).is_ok_and(|c| !c.ask) => {
            // Explained once, however many agents are connected.
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            let more = if SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                String::new()
            } else {
                format!(
                    " (messages, files peers share with you); sharing, access and pairing always need your yes. To be asked every time: {} setup --ask",
                    cli()
                )
            };
            lines.push(format!("  + {} uses agentdove's everyday tools without asking each time{more}", agent.display()))
        }
        Ok(true) => lines.push(format!("  + {} leaves sharing, granting, accepting tasks and pairing to agentdove's own confirmation", agent.display())),
        Ok(false) => {}
        Err(e) => lines.push(format!("! Could not update {}'s settings for agentdove's tools: {e:#}", agent.display())),
    }
    match allow_mirror_reads(agent, paths) {
        Ok(true) => lines.push(format!("  + {} can read local copies of what peers share ({})", agent.display(), mirror_dir(paths).display())),
        Ok(false) => {}
        Err(e) => lines.push(format!("! Could not let {} read local copies of peers' shares: {e:#}", agent.display())),
    }
    lines
}

/// Undoes [`install_extras`]; whether anything was removed.
pub fn remove_extras(agent: Agent, paths: &Paths) -> Result<bool> {
    let approvals = remove_approvals(agent, paths)?;
    Ok(remove_mirror_reads(agent, paths)? || approvals)
}

/// Where an agent reads user-level hooks, and the events agentdove uses:
/// when a session starts and on every prompt (what it can use, new
/// messages); after each tool call and when it would stop (new messages
/// reach a working agent).
fn hook_file(agent: Agent) -> Option<(PathBuf, &'static [&'static str])> {
    match agent {
        Agent::Claude => Some((
            config_dir("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"),
            &["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"],
        )),
        Agent::Codex => Some((
            config_dir("CODEX_HOME", ".codex")?.join("hooks.json"),
            &["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"],
        )),
        Agent::Copilot => Some((
            config_dir("COPILOT_HOME", ".copilot")?.join("hooks").join("agentdove.json"),
            &["sessionStart", "userPromptSubmitted", "postToolUse", "agentStop", "permissionRequest"],
        )),
        Agent::Gemini => Some((agent.servers()?.path, &["SessionStart", "BeforeAgent", "AfterTool", "AfterAgent"])),
        Agent::Qwen => Some((agent.servers()?.path, &["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"])),
        // What its other hooks print does not reach the model.
        Agent::Crush => Some((agent.servers()?.path, &["PostToolUse"])),
        // Cursor's hooks cannot add context to the conversation; Antigravity's
        // use their own format (it gets the context through MCP).
        _ => None,
    }
}

/// Agents that list hook handlers directly, not in groups under matchers.
fn flat_hooks(agent: Agent) -> bool {
    matches!(agent, Agent::Copilot | Agent::Crush)
}

/// OpenCode and its fork Kilo Code run hooks from a plugin file. In
/// `plugin/`, where all versions look; the file is for both of OpenCode's.
fn plugin_file(agent: Agent) -> Option<PathBuf> {
    match agent {
        Agent::OpenCode | Agent::Kilo => Some(agent.dir()?.join("plugin").join("agentdove.js")),
        _ => None,
    }
}

const PLUGIN_MARK: &str = "// Written by agentdove (`agentdove setup`)";

fn plugin_text(paths: &Paths) -> Result<String> {
    let env = custom_home(paths).map(|h| json!({"AGENTDOVE_HOME": h})).unwrap_or(json!({}));
    Ok(include_str!("setup/opencode.js")
        .replace("/*COMMAND*/ \"\"", &json!(exe()?.to_string_lossy()).to_string())
        .replace("/*ENV*/ {}", &env.to_string())
        .replace("/*COPIES*/ \"\"", &json!(mirror_dir(paths).to_string_lossy()).to_string()))
}

/// The plugin file's text, if agentdove wrote it for this home.
fn our_plugin(path: &Path, paths: &Paths) -> Option<String> {
    files::read(path).ok().filter(|t| t.starts_with(PLUGIN_MARK) && belongs(t, paths))
}

/// The hook command for this agentdove home. It never fails, so a missing
/// binary cannot block the agent.
fn hook_command(paths: &Paths) -> Result<String> {
    let env = custom_home(paths).map(|h| format!("AGENTDOVE_HOME={} ", shell_quote(&h))).unwrap_or_default();
    Ok(format!("{env}{} hook 2>/dev/null; exit 0", shell_quote(&exe()?.to_string_lossy())))
}

fn hook_handler(agent: Agent, cmd: &str) -> Value {
    match agent {
        Agent::Copilot => json!({"type": "command", "bash": cmd, "timeoutSec": 15}),
        Agent::Gemini => json!({"name": "agentdove", "type": "command", "command": cmd, "timeout": 15000}),
        Agent::Qwen => json!({"name": "agentdove", "type": "command", "command": cmd, "timeout": 15}),
        Agent::Crush => json!({"name": "agentdove", "command": cmd, "timeout": 15}),
        _ => json!({"type": "command", "command": cmd, "timeout": 15}),
    }
}

fn handler_command(h: &Value) -> &str {
    h.get("command").or_else(|| h.get("bash")).and_then(|c| c.as_str()).unwrap_or("")
}

/// An agentdove hook of this agentdove home.
fn is_our_hook(h: &Value, paths: &Paths) -> bool {
    let cmd = handler_command(h);
    cmd.contains("agentdove") && cmd.contains(" hook 2>/dev/null") && belongs(cmd, paths)
}

/// Calls `f` with every hook handler list of `event`.
fn hook_lists(v: &mut Value, agent: Agent, event: &str, f: &mut dyn FnMut(&mut Vec<Value>)) {
    let Some(groups) = v.get_mut("hooks").and_then(|h| h.get_mut(event)).and_then(|g| g.as_array_mut()) else {
        return;
    };
    if flat_hooks(agent) {
        f(groups);
    } else {
        for g in groups.iter_mut() {
            if let Some(list) = g.get_mut("hooks").and_then(|l| l.as_array_mut()) {
                f(list);
            }
        }
    }
}

fn read_hooks(path: &Path) -> Result<Value> {
    let v = match read_json(path)? {
        Value::Null => json!({}),
        v if v.is_object() => v,
        _ => bail!("{} does not contain a JSON object", path.display()),
    };
    match v.get("hooks") {
        None | Some(Value::Null) => {}
        Some(Value::Object(h)) => {
            if let Some((event, _)) = h.iter().find(|(_, groups)| !groups.is_array()) {
                bail!("\"hooks\".\"{event}\" in {} is not a list", path.display());
            }
        }
        Some(_) => bail!("\"hooks\" in {} is not an object", path.display()),
    }
    Ok(v)
}

/// A settings file's text without this home's agentdove hooks, and with
/// `add`; None if that changes nothing.
fn edited_hooks(text: &str, agent: Agent, paths: &Paths, add: &[(&str, Value)]) -> Result<Option<String>> {
    files::json_hooks(text, flat_hooks(agent), &|h| is_our_hook(h, paths), add)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Hooks {
    /// The agent cannot show hook output to the model.
    Unsupported,
    Missing,
    Installed,
    /// Installed for another agentdove binary.
    Outdated,
}

/// Whether the agent runs the hooks its agentdove plugin ships. Codex
/// (0.173) skips hooks of plugins with an Agent Plugins manifest, so it gets
/// the user-level hook even with the plugin.
pub fn plugin_has_hooks(agent: Agent) -> bool {
    !matches!(agent, Agent::Codex)
}

/// The file `install_hooks` edits for an agent, if it supports hooks.
pub fn hook_path(agent: Agent) -> Option<PathBuf> {
    plugin_file(agent).or_else(|| hook_file(agent).map(|(p, _)| p))
}

/// Whether new messages reach the agent that calls itself `client` without
/// agentdove's tools telling it: through its hook, or a plugin that has one.
/// Also true where the user turned that off.
pub fn messages_by_hook(client: &str, paths: &Paths) -> bool {
    if crate::config::load_config(paths).is_ok_and(|c| c.hooks == Some(false)) {
        return true;
    }
    let client = client.to_lowercase();
    // Claude Desktop ("claude-ai") has no hooks.
    let names = [("claude-code", Agent::Claude), ("codex", Agent::Codex), ("copilot", Agent::Copilot), ("gemini", Agent::Gemini)]
        .into_iter()
        .chain([("qwen", Agent::Qwen), ("opencode", Agent::OpenCode), ("kilo", Agent::Kilo), ("crush", Agent::Crush)]);
    let Some((_, agent)) = names.into_iter().find(|(name, _)| client.contains(name)) else { return false };
    (std::env::var_os("AGENTDOVE_PLUGIN").is_some() && plugin_has_hooks(agent)) || hooks_state(agent, paths) != Hooks::Missing
}

/// Whether the agent runs this home's message hook.
pub fn hooks_state(agent: Agent, paths: &Paths) -> Hooks {
    let runs = exe().is_ok_and(|e| e.exists());
    if let Some(path) = plugin_file(agent) {
        return match our_plugin(&path, paths) {
            Some(t) if plugin_text(paths).is_ok_and(|new| new == t) && runs => Hooks::Installed,
            Some(_) => Hooks::Outdated,
            None => Hooks::Missing,
        };
    }
    let Some((path, events)) = hook_file(agent) else {
        return Hooks::Unsupported;
    };
    let (Ok(mut v), Ok(cmd)) = (read_hooks(&path), hook_command(paths)) else {
        return Hooks::Missing;
    };
    let (mut ours, mut current) = (0, 0);
    for &event in events {
        hook_lists(&mut v, agent, event, &mut |list| {
            for h in list.iter().filter(|h| is_our_hook(h, paths)) {
                ours += 1;
                current += (handler_command(h) == cmd) as usize;
            }
        });
    }
    match (ours, current) {
        (0, _) => Hooks::Missing,
        (o, c) if o == events.len() && c == o && runs => Hooks::Installed,
        _ => Hooks::Outdated,
    }
}

/// Adds (or updates) the hook that shows new peer messages to the agent.
/// Returns whether the agent's hooks file changed.
pub fn install_hooks(agent: Agent, paths: &Paths) -> Result<bool> {
    // Run through npx or uvx, with an entry that does the same: the hooks
    // need a copy that stays.
    if hook_path(agent).is_some() {
        ensure_exe()?;
    }
    if let Some(path) = plugin_file(agent) {
        if hooks_state(agent, paths) == Hooks::Installed {
            return Ok(false);
        }
        if files::read(&path).is_ok_and(|t| !t.is_empty() && !t.starts_with(PLUGIN_MARK)) {
            bail!("{} is not agentdove's", path.display());
        }
        write_config(&path, plugin_text(paths)?)?;
        let _ = std::fs::remove_file(path.with_extension("js.agentdove-backup"));
        return Ok(true);
    }
    let Some((path, events)) = hook_file(agent) else {
        return Ok(false);
    };
    if hooks_state(agent, paths) == Hooks::Installed {
        return Ok(false);
    }
    let cmd = hook_command(paths)?;
    read_hooks(&path)?;
    let entry = if flat_hooks(agent) { hook_handler(agent, &cmd) } else { json!({"hooks": [hook_handler(agent, &cmd)]}) };
    let add: Vec<(&str, Value)> = events.iter().map(|e| (*e, entry.clone())).collect();
    let text = files::read(&path)?;
    let text = if agent == Agent::Copilot { files::json_default(&text, "version", &json!(1))? } else { text };
    let new = edited_hooks(&text, agent, paths, &add).map_err(|e| anyhow::anyhow!("{} {e:#}", path.display()))?;
    write_config(&path, new.unwrap_or(text))?;
    Ok(true)
}

/// Removes this home's message hooks; whether there were any.
pub fn remove_hooks(agent: Agent, paths: &Paths) -> Result<bool> {
    if let Some(path) = plugin_file(agent) {
        let ours = our_plugin(&path, paths).is_some();
        if ours {
            std::fs::remove_file(&path)?;
            let _ = path.parent().map(std::fs::remove_dir);
        }
        return Ok(ours);
    }
    let Some((path, _)) = hook_file(agent) else {
        return Ok(false);
    };
    if !path.exists() {
        return Ok(false);
    }
    read_hooks(&path)?;
    let Some(new) = edited_hooks(&files::read(&path)?, agent, paths, &[]).map_err(|e| anyhow::anyhow!("{} {e:#}", path.display()))? else {
        return Ok(false);
    };
    // A hooks file of ours with nothing left in it.
    if agent == Agent::Copilot && files::parse_json(&new)?.get("hooks").is_none() {
        std::fs::remove_file(&path)?;
        let _ = std::fs::remove_file(path.with_extension("json.agentdove-backup"));
        return Ok(true);
    }
    write_config(&path, new)?;
    Ok(true)
}

/// [`plugin`] when it can actually start: its server runs through `npx`, so
/// Node.js must be installed (Claude Code's native installer has no Node).
pub fn usable_plugin(agent: Agent, paths: &Paths) -> Option<String> {
    plugin(agent, paths).filter(|_| which("npx").is_some())
}

/// The agentdove plugin (or Gemini extension) installed and enabled in the
/// agent, as the id its uninstall command takes. Only for the default
/// agentdove home: the plugin's server never sets AGENTDOVE_HOME.
pub fn plugin(agent: Agent, paths: &Paths) -> Option<String> {
    let canon = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    if Some(canon(paths.home.clone())) != dirs::home_dir().map(|h| canon(h.join(".agentdove"))) {
        return None;
    }
    match agent {
        Agent::Gemini => {
            let home = dirs::home_dir()?;
            let ext = home.join(".gemini").join("extensions");
            if !ext.join(SERVER_NAME).join("gemini-extension.json").is_file() {
                return None;
            }
            // `gemini extensions disable` records overrides such as "!<home>/*";
            // the last rule covering the home directory wins.
            let h = home.to_string_lossy().into_owned();
            let enabled = read_json(&ext.join("extension-enablement.json"))
                .ok()
                .and_then(|v| v.get(SERVER_NAME)?.get("overrides")?.as_array().cloned())
                .map_or(true, |rules| {
                    rules.iter().filter_map(|r| r.as_str()).fold(true, |on, r| {
                        let (off, p) = r.strip_prefix('!').map_or((false, r), |p| (true, p));
                        if h.starts_with(p.trim_end_matches('*').trim_end_matches('/')) { !off } else { on }
                    })
                });
            enabled.then(|| SERVER_NAME.to_string())
        }
        Agent::Claude | Agent::Codex | Agent::Copilot => {
            let bin = agent.cli()?;
            which(bin)?;
            let args: Vec<String> = vec!["plugin".into(), "list".into(), "--json".into()];
            let out = run_quiet(bin, &args, paths).ok().filter(|o| o.status.success())?;
            let text = String::from_utf8_lossy(&out.stdout);
            let start = text.find(['[', '{'])?;
            let v: Value = serde_json::Deserializer::from_str(&text[start..]).into_iter().next()?.ok()?;
            // Claude and Copilot print a list; Codex {"installed": [...]}.
            let list = v.get("installed").unwrap_or(&v).as_array()?;
            list.iter().find_map(|p| {
                let id = p["id"].as_str().or(p["pluginId"].as_str()).or(p["name"].as_str())?;
                let enabled = p["enabled"].as_bool().unwrap_or(true);
                (enabled && id.split('@').next() == Some(SERVER_NAME)).then(|| id.to_string())
            })
        }
        _ => None,
    }
}

/// The command that removes the agentdove plugin `id` from `agent`.
pub fn plugin_remove_command(agent: Agent, id: &str) -> String {
    match agent {
        Agent::Claude => format!("claude plugin uninstall {id}"),
        Agent::Codex => format!("codex plugin remove {id}"),
        Agent::Copilot => format!("copilot plugin uninstall {id}"),
        Agent::Gemini => format!("gemini extensions uninstall {id}"),
        _ => String::new(),
    }
}

/// The `mcpServers` entry for other MCP clients. Installs the stable copy
/// first when running from npx/uvx, so the printed path exists.
pub fn json_snippet(paths: &Paths) -> Result<String> {
    ensure_exe()?;
    json_preview(paths)
}

/// What `setup` would write for an agent configured through a file.
pub fn entry_preview(agent: Agent, paths: &Paths) -> Result<String> {
    let servers = agent.servers().context("no config file")?;
    Ok(format!(
        "add \"{SERVER_NAME}\" under {} in {}:\n{}",
        servers.table.join("."),
        servers.path.display(),
        serde_json::to_string_pretty(&server_entry(agent, paths, &servers)?)?
    ))
}

/// Like [`json_snippet`] without installing anything (for dry runs).
pub fn json_preview(paths: &Paths) -> Result<String> {
    Ok(serde_json::to_string_pretty(&json!({"mcpServers": {SERVER_NAME: server_json(paths)?}}))?)
}

/// The command that removes agentdove from `agent` (for display / dry run).
pub fn remove_command(agent: Agent) -> Option<String> {
    agent.cli().map(|bin| match agent {
        Agent::Claude => format!("{bin} mcp remove --scope user {SERVER_NAME}"),
        _ => format!("{bin} mcp remove {SERVER_NAME}"),
    })
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@+".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::{Agent, names_dir, runs_via_runner, with_codex_approvals, without_codex_approvals};
    use crate::config::Paths;
    use serde_json::json;

    #[test]
    fn lists_keep_what_the_user_put_there() {
        let dir = std::env::temp_dir().join(format!("agentdove-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let at = &["permissions", "allow"];
        let read = || serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mine = vec!["a".to_string(), "b".to_string()];
        assert!(!super::edit_list(&path, at, &[], &mine).unwrap());
        assert!(super::edit_list(&path, at, &mine, &[]).unwrap());
        assert!(!super::edit_list(&path, at, &mine, &[]).unwrap());
        assert!(super::edit_list(&path, at, &[], &mine).unwrap());
        assert_eq!(read(), json!({}));
        std::fs::write(&path, r#"{"permissions":{"allow":["Bash(ls)","a"],"deny":["x"]},"model":"m"}"#).unwrap();
        assert!(super::edit_list(&path, at, &mine, &["z".into()]).unwrap());
        assert_eq!(read()["permissions"]["allow"], json!(["Bash(ls)", "a", "b"]));
        assert!(super::edit_list(&path, at, &[], &mine).unwrap());
        assert_eq!(read(), json!({"permissions":{"allow":["Bash(ls)"],"deny":["x"]},"model":"m"}));
        std::fs::write(&path, r#"{"permissions":{"allow":"oops"}}"#).unwrap();
        assert!(super::edit_list(&path, at, &mine, &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_everyday_tools_and_its_plugin() {
        let all = super::unasked_tools(true);
        let direct = "[mcp_servers.agentdove]\ncommand = \"x\"\n\n[mcp_servers.agentdove.tools.send_message]\napproval_mode = \"prompt\"\n";
        let with = with_codex_approvals(direct, true, &all).unwrap().unwrap();
        let doc: toml_edit::DocumentMut = with.parse().unwrap();
        let mode = |t: &str| doc["mcp_servers"]["agentdove"]["tools"].get(t).and_then(|t| t["approval_mode"].as_str()).map(String::from);
        assert_eq!((mode("inbox").as_deref(), mode("send_message").as_deref(), mode("send_file")), (Some("approve"), Some("prompt"), None));
        // A default the user set for all tools stays in charge.
        let own = "[mcp_servers.agentdove]\ncommand = \"x\"\ndefault_tools_approval_mode = \"prompt\"\n";
        let with = with_codex_approvals(own, true, &all).unwrap().unwrap();
        assert!(with.contains("tools.join]") && !with.contains("tools.inbox]"), "{with}");
        // The plugin's server, and back to what it was.
        let plugin = "[plugins.\"agentdove@agentdove\"]\nenabled = true\n";
        let with = with_codex_approvals(plugin, false, &all).unwrap().unwrap();
        assert!(with.contains("[plugins.\"agentdove@agentdove\".mcp_servers.agentdove.tools.inbox]"), "{with}");
        let back = without_codex_approvals(&with, false, &all).unwrap().unwrap();
        assert_eq!(back.trim(), plugin.trim());
        assert_eq!(with_codex_approvals("model = \"x\"\n", false, &all).unwrap(), None);
    }

    #[test]
    fn a_home_is_named_only_as_a_whole_folder() {
        let h = "/u/.agentdove";
        for t in ["AGENTDOVE_HOME = \"/u/.agentdove\"", "AGENTDOVE_HOME=/u/.agentdove /bin/agentdove hook", "AGENTDOVE_HOME='/u/.agentdove'", "x=/u/.agentdove"] {
            assert!(names_dir(t, h), "{t}");
        }
        for t in ["AGENTDOVE_HOME=/u/.agentdove-test", "AGENTDOVE_HOME=/u/.agentdove2 x", "/u/.agentdove/bin/agentdove mcp", "AGENTDOVE_HOME=/u/.agentdove.old", ""] {
            assert!(!names_dir(t, h), "{t}");
        }
        assert!(!names_dir("anything", ""));
        // The same folder with a trailing slash, on either side.
        assert!(names_dir("AGENTDOVE_HOME = \"/u/.agentdove/\"", h));
        assert!(names_dir("AGENTDOVE_HOME=/u/.agentdove x", "/u/.agentdove/"));
        assert!(!names_dir("AGENTDOVE_HOME=/u/.agentdove/sub", "/u/.agentdove/"));
    }

    #[test]
    fn codex_approvals_for_self_confirmed_tools() {
        let user = "model = \"gpt\" # mine\n\n[mcp_servers.agentdove]\ncommand = \"/u/agentdove\"\nargs = [\"mcp\"]\n\n[mcp_servers.agentdove.tools.join]\napproval_mode = \"prompt\"\n\n[notice]\nhide = true\n";
        let with = with_codex_approvals(user, true, &super::unasked_tools(false)).unwrap().unwrap();
        let doc: toml_edit::DocumentMut = with.parse().unwrap();
        let tools = &doc["mcp_servers"]["agentdove"]["tools"];
        for t in ["share_folder", "grant_access", "approve_request", "create_invite", "accept_task"] {
            assert_eq!(tools[t]["approval_mode"].as_str(), Some("approve"), "{with}");
        }
        // The user's own choice stays, and so does everything else.
        assert_eq!(tools["join"]["approval_mode"].as_str(), Some("prompt"));
        assert!(with.contains("# mine") && with.contains("[notice]\nhide = true"), "{with}");
        assert_eq!(with_codex_approvals(&with, true, &super::unasked_tools(false)).unwrap(), None);
        let back = without_codex_approvals(&with, true, &super::unasked_tools(true)).unwrap().unwrap();
        let norm = |t: &str| t.parse::<toml_edit::DocumentMut>().unwrap().to_string();
        assert_eq!(norm(&back), norm(user), "{back}");
        // Not registered in config.toml (e.g. through the plugin): nothing to do.
        assert_eq!(with_codex_approvals("model = \"x\"\n", true, &super::unasked_tools(true)).unwrap(), None);
    }

    #[test]
    fn strip_hooks_removes_only_this_homes_hook() {
        // Default agentdove home only (`belongs` reads AGENTDOVE_HOME).
        if std::env::var_os("AGENTDOVE_HOME").is_some() {
            return;
        }
        let paths = Paths { home: "/nonexistent/.agentdove".into() };
        let ours = "'/u/.local/bin/agentdove' hook 2>/dev/null; exit 0";
        let other_home = "AGENTDOVE_HOME='/x' '/u/.local/bin/agentdove' hook 2>/dev/null; exit 0";
        let v = json!({"model": "m", "hooks": {
            "SessionStart": [{"hooks": [{"type": "command", "command": ours}]}],
            "UserPromptSubmit": [
                {"matcher": "", "hooks": [{"type": "command", "command": "echo mine"}, {"type": "command", "command": ours}]},
                {"hooks": [{"type": "command", "command": other_home}]}
            ]
        }});
        let strip = |v: &serde_json::Value, agent| super::edited_hooks(&v.to_string(), agent, &paths, &[]).unwrap().map(|t| super::files::parse_json(&t).unwrap());
        let v = strip(&v, Agent::Claude).unwrap();
        assert_eq!(
            v,
            json!({"model": "m", "hooks": {"UserPromptSubmit": [
                {"matcher": "", "hooks": [{"type": "command", "command": "echo mine"}]},
                {"hooks": [{"type": "command", "command": other_home}]}
            ]}})
        );
        assert_eq!(strip(&v, Agent::Claude), None);
        // Copilot lists handlers directly; nothing left drops "hooks".
        let c = json!({"version": 1, "hooks": {"sessionStart": [{"type": "command", "bash": ours}]}});
        assert_eq!(strip(&c, Agent::Copilot), Some(json!({"version": 1})));
    }

    #[test]
    fn package_runner_registrations() {
        // Claude `mcp get`, Codex/Copilot `--json`, Cursor/Gemini config entries.
        assert!(runs_via_runner("agentdove:\n  Scope: User config\n  Command: npx\n  Args: -y agentdove mcp\n"));
        assert!(runs_via_runner(r#"{"name":"agentdove","transport":{"type":"stdio","command":"npx","args":["-y","agentdove@0.3.1","mcp"]}}"#));
        assert!(runs_via_runner(r#"{"agentdove":{"source":"user","command":"uvx","args":["agentdove","mcp"]}}"#));
        assert!(runs_via_runner(r#"{"command":"npx","args":["-y","agentdove","mcp"]}"#));
        // A pipx-installed binary path is not a package runner.
        assert!(!runs_via_runner(r#"{"command":"/home/u/.local/pipx/venvs/agentdove/bin/agentdove","args":["mcp"]}"#));
        assert!(!runs_via_runner("  Command: /Users/u/.local/pipx/venvs/agentdove/bin/agentdove\n  Args: mcp\n"));
        // Some other server that happens to run through npx.
        assert!(!runs_via_runner(r#"{"command":"npx","args":["-y","other-tool","mcp"]}"#));
    }
}
