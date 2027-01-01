//! Local user notifications and the native approval dialog.
//!
//! The approval dialog is the primary way an owner approves access requests:
//! it is shown by the OS, so an AI agent running in a terminal cannot click it.

use std::time::Duration;

pub fn notifications_enabled() -> bool {
    !crate::config::env_flag("AGENTDOVE_NO_NOTIFY")
}

pub fn dialogs_enabled() -> bool {
    cfg!(target_os = "macos") && !crate::config::env_flag("AGENTDOVE_NO_DIALOG")
}

/// Best-effort desktop notification. Text is passed as argv, never interpolated
/// into a script.
pub fn notify(title: &str, body: &str) {
    if !notifications_enabled() {
        return;
    }
    let title = title.to_string();
    let body = body.to_string();
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
                &title,
                &body,
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        #[cfg(not(target_os = "macos"))]
        let _ = std::process::Command::new("notify-send")
            .args([&title, &body])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

/// Shows a modal dialog and returns the label of the clicked button, or None
/// on timeout / error. `title` and `buttons` must be fixed strings chosen by us.
pub async fn dialog(title: &str, text: String, buttons: &'static [&'static str], timeout: Duration) -> Option<String> {
    if !dialogs_enabled() {
        return None;
    }
    let list = buttons
        .iter()
        .map(|b| format!("\"{b}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let script = format!(
        "set r to display dialog (item 1 of argv) with title \"{title}\" \
         buttons {{{list}}} default button 1 with icon caution giving up after {}",
        timeout.as_secs()
    );
    let fut = tokio::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            &script,
            "-e",
            "if gave up of r then return \"\"",
            "-e",
            "return button returned of r",
            "-e",
            "end run",
            &text,
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // The dialog closes when its request is cancelled.
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(timeout + Duration::from_secs(30), fut)
        .await
        .ok()?
        .ok()?;
    let choice = String::from_utf8_lossy(&out.stdout).trim().to_string();
    buttons.iter().find(|b| **b == choice).map(|b| b.to_string())
}
