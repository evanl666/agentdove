//! Sharing a folder at an agent's request (0.9). The user tells their agent
//! "share my notes with bob", or the agent proposes it (a peer's agent asked
//! for something it knows where to find). The user confirms (see consent.rs):
//! in the agent's own approval prompt, or agentdove's dialog. When neither
//! can be had, the request waits as a suggestion the user decides on later
//! (`agentdove ui`, `agentdove approve <id>`). Then the share exists, the peer
//! has access (and gets a copy), and the agent is told.
//!
//! Locking: `self.db()` is a non-reentrant mutex; see rooms.rs.

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use super::{
    Node, about_text,
    consent::{Consent, agent_text},
};
use crate::{
    notify,
    proto::{MAX_LIST_ENTRIES, Mode, display_safe},
    sandbox::Share,
    store::{SuggestionRow, new_id, now},
};

/// Suggestions that may wait for the user at once.
const MAX_PENDING: usize = 10;
const MAX_REASON_CHARS: usize = 500;

/// A folder checked for sharing, and what a peer would see of it.
pub struct Folder {
    pub path: String,
    pub files: i64,
    pub bytes: i64,
    pub more: bool,
}

impl Node {
    pub fn check_folder(&self, folder: &str) -> Result<Folder> {
        let root = std::fs::canonicalize(folder).map_err(|e| anyhow!("cannot use {folder}: {e}"))?;
        if !root.is_dir() {
            bail!("{} is not a folder", root.display());
        }
        let home = dirs::home_dir().and_then(|h| std::fs::canonicalize(h).ok());
        if root.parent().is_none() || home.as_ref().is_some_and(|h| h.starts_with(&root)) {
            bail!("{} contains your user's whole home folder; share the specific folder needed", root.display());
        }
        if root.starts_with(std::fs::canonicalize(&self.paths.home)?) {
            bail!("agentdove's own folder (including copies of peers' shares) cannot be shared");
        }
        let l = Share::open("check", &root, &[])
            .and_then(|sh| sh.list("", true, MAX_LIST_ENTRIES))
            .map_err(|e| anyhow!("cannot share {}: {e}", root.display()))?;
        let files: Vec<_> = l.entries.iter().filter(|e| e.kind == "file").collect();
        Ok(Folder {
            path: root.to_string_lossy().into_owned(),
            files: files.len() as i64,
            bytes: files.iter().map(|e| e.size as i64).sum(),
            more: l.truncated,
        })
    }

    /// Shares `folder` (with `peer`, if given) once the user confirms.
    #[allow(clippy::too_many_arguments)]
    pub async fn share_folder(
        self: &Arc<Self>,
        folder: &str,
        peer: Option<&str>,
        mode: Mode,
        about: &str,
        reason: &str,
        confirmed: Option<bool>,
    ) -> Result<Value> {
        let peer = match peer.filter(|p| !p.trim().is_empty()) {
            Some(p) => Some(self.resolve_peer(p)?),
            None => None,
        };
        let f = self.check_folder(folder)?;
        let about = about_text(about);
        if about.is_empty() {
            bail!("say in a few words what is in the folder (about), so your user and the peer know");
        }
        let reason: String = display_safe(reason).chars().take(MAX_REASON_CHARS).collect();
        if let Some((id, name)) = &peer {
            let db = self.db();
            if let Some(sh) = db.shares()?.into_iter().find(|s| s.path == f.path) {
                if db.effective_grant(&id.to_string(), &sh.name)?.is_some_and(|g| g.mode >= mode) {
                    return Ok(json!({"status": "already_shared", "share": sh.name, "peer": name,
                        "note": format!("{name} already has {} access to it as '{}'", mode.as_str(), sh.name)}));
                }
            }
        }
        let who = peer.as_ref().map(|(_, n)| n.clone());
        let peer_id = peer.as_ref().map(|(id, _)| id.to_string());
        if confirmed == Some(false) {
            let text = share_dialog(&f, who.as_deref(), mode, &about, &reason);
            match self.ask_user(text, &["Don't share", "Share"]).await {
                Consent::Yes => {}
                Consent::No => return Ok(json!({"status": "declined", "note": "your user chose not to share it"})),
                Consent::Unanswered | Consent::Busy => {
                    return self.suggest(&f, peer_id.as_deref().unwrap_or(""), who.as_deref().unwrap_or(""), mode, &about, &reason);
                }
            }
        }
        let share = self.do_share(&f.path, peer_id.as_deref(), mode, &about, None)?;
        Ok(json!({
            "status": "shared",
            "share": share,
            "folder": f.path,
            "peer": who,
            "mode": mode.as_str(),
            "files": f.files,
            "note": match &who {
                Some(n) => format!("{n} can {} it now; their machine keeps a read-only copy (secret files stay hidden)", mode.as_str()),
                None => "shared; nobody has access yet (create_invite, or share it with a peer)".into(),
            },
        }))
    }

