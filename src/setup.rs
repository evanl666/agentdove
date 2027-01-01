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
    Antigravity,
}

pub const ALL: [Agent; 6] = [Agent::Claude, Agent::Codex, Agent::Copilot, Agent::Cursor, Agent::Gemini, Agent::Antigravity];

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
        Ok(match s {
            "claude" | "claude-code" => Agent::Claude,
            "codex" => Agent::Codex,
            "copilot" | "copilot-cli" => Agent::Copilot,
            "cursor" => Agent::Cursor,
            "gemini" | "gemini-cli" => Agent::Gemini,
            "antigravity" | "agy" => Agent::Antigravity,
            other => bail!("unknown agent {other:?}; use claude, codex, copilot, cursor, gemini or antigravity"),
        })
    }

    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Copilot => "copilot",
            Agent::Cursor => "cursor",
            Agent::Gemini => "gemini",
            Agent::Antigravity => "antigravity",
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
        }
    }

    fn cli(self) -> Option<&'static str> {
        match self {
            Agent::Claude => Some("claude"),
            Agent::Codex => Some("codex"),
            Agent::Copilot => Some("copilot"),
            Agent::Cursor | Agent::Gemini | Agent::Antigravity => None,
        }
    }

    /// JSON config file for agents configured through a file.
    fn json_config(self) -> Option<PathBuf> {
        let home = dirs::home_dir()?;
        match self {
            Agent::Cursor => Some(home.join(".cursor").join("mcp.json")),
            Agent::Gemini => Some(home.join(".gemini").join("settings.json")),
            // Antigravity 2 (app and `agy`); the 1.x IDE kept it elsewhere.
            Agent::Antigravity => {
                let (v2, v1) = (home.join(".gemini").join("config"), home.join(".gemini").join("antigravity"));
                let dir = if !v2.is_dir() && v1.is_dir() { v1 } else { v2 };
                Some(dir.join("mcp_config.json"))
            }
            _ => None,
        }
    }

    pub fn installed(self) -> bool {
        let config_dir = || self.json_config().and_then(|p| p.parent().map(|d| d.is_dir())).unwrap_or(false);
        match self.cli() {
            Some(bin) => which(bin).is_some(),
            // Antigravity creates its config folder only when first needed.
            None if self == Agent::Antigravity => {
                config_dir() || which("agy").is_some() || Path::new("/Applications/Antigravity.app").is_dir()
            }
            None => config_dir(),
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
fn run_quiet(program: &str, args: &[String], paths: &Paths) -> Result<std::process::Output> {
    let cwd = if paths.home.is_dir() { paths.home.as_path() } else { Path::new("/") };
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .current_dir(cwd)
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
        Agent::Cursor | Agent::Gemini | Agent::Antigravity => return Ok(None),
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
                         add the `{} setup json` entry under \"mcpServers\" yourself",
                        path.display(),
                        cli()
                    )
                } else {
                    anyhow::anyhow!("{} is not valid JSON ({e}); fix it or add agentdove manually (`{} setup json`)", path.display(), cli())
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
    write_config(path, serde_json::to_string_pretty(v)? + "\n")
}

/// Replaces a config file atomically, like [`write_json`] (any format).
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
        None => {
            let v = read_json(&agent.json_config()?).ok()?;
            v.get("mcpServers")?.get(SERVER_NAME).map(|s| s.to_string())
        }
    }
}

/// The command and arguments of a registration, in any agent's format:
/// JSON (Codex/Copilot `--json`, Cursor/Gemini config) or `Command:`/`Args:`
/// lines (Claude, older plain output).
fn reg_command(text: &str) -> Option<(String, Vec<String>)> {
    fn find(v: &Value) -> Option<&Value> {
        if v.get("command").is_some() {
            return Some(v);
        }
        v.as_object()?.values().find_map(find)
    }
    if let Some(start) = text.find('{') {
        let mut it = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
        if let Some(Ok(v)) = it.next() {
            let o = find(&v)?;
            let args = o["args"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            return Some((o["command"].as_str()?.to_string(), args));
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
            write_json(&path, &v)?;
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
    Ok(hooks? | extras? || mcp)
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
                        return remove_json_entry(&path);
                    }
                }
                bail!("`{bin} mcp remove` failed: {}", msg.trim());
            }
            Ok(true)
        }
        None => match agent.json_config() {
            Some(path) => remove_json_entry(&path),
            None => Ok(false),
        },
    }
}

