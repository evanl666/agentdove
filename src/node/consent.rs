//! Decisions an agent asks for on its user's behalf (0.9): sharing, granting,
//! approving access requests, accepting tasks, invites and joins.
//!
//! The user confirms each one. From an agent whose client showed the user an
//! approval prompt for this exact call (Claude Code: the tool requires user
//! interaction; Codex: the tool is set to prompt and the session is not in a
//! never-ask mode), `confirmed` is true and the decision goes ahead. Any
//! other agent (`confirmed: false`) gets agentdove's own confirmation: the
//! native dialog (macOS). Without one, the decision waits for the user
//! (`agentdove ui`, `agentdove approve <id>`). A user running the command
//! themselves (`confirmed` absent) has decided already.

use std::time::Duration;

use anyhow::{Result, bail};

use super::Node;
use crate::{notify, proto::clean_text};

/// How long the dialog waits for an answer: less than agents wait for a
/// tool call (Codex: 60 s). Then it waits for the user in `agentdove ui`.
const DIALOG_SECS: u64 = 50;
/// Text the dialog can show in full (see tasks.rs).
pub const DIALOG_BYTES: usize = 1500;

pub enum Consent {
    Yes,
    No,
    /// No dialog could be shown, or nobody answered in time.
    Unanswered,
    /// Another agentdove question is on the screen: this one was not asked.
    Busy,
}

/// What an agent is told when its question could not be shown.
const BUSY: &str = "agentdove is already showing your user another question, so it did not ask about this \
                    (nothing was decided); ask again once they have answered it";

impl Node {
    /// Asks the user with the native dialog; `buttons` = [no, yes].
    pub async fn ask_user(&self, text: String, buttons: &'static [&'static str; 2]) -> Consent {
        if !notify::dialogs_enabled() {
            return Consent::Unanswered;
        }
        // One question at a time; another one waits for the user instead.
        let Ok(_guard) = self.dialog_lock.try_lock() else {
            return Consent::Busy;
        };
        match notify::dialog("agentdove: your agent asks", text, &buttons[..], Duration::from_secs(DIALOG_SECS)).await {
            Some(b) if b == buttons[1] => Consent::Yes,
            Some(_) => Consent::No,
            None => Consent::Unanswered,
        }
    }

    /// Goes ahead only with the user's yes: given (`confirmed` true or
    /// absent), or from the dialog. Err tells the agent why not.
    pub async fn consent(
        &self,
        confirmed: Option<bool>,
        text: impl FnOnce() -> String,
        buttons: &'static [&'static str; 2],
        waiting: &str,
    ) -> Result<()> {
        if confirmed != Some(false) {
            return Ok(());
        }
        match self.ask_user(text(), buttons).await {
            Consent::Yes => Ok(()),
            Consent::No => bail!("your user said no"),
            Consent::Unanswered => bail!("{waiting}"),
            Consent::Busy => bail!("{BUSY}"),
        }
    }
}

impl Node {
    /// What the dialog says when an agent asks to approve an access request
    /// or a waiting share (`mode`: less than was asked for).
    pub fn decision_dialog_text(&self, id: &str, mode: Option<crate::proto::Mode>) -> Result<String> {
        // Bound first: the database lock must be released before the
        // helpers below take it again.
        let suggestion = self.db().suggestion(id)?;
        if let Some(s) = suggestion {
            let f = self.check_folder(&s.folder)?;
            let peer = (!s.peer.is_empty()).then(|| self.peer_label(&s.peer));
            let asked = crate::proto::Mode::parse(&s.mode).map_err(|e| anyhow::anyhow!("{e}"))?;
            return Ok(super::suggest::share_dialog(&f, peer.as_deref(), mode.map_or(asked, |m| m.min(asked)), &s.about, &s.reason));
        }
        let req = {
            let db = self.db();
            match db.request(id)?.filter(|r| r.direction == "in") {
                Some(r) => r,
                None => db.in_request_by_remote(id)?.ok_or_else(|| anyhow::anyhow!("no incoming access request with id {id}"))?,
            }
        };
        let path = self.db().share(&req.share)?.map(|s| s.path).unwrap_or_default();
        let given = mode.map_or(req.mode, |m| m.min(req.mode));
        let what = if given == crate::proto::Mode::Write {
            "They could read it, and add or change files in it (overwritten files are backed up)."
        } else {
            "They could read it: their machine keeps a read-only copy (secret files stay hidden)."
        };
        Ok(format!(
            "{} asks for {} access to your shared folder '{}':\n\n{path}\n\n{what} You can revoke it at any time.\n\nTheir reason (written by them): {}\n\nYour AI agent asks you to approve {}.",
            self.peer_label(&req.peer),
            req.mode.as_str().to_uppercase(),
            req.share,
            agent_text(&req.reason, 400),
            if given == req.mode { "it".to_string() } else { format!("{} access only", given.as_str().to_uppercase()) },
        ))
    }
}

/// Agent-written text for a dialog: shown as written (invisible characters
/// as [U+XXXX]), one paragraph, capped.
pub fn agent_text(s: &str, max: usize) -> String {
    let t = crate::proto::display_safe(s).replace('\n', " ");
    clean_text(t.trim(), max)
}