    /// Records a share waiting for the user's decision.
    fn suggest(&self, f: &Folder, peer_id: &str, name: &str, mode: Mode, about: &str, reason: &str) -> Result<Value> {
        {
            let db = self.db();
            let pending = db.suggestions(true)?;
            if let Some(same) = pending.iter().find(|s| s.folder == f.path && s.peer == peer_id && s.mode == mode.as_str()) {
                return Ok(json!({"status": "pending", "id": same.id, "folder": f.path,
                    "note": "already waiting for your user's decision"}));
            }
            if pending.len() >= MAX_PENDING {
                bail!("{MAX_PENDING} shares already wait for your user's decision; ask them to decide on those first (agentdove ui)");
            }
        }
        let row = SuggestionRow {
            id: new_id(),
            folder: f.path.clone(),
            peer: peer_id.into(),
            mode: mode.as_str().into(),
            about: about.into(),
            reason: reason.into(),
            files: f.files,
            bytes: f.bytes,
            status: "pending".into(),
            share: None,
            created_at: now(),
            decided_at: None,
        };
        self.db().add_suggestion(&row)?;
        let cli = crate::setup::cli();
        if notify::notifications_enabled() {
            let to = if name.is_empty() { String::new() } else { format!(" with {name}") };
            notify::notify("agentdove: your agent asks to share a folder", &format!("{}{to}. Decide in: {cli} ui", f.path));
        }
        Ok(json!({
            "status": "pending",
            "id": row.id,
            "folder": f.path,
            "files": f.files,
            "bytes": f.bytes,
            "more_files": f.more,
            "note": format!(
                "Waiting for your user's confirmation: tell them what you asked for and why. They decide in `{cli} ui` or with `{cli} approve {}`; you get a notice when they do (wait_for_message).",
                row.id
            ),
        }))
    }

    /// Shares `path` (or reuses its share) and gives `peer` access.
    pub fn do_share(self: &Arc<Self>, path: &str, peer: Option<&str>, mode: Mode, about: &str, expires_at: Option<i64>) -> Result<String> {
        let existing = self.db().shares()?.into_iter().find(|sh| sh.path == path);
        let share = match existing {
            Some(sh) => {
                if sh.about.is_none() && !about.is_empty() {
                    self.db().set_share_about(&sh.name, Some(about))?;
                }
                sh.name
            }
            None => {
                let base = crate::config::sanitize_name(
                    std::path::Path::new(path).file_name().map(|f| f.to_string_lossy().into_owned()).as_deref().unwrap_or("share"),
                );
                let taken: Vec<String> = self.db().shares()?.into_iter().map(|sh| sh.name).collect();
                let mut share = base.clone();
                let mut i = 2;
                while taken.contains(&share) {
                    share = format!("{base}-{i}");
                    i += 1;
                }
                crate::api::create_share(self, &share, path, false, Vec::new(), false, Some(about))?.name
            }
        };
        if let Some(peer) = peer {
            if expires_at.is_some() || self.db().effective_grant(peer, &share)?.is_none_or(|g| g.mode < mode) {
                self.grant_direct(peer, &share, mode, expires_at)?;
            }
        }
        Ok(share)
    }