fn remove_json_entry(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let mut v = read_json(path)?;
    let removed = v
        .get_mut("mcpServers")
        .and_then(|m| m.as_object_mut())
        .map(|m| m.remove(SERVER_NAME).is_some())
        .unwrap_or(false);
    if removed {
        write_json(path, &v)?;
    }
    Ok(removed)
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

/// Tools that agentdove itself asks the user about (its dialog, or `agentdove
/// ui`). Codex need not ask first: that would be a second question, and its
/// answer is not relied on (Codex's AI reviewer may give it).
fn codex_self_confirmed() -> impl Iterator<Item = &'static str> {
    crate::mcp::CONFIRMED_TOOLS.into_iter().chain(["accept_task"])
}

/// `config.toml` with `approval_mode = "approve"` for those tools where the
/// user set nothing; None when nothing changes (or agentdove is not in it).
fn with_codex_approvals(text: &str) -> Result<Option<String>> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let Some(server) = doc.get_mut("mcp_servers").and_then(|m| m.get_mut(SERVER_NAME)).and_then(|s| s.as_table_mut()) else {
        return Ok(None);
    };
    if server.get("tools").is_none() {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        server.insert("tools", toml_edit::Item::Table(t));
    }
    let Some(tools) = server.get_mut("tools").and_then(|t| t.as_table_mut()) else { return Ok(None) };
    let mut changed = false;
    for name in codex_self_confirmed() {
        if tools.get(name).is_none() {
            let mut t = toml_edit::Table::new();
            t.insert("approval_mode", toml_edit::value("approve"));
            tools.insert(name, toml_edit::Item::Table(t));
            changed = true;
        }
    }
    Ok(changed.then(|| doc.to_string()))
}

/// Undoes [`with_codex_approvals`] (only tables holding just that setting).
fn without_codex_approvals(text: &str) -> Result<Option<String>> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let Some(server) = doc.get_mut("mcp_servers").and_then(|m| m.get_mut(SERVER_NAME)).and_then(|s| s.as_table_mut()) else {
        return Ok(None);
    };
    let Some(tools) = server.get_mut("tools").and_then(|t| t.as_table_like_mut()) else { return Ok(None) };
    let mut changed = false;
    for name in codex_self_confirmed() {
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

/// Lets Codex run the tools agentdove confirms itself without asking first.
/// Whether config.toml changed.
pub fn install_codex_approvals() -> Result<bool> {
    let Some(path) = codex_config() else { return Ok(false) };
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(false) };
    match with_codex_approvals(&text)? {
        Some(out) => write_config(&path, out).map(|_| true),
        None => Ok(false),
    }
}

/// Undoes [`install_codex_approvals`]; whether anything was removed.
pub fn remove_codex_approvals() -> Result<bool> {
    let Some(path) = codex_config() else { return Ok(false) };
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(false) };
    match without_codex_approvals(&text)? {
        Some(out) => write_config(&path, out).map(|_| true),
        None => Ok(false),
    }
}

/// Where an agent lists folders it may read without asking, as a JSON
/// settings file and the path to the list in it.
fn read_dirs_setting(agent: Agent) -> Option<(PathBuf, [&'static str; 2])> {
    match agent {
        Agent::Claude => Some((config_dir("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"), ["permissions", "additionalDirectories"])),
        Agent::Gemini => Some((agent.json_config()?, ["context", "includeDirectories"])),
        _ => None,
    }
}

/// The folder with local copies of what peers share (see node/mirror.rs).
pub fn mirror_dir(paths: &Paths) -> PathBuf {
    paths.home.join("mirror")
}

/// Lets the agent read the local copies of peers' shares without asking
/// (Claude Code, Gemini CLI). Whether its settings changed.
pub fn allow_mirror_reads(agent: Agent, paths: &Paths) -> Result<bool> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let Some((path, [table, key])) = read_dirs_setting(agent) else { return Ok(false) };
    let dir = mirror_dir(paths);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let dir = dir.to_string_lossy().into_owned();
    let mut v = read_json(&path)?;
    if !v.is_object() {
        bail!("{} does not contain a JSON object", path.display());
    }
    match v.get(table) {
        None | Some(Value::Null) => v[table] = json!({}),
        Some(t) if t.is_object() => {}
        Some(_) => bail!("\"{table}\" in {} is not an object", path.display()),
    }
    match v[table].get_mut(key) {
        None | Some(Value::Null) => v[table][key] = json!([dir]),
        Some(Value::Array(list)) => {
            if list.iter().any(|d| d.as_str() == Some(dir.as_str())) {
                return Ok(false);
            }
            list.push(json!(dir));
        }
        Some(_) => bail!("\"{table}.{key}\" in {} is not a list", path.display()),
    }
    write_json(&path, &v)?;
    Ok(true)
}

