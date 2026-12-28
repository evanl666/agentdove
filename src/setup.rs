//! Connects the agentlink MCP server to the coding agents installed on this
//! machine (and disconnects it again). Every operation is idempotent.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::Paths;

pub const SERVER_NAME: &str = "agentlink";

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
    /// Configured, but pointing at a different agentlink binary or home.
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

/// The command agents should run: this binary, canonicalized.
pub fn exe() -> Result<PathBuf> {
    std::env::current_exe()?
        .canonicalize()
        .context("locating the agentlink executable")
}

fn custom_home(paths: &Paths) -> Option<String> {
    std::env::var_os("AGENTLINK_HOME").map(|_| paths.home.to_string_lossy().into_owned())
}

fn run_quiet(program: &str, args: &[String]) -> Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {program}"))
}

/// The CLI commands that register agentlink with `agent` (for display / dry run).
pub fn add_command(agent: Agent, paths: &Paths) -> Result<Option<(String, Vec<String>)>> {
    let exe = exe()?.to_string_lossy().into_owned();
    let home = custom_home(paths);
    let mut a: Vec<String> = vec!["mcp".into(), "add".into()];
    match agent {
        Agent::Claude => {
            a.extend(["--scope".into(), "user".into(), SERVER_NAME.into()]);
            if let Some(h) = &home {
                a.extend(["-e".into(), format!("AGENTLINK_HOME={h}")]);
            }
        }
        Agent::Codex | Agent::Copilot => {
            a.push(SERVER_NAME.into());
            if let Some(h) = &home {
                a.extend(["--env".into(), format!("AGENTLINK_HOME={h}")]);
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
        v["env"] = json!({"AGENTLINK_HOME": h});
    }
    Ok(v)
}

fn read_json(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s)
            .with_context(|| format!("{} is not valid JSON; fix it or add agentlink manually", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}

fn write_json(path: &Path, v: &Value) -> Result<()> {
    if path.exists() {
        let bak = path.with_extension("json.agentlink-backup");
        if !bak.exists() {
            std::fs::copy(path, &bak)?;
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.agentlink-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)? + "\n")?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn state(agent: Agent, paths: &Paths) -> State {
    if !agent.installed() {
        return State::NotInstalled;
    }
    let exe = match exe() {
        Ok(e) => e.to_string_lossy().into_owned(),
        Err(_) => return State::NotConfigured,
    };
    let home = custom_home(paths);
    let matches = |text: &str| text.contains(&exe) && home.as_ref().is_none_or(|h| text.contains(h.as_str()));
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

/// Registers agentlink with an agent, replacing any previous registration.
pub fn register(agent: Agent, paths: &Paths) -> Result<()> {
    if !agent.installed() {
        bail!("{} is not installed", agent.display());
    }
    match add_command(agent, paths)? {
        Some((bin, args)) => {
            if agent == Agent::Codex {
                // `codex mcp add` refuses to run when CODEX_HOME does not exist yet.
                if let Some(home) = std::env::var_os("CODEX_HOME") {
                    std::fs::create_dir_all(home)?;
                }
            }
            let _ = unregister(agent);
            let out = run_quiet(&bin, &args)?;
            if !out.status.success() {
                bail!(
                    "`{bin} mcp add` failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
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
            if !v.get("mcpServers").is_some_and(|m| m.is_object()) {
                v["mcpServers"] = json!({});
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
            let mut args: Vec<String> = vec!["mcp".into(), "remove".into()];
            if agent == Agent::Claude {
                args.extend(["--scope".into(), "user".into()]);
            }
            args.push(SERVER_NAME.into());
            Ok(run_quiet(bin, &args)?.status.success())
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

pub fn json_snippet(paths: &Paths) -> Result<String> {
    Ok(serde_json::to_string_pretty(&json!({"mcpServers": {SERVER_NAME: server_json(paths)?}}))?)
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@+".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}
