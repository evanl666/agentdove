//! Starts the agentdove daemon at login so peers can reach this machine and
//! messages arrive even when no agent is running.
//! macOS: a launchd LaunchAgent. Linux: a systemd user service.

use std::{path::PathBuf, process::Command};

use anyhow::{Context, Result, bail};

use crate::config::Paths;

/// Distinct per agentdove home so test/secondary identities do not collide.
pub fn label(paths: &Paths) -> String {
    let default = dirs::home_dir().map(|h| h.join(".agentdove"));
    if std::env::var_os("AGENTDOVE_HOME").is_none() || default.as_deref() == Some(paths.home.as_path()) {
        "dev.agentdove.daemon".to_string()
    } else {
        let h = blake3::hash(paths.home.to_string_lossy().as_bytes()).to_hex();
        format!("dev.agentdove.daemon.{}", &h[..10])
    }
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(target_os = "macos")]
fn plist_path(paths: &Paths) -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home directory")?
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", label(paths))))
}

#[cfg(target_os = "macos")]
fn uid() -> u32 {
    // SAFETY: getuid has no failure modes.
    unsafe { libc::getuid() }
}

#[cfg(target_os = "macos")]
pub fn is_enabled(paths: &Paths) -> bool {
    plist_path(paths).map(|p| p.exists()).unwrap_or(false)
}

#[cfg(target_os = "macos")]
pub fn enable(paths: &Paths, exe: &std::path::Path) -> Result<()> {
    let plist = plist_path(paths)?;
    let label = label(paths);
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array><string>{exe}</string><string>up</string></array>
  <key>EnvironmentVariables</key>
  <dict><key>AGENTDOVE_HOME</key><string>{home}</string></dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        label = xml_escape(&label),
        exe = xml_escape(&exe.to_string_lossy()),
        home = xml_escape(&paths.home.to_string_lossy()),
        log = xml_escape(&paths.log().to_string_lossy()),
    );
    std::fs::create_dir_all(plist.parent().expect("has parent"))?;
    std::fs::write(&plist, content)?;
    let domain = format!("gui/{}", uid());
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{label}")])
        .output();
    let out = Command::new("launchctl")
        .args(["bootstrap", &domain, &plist.to_string_lossy()])
        .output()
        .context("running launchctl")?;
    if !out.status.success() {
        bail!(
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn disable(paths: &Paths) -> Result<bool> {
    let plist = plist_path(paths)?;
    let existed = plist.exists();
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("gui/{}/{}", uid(), label(paths))])
        .output();
    if existed {
        std::fs::remove_file(&plist)?;
    }
    Ok(existed)
}

#[cfg(not(target_os = "macos"))]
fn unit_name(paths: &Paths) -> String {
    format!("{}.service", label(paths).replace("dev.agentdove.daemon", "agentdove"))
}

#[cfg(not(target_os = "macos"))]
fn unit_path(paths: &Paths) -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("no config directory")?
        .join("systemd/user")
        .join(unit_name(paths)))
}

#[cfg(not(target_os = "macos"))]
pub fn is_enabled(paths: &Paths) -> bool {
    unit_path(paths).map(|p| p.exists()).unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn systemctl(args: &[&str]) -> Result<std::process::Output> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .context("systemctl is not available")
}

/// On Linux a user service starts when the user logs in. A server nobody
/// logs into needs "linger" to start it at boot: say how, if it is off.
pub fn boot_hint() -> Option<String> {
    if cfg!(target_os = "macos") {
        return None;
    }
    // SAFETY: getuid never fails.
    let uid = unsafe { libc::getuid() };
    let out = Command::new("loginctl")
        .args(["show-user", &uid.to_string(), "--property=Linger", "--value"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if String::from_utf8_lossy(&out.stdout).trim() == "yes" {
        return None;
    }
    let user = std::env::var("USER").unwrap_or_else(|_| uid.to_string());
    Some(format!(
        "it starts when you log in; on a server nobody logs into, also run `sudo loginctl enable-linger {user}` so it starts at boot"
    ))
}

#[cfg(not(target_os = "macos"))]
pub fn enable(paths: &Paths, exe: &std::path::Path) -> Result<()> {
    let probe = systemctl(&["show-environment"]);
    if !matches!(&probe, Ok(o) if o.status.success()) {
        bail!("no systemd user session here; run `{} start` from your shell profile instead", crate::setup::cli());
    }
    let path = unit_path(paths)?;
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let content = format!(
        "[Unit]\nDescription=agentdove daemon\nAfter=network-online.target\n\n\
         [Service]\nExecStart={} up\nEnvironment={}\nRestart=on-failure\nRestartSec=10\n\n\
         [Install]\nWantedBy=default.target\n",
        quote(&exe.to_string_lossy()),
        quote(&format!("AGENTDOVE_HOME={}", paths.home.display())),
    );
    std::fs::create_dir_all(path.parent().expect("has parent"))?;
    std::fs::write(&path, content)?;
    systemctl(&["daemon-reload"])?;
    let out = systemctl(&["enable", "--now", &unit_name(paths)])?;
    if !out.status.success() {
        bail!(
            "systemctl enable failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn disable(paths: &Paths) -> Result<bool> {
    let path = unit_path(paths)?;
    let existed = path.exists();
    let _ = systemctl(&["disable", "--now", &unit_name(paths)]);
    if existed {
        std::fs::remove_file(&path)?;
        let _ = systemctl(&["daemon-reload"]);
    }
    Ok(existed)
}