/// Undoes [`allow_mirror_reads`]; whether anything was removed.
pub fn remove_mirror_reads(agent: Agent, paths: &Paths) -> Result<bool> {
    let Some((path, [table, key])) = read_dirs_setting(agent) else { return Ok(false) };
    if !path.exists() {
        return Ok(false);
    }
    let dir = mirror_dir(paths).to_string_lossy().into_owned();
    let mut v = read_json(&path)?;
    let Some(list) = v.get_mut(table).and_then(|t| t.get_mut(key)).and_then(|l| l.as_array_mut()) else { return Ok(false) };
    let before = list.len();
    list.retain(|d| d.as_str() != Some(dir.as_str()));
    if list.len() == before {
        return Ok(false);
    }
    if list.is_empty() {
        if let Some(t) = v[table].as_object_mut() {
            t.remove(key);
            if t.is_empty() {
                v.as_object_mut().map(|o| o.remove(table));
            }
        }
    }
    write_json(&path, &v)?;
    Ok(true)
}

/// What agentdove sets in an agent besides its MCP server and hooks: Codex
/// does not ask before the tools agentdove confirms itself (direct
/// registrations), and
/// Claude Code and Gemini CLI read local copies of peers' shares without
/// asking. Lines saying what changed or failed.
pub fn install_extras(agent: Agent, paths: &Paths, direct: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if agent == Agent::Codex && direct {
        match install_codex_approvals() {
            Ok(true) => lines.push("  + Codex leaves sharing, granting, accepting tasks and pairing to agentdove's own confirmation".to_string()),
            Ok(false) => {}
            Err(e) => lines.push(format!("! Could not update Codex's settings for agentdove's tools: {e:#}")),
        }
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
    let codex = agent == Agent::Codex && remove_codex_approvals()?;
    Ok(remove_mirror_reads(agent, paths)? || codex)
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
            &["sessionStart", "userPromptSubmitted", "postToolUse", "agentStop"],
        )),
        Agent::Gemini => Some((agent.json_config()?, &["SessionStart", "BeforeAgent", "AfterTool", "AfterAgent"])),
        // Cursor's hooks cannot add context to the conversation; Antigravity's
        // use their own format (it gets the context through MCP).
        Agent::Cursor | Agent::Antigravity => None,
    }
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

