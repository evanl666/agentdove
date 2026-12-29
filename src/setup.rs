//! Connects the agentdove MCP server to the coding agents installed on this
//! machine (and disconnects it again). Every operation is idempotent.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::Paths;

pub const SERVER_NAME: &str = "agentdove";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Copilot,
    Cursor,
    Gemini,
}

pub const ALL: [Agent; 5] = [Agent::Claude, Agent::Codex, Agent::Copilot, Agent::Cursor, Agent::Gemini];

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    NotConfigured,
    Configured,
    /// Configured, but pointing at a different agentdove binary or home.
    Outdated,
}

impl Agent {
    pub fn parse(s: &str) -> Result<Agent> {
        Ok(match s {
            "claude" | "claude-code" => Agent::Claude,
            "codex" => Agent::Codex,
            "copilot" | "copilot-cli" => Agent::Copilot,
            "cursor" => Agent::Cursor,
            "gemini" | "gemini-cli" => Agent::Gemini,
            other => bail!("unknown agent {other:?}; use claude, codex, copilot, cursor or gemini"),
        })
    }

    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Copilot => "copilot",
            Agent::Cursor => "cursor",
            Agent::Gemini => "gemini",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Copilot => "GitHub Copilot CLI",
            Agent::Cursor => "Cursor",
            Agent::Gemini => "Gemini CLI",
        }
    }

    fn cli(self) -> Option<&'static str> {
        match self {
            Agent::Claude => Some("claude"),
            Agent::Codex => Some("codex"),
            Agent::Copilot => Some("copilot"),
            Agent::Cursor | Agent::Gemini => None,
        }
    }

    /// JSON config file for agents configured through a file.
    fn json_config(self) -> Option<PathBuf> {
        let home = dirs::home_dir()?;
        match self {
            Agent::Cursor => Some(home.join(".cursor").join("mcp.json")),
            Agent::Gemini => Some(home.join(".gemini").join("settings.json")),
            _ => None,
        }
    }

    pub fn installed(self) -> bool {
        match self.cli() {
            Some(bin) => which(bin).is_some(),
            None => self
                .json_config()
                .and_then(|p| p.parent().map(|d| d.is_dir()))
                .unwrap_or(false),
        }
    }
}

pub fn which(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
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
        Ok(exe) => match channel(&exe) {
            Channel::Npm => "npx -y agentdove".into(),
            Channel::Pip => "uvx agentdove".into(),
            Channel::Standalone => shell_quote(&exe.to_string_lossy()),
        },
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

fn custom_home(paths: &Paths) -> Option<String> {
    std::env::var_os("AGENTDOVE_HOME").map(|_| paths.home.to_string_lossy().into_owned())
}

fn run_quiet(program: &str, args: &[String]) -> Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {program}"))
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
        Agent::Cursor | Agent::Gemini => return Ok(None),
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

fn read_json(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(s) => {
            let s = s.trim_start_matches('\u{feff}');
            if s.trim().is_empty() {
                return Ok(json!({}));
            }
            serde_json::from_str(s).map_err(|e| {
                if s.contains("//") || s.contains("/*") {
                    anyhow::anyhow!(
                        "{} contains comments, which agentdove cannot edit without losing them; \
                         add the `agentdove setup json` entry under \"mcpServers\" yourself",
                        path.display()
                    )
                } else {
                    anyhow::anyhow!("{} is not valid JSON ({e}); fix it or add agentdove manually (`agentdove setup json`)", path.display())
                }
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}

/// Replaces a JSON config file atomically. Writes through symlinks (dotfiles
/// setups) and keeps the file's permissions, since such files can hold tokens.
fn write_json(path: &Path, v: &Value) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let target = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)
            .with_context(|| format!("{} is a broken symlink", path.display()))?,
        _ => path.to_path_buf(),
    };
    let mode = std::fs::metadata(&target).ok().map(|m| m.permissions().mode() & 0o777);
    if target.exists() {
        let bak = target.with_extension("json.agentdove-backup");
        if !bak.exists() {
            std::fs::copy(&target, &bak)?;
        }
    }
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = target.with_extension("json.agentdove-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)? + "\n")?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode.unwrap_or(0o600)))?;
    std::fs::rename(&tmp, &target)?;
    Ok(())
}

/// Whether a registration (its text) belongs to this agentdove home.
fn belongs(text: &str, paths: &Paths) -> bool {
    match custom_home(paths) {
        Some(h) => text.contains(h.as_str()),
        None => !text.contains("AGENTDOVE_HOME"),
    }
}

/// The agent's current agentdove registration, as text (None if absent).
fn registration(agent: Agent) -> Option<String> {
    match agent.cli() {
        Some(bin) => {
            which(bin)?;
            let out = run_quiet(bin, &["mcp".into(), "get".into(), SERVER_NAME.into()]).ok()?;
            out.status.success().then(|| {
                String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr)
            })
        }
        None => {
            let v = read_json(&agent.json_config()?).ok()?;
            v.get("mcpServers")?.get(SERVER_NAME).map(|s| s.to_string())
        }
    }
}

/// Whether the agent is registered for this agentdove home (any binary).
pub fn registered_here(agent: Agent, paths: &Paths) -> bool {
    registration(agent).is_some_and(|t| belongs(&t, paths))
}

pub fn state(agent: Agent, paths: &Paths) -> State {
    if !agent.installed() {
        return State::NotInstalled;
    }
    let exe = match exe() {
        Ok(e) => e.to_string_lossy().into_owned(),
        Err(_) => return State::NotConfigured,
    };
    let matches = |text: &str| text.contains(&exe) && belongs(text, paths);
    match agent.cli() {
        Some(bin) => match run_quiet(bin, &["mcp".into(), "get".into(), SERVER_NAME.into()]) {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout).to_string()
                    + &String::from_utf8_lossy(&out.stderr);
                if matches(&text) { State::Configured } else { State::Outdated }
            }
            _ => State::NotConfigured,
        },
        None => {
            let Some(path) = agent.json_config() else { return State::NotConfigured };
            match read_json(&path) {
                Ok(v) => match v.get("mcpServers").and_then(|m| m.get(SERVER_NAME)) {
                    Some(s) => {
                        if matches(&s.to_string()) { State::Configured } else { State::Outdated }
                    }
                    None => State::NotConfigured,
                },
                Err(_) => State::NotConfigured,
            }
        }
    }
}

