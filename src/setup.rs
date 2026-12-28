//! Registers the agentlink MCP server with popular agent CLIs.

use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::config::Paths;

pub fn run(paths: &Paths, agent: &str, dry_run: bool) -> Result<()> {
    let exe = std::env::current_exe()?
        .canonicalize()
        .context("locating agentlink executable")?;
    let exe = exe.to_string_lossy().into_owned();
    let env = std::env::var_os("AGENTLINK_HOME")
        .map(|_| format!("AGENTLINK_HOME={}", paths.home.display()));

    let (program, args): (&str, Vec<String>) = match agent {
        "claude" | "claude-code" => {
            let mut a = vec!["mcp".into(), "add".into(), "--scope".into(), "user".into(), "agentlink".into()];
            if let Some(e) = &env {
                a.extend(["-e".into(), e.clone()]);
            }
            a.extend(["--".into(), exe.clone(), "mcp".into()]);
            ("claude", a)
        }
        "codex" | "copilot" => {
            let mut a = vec!["mcp".into(), "add".into(), "agentlink".into()];
            if let Some(e) = &env {
                a.extend(["--env".into(), e.clone()]);
            }
            a.extend(["--".into(), exe.clone(), "mcp".into()]);
            (if agent == "codex" { "codex" } else { "copilot" }, a)
        }
        "json" | "cursor" | "other" => {
            let mut server = json!({"command": exe, "args": ["mcp"]});
            if let Some(e) = &env {
                let (k, v) = e.split_once('=').expect("formatted above");
                server["env"] = json!({k: v});
            }
            println!(
                "Add this to your agent's MCP configuration:\n{}",
                serde_json::to_string_pretty(&json!({"mcpServers": {"agentlink": server}}))?
            );
            return Ok(());
        }
        other => bail!("unknown agent {other:?}; use claude, codex, copilot or json"),
    };

    let shown = format!("{program} {}", args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" "));
    if dry_run {
        println!("{shown}");
        return Ok(());
    }
    println!("Running: {shown}");
    let status = Command::new(program).args(&args).status();
    match status {
        Ok(s) if s.success() => {
            println!("agentlink is now available to {program}. Restart any running {program} session to pick it up.");
            Ok(())
        }
        Ok(s) => bail!("{program} exited with {s}; you can run the command above manually"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("`{program}` is not installed or not on PATH; run the command above once it is")
        }
        Err(e) => Err(e.into()),
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}