    /// The user's decision on a waiting share.
    pub fn decide_suggestion(self: &Arc<Self>, id: &str, approve: bool, mode: Option<Mode>, expires_at: Option<i64>) -> Result<Value> {
        let s = self.db().suggestion(id)?.ok_or_else(|| anyhow!("no suggestion {id}"))?;
        if s.status != "pending" {
            bail!("suggestion {id} is already {}", s.status);
        }
        let has_peer = !s.peer.is_empty();
        let name = if has_peer { self.peer_label(&s.peer) } else { String::new() };
        if has_peer && self.db().contact_by_id(&s.peer)?.is_none() {
            self.db().decide_suggestion(id, "cancelled", None)?;
            bail!("{name} is no longer a peer");
        }
        let to = if has_peer { format!(" with {name}") } else { String::new() };
        let about_peer = if has_peer { s.peer.as_str() } else { "local" };
        if !approve {
            if !self.db().decide_suggestion(id, "declined", None)? {
                bail!("suggestion {id} changed meanwhile");
            }
            self.local_notice(
                about_peer,
                format!("Your user decided not to share {}{to}.", s.folder),
                Some(json!({"type": "share_suggestion", "id": id, "decision": "declined"})),
            );
            return Ok(json!({"id": id, "status": "declined", "folder": s.folder, "peer": name}));
        }
        let asked = Mode::parse(&s.mode).map_err(|e| anyhow!("{e}"))?;
        // The user may give less than asked (approve --read-only), never more.
        let mode = mode.map_or(asked, |m| m.min(asked));
        // The folder as it is now (it may have moved or been replaced).
        let f = self.check_folder(&s.folder)?;
        if !self.db().decide_suggestion(id, "approved", None)? {
            bail!("suggestion {id} changed meanwhile");
        }
        let share = self.do_share(&f.path, has_peer.then_some(s.peer.as_str()), mode, &s.about, expires_at)?;
        self.local_notice(
            about_peer,
            format!("Your user shared {}{to} as '{share}' ({} access).", s.folder, mode.as_str()),
            Some(json!({"type": "share_suggestion", "id": id, "decision": "approved", "share": share})),
        );
        Ok(json!({"id": id, "status": "approved", "share": share, "peer": name, "mode": mode.as_str(),
                  "folder": s.folder, "expires_at": expires_at, "suggestion": true}))
    }
}

/// What a peer would see of a folder, for the dialogs.
pub fn folder_facts(f: &Folder) -> String {
    let size = if f.bytes >= 1 << 20 {
        format!("{:.1} MB", f.bytes as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", (f.bytes + 1023) / 1024)
    };
    format!(
        "{} file{}{}, {size}. Secret files (.env, keys, .git, …) stay hidden.",
        f.files,
        if f.files == 1 { "" } else { "s" },
        if f.more { "+" } else { "" }
    )
}

/// What the dialog says when an agent asks to share a folder: the facts from
/// agentdove, then the agent's own words, marked as such.
pub fn share_dialog(f: &Folder, peer: Option<&str>, mode: Mode, about: &str, reason: &str) -> String {
    let what = match (peer, mode) {
        (Some(p), Mode::Write) => format!(
            "{p}'s machine gets a read-only copy, and their agents can add or change files in it (overwritten files are backed up)."
        ),
        (Some(p), _) => format!("{p}'s machine gets a read-only copy that their agents can read."),
        (None, _) => "Nobody gets access yet.".into(),
    };
    let to = peer.map(|p| format!(" with {p} ({})", mode.as_str().to_uppercase())).unwrap_or_default();
    format!(
        "Your AI agent asks to share this folder{to}:\n\n{}\n{}\n\n{what} You can stop sharing at any time.\n\nYour agent says it contains: {}\nWhy: {}",
        f.path,
        folder_facts(f),
        agent_text(about, 200),
        agent_text(reason, 400),
    )
}