/// Registers agentdove with an agent, replacing any previous registration.
pub fn register(agent: Agent, paths: &Paths) -> Result<()> {
    if !agent.installed() {
        bail!("{} is not installed", agent.display());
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
            let had = registration(agent).is_some();
            unregister(agent)?;
            let out = run_quiet(&bin, &args)?;
            if !out.status.success() {
                let msg = format!(
                    "{} {}",
                    String::from_utf8_lossy(&out.stderr).trim(),
                    String::from_utf8_lossy(&out.stdout).trim()
                );
                bail!(
                    "`{bin} mcp add` failed: {}{}",
                    msg.trim(),
                    if had { " (the previous agentdove entry was removed; run `agentdove setup` again once this is fixed)" } else { "" }
                );
            }
            Ok(())
        }
        None => {
            let path = agent.json_config().expect("json agent");
            let mut v = read_json(&path)?;
            if !v.is_object() {
                bail!("{} does not contain a JSON object", path.display());
            }
            match v.get("mcpServers") {
                None | Some(Value::Null) => v["mcpServers"] = json!({}),
                Some(m) if m.is_object() => {}
                Some(_) => bail!("\"mcpServers\" in {} is not an object; fix it or add agentdove manually", path.display()),
            }
            v["mcpServers"][SERVER_NAME] = server_json(paths)?;
            write_json(&path, &v)
        }
    }
}

pub fn unregister(agent: Agent) -> Result<bool> {
    match agent.cli() {
        Some(bin) => {
            if which(bin).is_none() {
                return Ok(false);
            }
            if registration(agent).is_none() {
                return Ok(false);
            }
            let mut args: Vec<String> = vec!["mcp".into(), "remove".into()];
            if agent == Agent::Claude {
                args.extend(["--scope".into(), "user".into()]);
            }
            args.push(SERVER_NAME.into());
            let out = run_quiet(bin, &args)?;
            if !out.status.success() {
                let msg = format!(
                    "{} {}",
                    String::from_utf8_lossy(&out.stderr).trim(),
                    String::from_utf8_lossy(&out.stdout).trim()
                );
                bail!("`{bin} mcp remove` failed: {}", msg.trim());
            }
            Ok(true)
        }
        None => {
            let Some(path) = agent.json_config() else { return Ok(false) };
            if !path.exists() {
                return Ok(false);
            }
            let mut v = read_json(&path)?;
            let removed = v
                .get_mut("mcpServers")
                .and_then(|m| m.as_object_mut())
                .map(|m| m.remove(SERVER_NAME).is_some())
                .unwrap_or(false);
            if removed {
                write_json(&path, &v)?;
            }
            Ok(removed)
        }
    }
}

/// The `mcpServers` entry for other MCP clients. Installs the stable copy
/// first when running from npx/uvx, so the printed path exists.
pub fn json_snippet(paths: &Paths) -> Result<String> {
    ensure_exe()?;
    json_preview(paths)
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