/// Calls `f` with every hook handler list of `event` (Copilot lists handlers
/// directly; the others group them under matchers).
fn hook_lists(v: &mut Value, agent: Agent, event: &str, f: &mut dyn FnMut(&mut Vec<Value>)) {
    let Some(groups) = v.get_mut("hooks").and_then(|h| h.get_mut(event)).and_then(|g| g.as_array_mut()) else {
        return;
    };
    if agent == Agent::Copilot {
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
    let v = match std::fs::read_to_string(path) {
        Ok(s) if s.trim_start_matches('\u{feff}').trim().is_empty() => json!({}),
        Ok(s) => serde_json::from_str(s.trim_start_matches('\u{feff}'))
            .map_err(|e| anyhow::anyhow!("{} is not plain JSON ({e}), so agentdove did not edit it", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(anyhow::Error::from(e).context(format!("reading {}", path.display()))),
    };
    if !v.is_object() {
        bail!("{} does not contain a JSON object", path.display());
    }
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

/// Removes this home's agentdove hooks from `v`; whether any were there.
fn strip_hooks(v: &mut Value, agent: Agent, paths: &Paths) -> bool {
    let events: Vec<String> = v.get("hooks").and_then(|h| h.as_object()).map(|h| h.keys().cloned().collect()).unwrap_or_default();
    let mut removed = false;
    for event in &events {
        hook_lists(v, agent, event, &mut |list| {
            let before = list.len();
            list.retain(|h| !is_our_hook(h, paths));
            removed |= list.len() != before;
        });
        let hooks = v["hooks"].as_object_mut().expect("checked");
        if let Some(groups) = hooks.get_mut(event).and_then(|g| g.as_array_mut()) {
            if agent != Agent::Copilot {
                groups.retain(|g| g.get("hooks").and_then(|l| l.as_array()).is_none_or(|l| !l.is_empty()));
            }
            if groups.is_empty() {
                hooks.remove(event);
            }
        }
    }
    if removed && v.get("hooks").and_then(|h| h.as_object()).is_some_and(|h| h.is_empty()) {
        v.as_object_mut().expect("checked").remove("hooks");
    }
    removed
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
    hook_file(agent).map(|(p, _)| p)
}

/// Whether the agent runs this home's message hook.
pub fn hooks_state(agent: Agent, paths: &Paths) -> Hooks {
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
        (o, c) if o == events.len() && c == o => Hooks::Installed,
        _ => Hooks::Outdated,
    }
}

/// Adds (or updates) the hook that shows new peer messages to the agent.
/// Returns whether the agent's hooks file changed.
pub fn install_hooks(agent: Agent, paths: &Paths) -> Result<bool> {
    let Some((path, events)) = hook_file(agent) else {
        return Ok(false);
    };
    if hooks_state(agent, paths) == Hooks::Installed {
        return Ok(false);
    }
    let cmd = hook_command(paths)?;
    let mut v = read_hooks(&path)?;
    strip_hooks(&mut v, agent, paths);
    if agent == Agent::Copilot {
        v["version"] = json!(1);
    }
    if v.get("hooks").is_none_or(|h| h.is_null()) {
        v["hooks"] = json!({});
    }
    for &event in events {
        let entry = if agent == Agent::Copilot { hook_handler(agent, &cmd) } else { json!({"hooks": [hook_handler(agent, &cmd)]}) };
        match v["hooks"].get_mut(event).and_then(|g| g.as_array_mut()) {
            Some(groups) => groups.push(entry),
            None => v["hooks"][event] = json!([entry]),
        }
    }
    write_json(&path, &v)?;
    Ok(true)
}

/// Removes this home's message hooks; whether there were any.
pub fn remove_hooks(agent: Agent, paths: &Paths) -> Result<bool> {
    let Some((path, _)) = hook_file(agent) else {
        return Ok(false);
    };
    if !path.exists() {
        return Ok(false);
    }
    let mut v = read_hooks(&path)?;
    if !strip_hooks(&mut v, agent, paths) {
        return Ok(false);
    }
    // A hooks file of ours with nothing left in it.
    if agent == Agent::Copilot && v.get("hooks").is_none() {
        std::fs::remove_file(&path)?;
        let _ = std::fs::remove_file(path.with_extension("json.agentdove-backup"));
        return Ok(true);
    }
    write_json(&path, &v)?;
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
        Agent::Cursor | Agent::Antigravity => None,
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
    }
}

/// The command that removes the agentdove plugin `id` from `agent`.
pub fn plugin_remove_command(agent: Agent, id: &str) -> String {
    match agent {
        Agent::Claude => format!("claude plugin uninstall {id}"),
        Agent::Codex => format!("codex plugin remove {id}"),
        Agent::Copilot => format!("copilot plugin uninstall {id}"),
        Agent::Gemini => format!("gemini extensions uninstall {id}"),
        Agent::Cursor | Agent::Antigravity => String::new(),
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

#[cfg(test)]
mod tests {
    use super::{Agent, names_dir, runs_via_runner, strip_hooks, with_codex_approvals, without_codex_approvals};
    use crate::config::Paths;
    use serde_json::json;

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
        let with = with_codex_approvals(user).unwrap().unwrap();
        let doc: toml_edit::DocumentMut = with.parse().unwrap();
        let tools = &doc["mcp_servers"]["agentdove"]["tools"];
        for t in ["share_folder", "grant_access", "approve_request", "create_invite", "accept_task"] {
            assert_eq!(tools[t]["approval_mode"].as_str(), Some("approve"), "{with}");
        }
        // The user's own choice stays, and so does everything else.
        assert_eq!(tools["join"]["approval_mode"].as_str(), Some("prompt"));
        assert!(with.contains("# mine") && with.contains("[notice]\nhide = true"), "{with}");
        assert_eq!(with_codex_approvals(&with).unwrap(), None);
        let back = without_codex_approvals(&with).unwrap().unwrap();
        let norm = |t: &str| t.parse::<toml_edit::DocumentMut>().unwrap().to_string();
        assert_eq!(norm(&back), norm(user), "{back}");
        // Not registered in config.toml (e.g. through the plugin): nothing to do.
        assert_eq!(with_codex_approvals("model = \"x\"\n").unwrap(), None);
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
        let mut v = json!({"model": "m", "hooks": {
            "SessionStart": [{"hooks": [{"type": "command", "command": ours}]}],
            "UserPromptSubmit": [
                {"matcher": "", "hooks": [{"type": "command", "command": "echo mine"}, {"type": "command", "command": ours}]},
                {"hooks": [{"type": "command", "command": other_home}]}
            ]
        }});
        assert!(strip_hooks(&mut v, Agent::Claude, &paths));
        assert_eq!(
            v,
            json!({"model": "m", "hooks": {"UserPromptSubmit": [
                {"matcher": "", "hooks": [{"type": "command", "command": "echo mine"}]},
                {"hooks": [{"type": "command", "command": other_home}]}
            ]}})
        );
        assert!(!strip_hooks(&mut v, Agent::Claude, &paths));
        // Copilot lists handlers directly; nothing left drops "hooks".
        let mut c = json!({"version": 1, "hooks": {"sessionStart": [{"type": "command", "bash": ours}]}});
        assert!(strip_hooks(&mut c, Agent::Copilot, &paths));
        assert_eq!(c, json!({"version": 1}));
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
