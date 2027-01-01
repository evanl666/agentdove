//! Task requests (0.7): "ask bob's agent to do X and get the result back".
//!
//! A request reaches the owner (the human): a notification, the native dialog,
//! `agentdove tasks`. Its text is not in `messages`: agents get only a notice
//! that it exists, and read the text through the `requests` tool, marked as
//! the peer's, to ask their user. Once the owner accepts it (in agentdove's
//! dialog or `ui`, never on an agent's word alone) the full text goes to the
//! agents as a local "accepted" item, and an agent reports back with
//! task_finish. Status only moves forward (`store::task_rank`), so
//! replayed or reordered updates cannot undo an outcome. Updates queue in the
//! outbox, so they reach a requester that is offline later.
//!
//! Wire: kind "task" with data {op: request, title} | {op: update, task_id,
//! status} | {op: cancel, task_id}.
//!
//! Locking: `self.db()` is a non-reentrant mutex; see rooms.rs.

use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{Node, PErr, PResult, short_id, valid_msg_id};
use crate::{
    notify,
    proto::{MAX_MESSAGE_BYTES, Resp, clean_text, display_safe},
    store::{MessageRow, TaskRow, new_id, now, task_final},
};

/// Requests from one peer that may be open here at once.
const MAX_OPEN_PER_PEER: i64 = 20;
/// Requests one peer may send per day.
const MAX_PER_DAY: i64 = 50;
/// A request nobody decided on within this long expires.
const PENDING_SECS: i64 = 7 * 86400;
/// Finished tasks are forgotten after this long.
const KEEP_SECS: i64 = 30 * 86400;
pub const MAX_TITLE_CHARS: usize = 100;
/// A task's text once invisible characters are written out ([U+XXXX]).
const MAX_SHOWN_BYTES: usize = 192 * 1024;
/// What the macOS dialog can show in full (otherwise it offers no Accept).
const DIALOG_BYTES: usize = 1500;
/// What an owner may report on the wire.
const UPDATE_STATUSES: [&str; 6] = ["accepted", "declined", "done", "failed", "cancelled", "expired"];

/// Longer than message ids: a task id is typed by people and must not repeat.
pub fn new_task_id() -> String {
    format!("{}{}", new_id(), &new_id()[..4])
}

/// A one-line title: the given one, or the start of the task text, in the
/// form people and agents both see (`display_safe`).
pub fn task_title(title: Option<&str>, body: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let raw = title.filter(|t| !t.trim().is_empty()).unwrap_or(body);
    let raw: String = raw.chars().take(4 * MAX_TITLE_CHARS).collect();
    let line = display_safe(&raw).replace('\n', " ");
    let line = line.trim();
    if line.graphemes(true).count() > MAX_TITLE_CHARS {
        format!("{}…", line.graphemes(true).take(MAX_TITLE_CHARS - 1).collect::<String>())
    } else {
        line.to_string()
    }
}

fn update(task_id: &str, status: &str) -> Value {
    json!({"op": "update", "task_id": task_id, "status": status})
}

impl Node {
    // ---- arriving from a peer ----

    pub(super) fn on_task_message(self: &Arc<Self>, peer: &str, id: &str, body: &str, data: Option<&Value>) -> PResult<Resp> {
        let d = data.ok_or_else(|| PErr::new("bad_request", "a task message needs its data"))?;
        let task_id = || {
            d["task_id"]
                .as_str()
                .filter(|t| valid_msg_id(t))
                .ok_or_else(|| PErr::new("bad_request", "invalid task id"))
        };
        match d["op"].as_str() {
            Some("request") => self.on_task_request(peer, id, body, d),
            Some("update") => {
                let status = d["status"]
                    .as_str()
                    .filter(|s| UPDATE_STATUSES.contains(s))
                    .ok_or_else(|| PErr::new("bad_request", "invalid task status"))?;
                self.on_task_update(peer, id, body, task_id()?, status)
            }
            Some("cancel") => self.on_task_cancel(peer, task_id()?),
            _ => Err(PErr::new("bad_request", "unknown task operation")),
        }
    }

    fn on_task_request(self: &Arc<Self>, peer: &str, id: &str, body: &str, d: &Value) -> PResult<Resp> {
        if body.trim().is_empty() {
            return Err(PErr::new("bad_request", "a task needs a description"));
        }
        {
            let db = self.db();
            if db.task("in", peer, id)?.is_some() {
                return Ok(Resp::Ok);
            }
            let (open, today) = db.task_load(peer, now() - 86400)?;
            // A refusal the requester does not retry: retrying would hold up
            // everything else it sends here.
            if open >= MAX_OPEN_PER_PEER {
                return Err(PErr::new("too_many_open_tasks", "too many of your tasks are open there"));
            }
            if today >= MAX_PER_DAY {
                return Err(PErr::new("too_many_tasks_today", "too many task requests today"));
            }
            // Stored as people will see it and agents will get it.
            let body = display_safe(body);
            if body.len() > MAX_SHOWN_BYTES {
                return Err(PErr::new("too_large", "the task text is too long once its invisible characters are written out"));
            }
            let title = task_title(d["title"].as_str(), &body);
            db.add_task(&TaskRow {
                direction: "in".into(),
                peer: peer.into(),
                id: id.into(),
                title,
                body: body.into(),
                status: "pending".into(),
                result: None,
                created_at: now(),
                updated_at: now(),
            })?;
        }
        self.prompt_task(peer, id);
        Ok(Resp::Ok)
    }

    fn on_task_update(&self, peer: &str, id: &str, body: &str, task_id: &str, status: &str) -> PResult<Resp> {
        let db = self.db();
        if db.has_message("in", peer, id)? {
            return Ok(Resp::Ok);
        }
        let Some(t) = db.task("out", peer, task_id)? else {
            return Err(PErr::new("bad_request", "no such task"));
        };
        let result = Some(body).filter(|b| !b.is_empty());
        // Out of order or replayed: nothing to tell anyone.
        if !db.set_task_status("out", peer, task_id, status, result, false)? {
            return Ok(Resp::Ok);
        }
        db.add_message(&MessageRow {
            id: id.into(),
            direction: "in".into(),
            peer: peer.into(),
            kind: "task".into(),
            body: body.into(),
            data: Some(json!({"task_id": task_id, "status": status, "title": t.title})),
            created_at: now(),
            read: false,
            delivered: true,
        })?;
        drop(db);
        self.inbox_notify.notify_waiters();
        self.notify_human(peer, "task update", status);
        Ok(Resp::Ok)
    }

    fn on_task_cancel(&self, peer: &str, task_id: &str) -> PResult<Resp> {
        {
            // Read and change under one guard: an accept racing this cancel
            // must not be overtaken by a decision made on a stale status.
            let db = self.db();
            let t = db.task("in", peer, task_id)?;
            // Unknown (never arrived, or long forgotten): nothing to stop.
            let Some(t) = t else { return Ok(Resp::Ok) };
            match t.status.as_str() {
                "pending" => {
                    if db.set_task_status_if("in", peer, task_id, &["pending"], "cancelled", None)? {
                        Self::queue_out(&db, peer, &new_id(), "task", "", update(task_id, "cancelled"))?;
                    }
                }
                "accepted" => {
                    if !db.set_task_status_if("in", peer, task_id, &["accepted"], "cancel_requested", None)? {
                        return Ok(Resp::Ok);
                    }
                    db.add_message(&MessageRow {
                        id: new_id(),
                        direction: "in".into(),
                        peer: peer.into(),
                        kind: "task".into(),
                        body: String::new(),
                        data: Some(json!({"task_id": task_id, "op": "cancel", "title": t.title})),
                        created_at: now(),
                        read: false,
                        delivered: true,
                    })?;
                }
                "cancel_requested" => {}
                // Already over: tell them how it ended (their copy may be
                // stale), but only once more, however often they ask.
                s => {
                    if db.task_updates_sent(peer, task_id, s)? < 2 {
                        Self::queue_out(&db, peer, &new_id(), "task", t.result.as_deref().unwrap_or(""), update(task_id, s))?;
                    }
                }
            }
        }
        self.outbox_kick.notify_one();
        self.inbox_notify.notify_waiters();
        Ok(Resp::Ok)
    }

    /// Tells the owner about a new request: a notification, and on macOS the
    /// dialog (the request's text is shown only to people).
    fn prompt_task(self: &Arc<Self>, peer: &str, id: &str) {
        let name = self.peer_label(peer);
        let cli = crate::setup::cli();
        // Agents learn of it too, so they can ask their user (the text itself
        // is theirs only through `requests`, marked as the peer's).
        self.local_notice(
            peer,
            format!(
                "{name} asks your agent to do a task (task {id}; the requests tool shows its text, written by them). \
                 Your user decides: tell them what it asks, and if they want it done, accept_task (agentdove shows \
                 them the whole text to confirm) or decline_task."
            ),
            Some(json!({"type": "task_request", "task_id": id})),
        );
        let summary = format!("{name} sent you a task request. Review it: {cli} ui (or {cli} tasks)");
        if !notify::dialogs_enabled() {
            notify::notify("agentdove: task request", &summary);
            return;
        }
        let node = self.clone();
        let (peer, id) = (peer.to_string(), id.to_string());
        tokio::spawn(async move {
            let _guard = node.dialog_lock.lock().await;
            let t = node.db().task("in", &peer, &id).ok().flatten();
            let Some(t) = t.filter(|t| t.status == "pending") else { return };
            let body = display_safe(&t.body);
            let whole = body.len() <= DIALOG_BYTES;
            let shown = if whole {
                body.clone()
            } else {
                format!("{}…\n\n(longer than this window: read all of it with `{cli} ui` before deciding)", clean_text(&body, DIALOG_BYTES))
            };
            let text = format!(
                "\"{name}\" (key {}…) asks your AI agent to do a task:\n\n{}\n\n{}\n\n\
                 Written by them, so it may be misleading. If you accept, your agent gets this \
                 text as a task; it does not give them any access.\n\n\
                 You can also decide later in a terminal:\n  {cli} ui   (or {cli} task accept {id} / {cli} task decline {id})",
                short_id(&peer),
                t.title,
                shown
            );
            // Accept only what was shown in full.
            let buttons: &'static [&'static str] = if whole { &["Decline", "Accept"] } else { &["Decline", "Review in terminal"] };
            let secs = std::env::var("AGENTDOVE_DIALOG_TIMEOUT")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(600)
                .clamp(5, 3600);
            let choice = notify::dialog("agentdove: task request", text, buttons, Duration::from_secs(secs)).await;
            let r = match choice.as_deref() {
                Some("Accept") => node.task_accept(&id).map(|_| ()),
                Some("Decline") => node.task_decline(&id, None).map(|_| ()),
                _ => {
                    notify::notify("agentdove: task request waiting", &summary);
                    Ok(())
                }
            };
            if let Err(e) = r {
                tracing::debug!("dialog decision for task {id} ignored: {e:#}");
            }
        });
    }

    /// The dialog text for accepting a pending request, and whether it
    /// shows the whole task (otherwise it must not offer to accept).
    pub fn task_dialog_text(&self, id: &str) -> Result<(String, bool)> {
        let t = self.find_task("in", id)?;
        if t.status != "pending" {
            bail!("task {} is {}; only a pending request can be accepted", t.id, t.status);
        }
        let body = display_safe(&t.body);
        let whole = body.len() <= DIALOG_BYTES;
        let text = format!(
            "\"{}\" (key {}…) asks your AI agent to do a task:\n\n{}\n\n{}\n\n\
             Written by them, so it may be misleading. If you accept, your agent gets this text as a task; it does not \
             give them any access. Your AI agent asks you to accept it.",
            self.peer_label(&t.peer),
            short_id(&t.peer),
            t.title,
            if whole { body } else { String::new() }
        );
        Ok((text, whole))
    }

    // ---- the owner (incoming tasks) ----

    /// One task by id (or unique prefix) in one direction.
    fn find_task(&self, direction: &str, id: &str) -> Result<TaskRow> {
        let id = id.trim();
        if !valid_msg_id(id) {
            bail!("invalid task id {id:?} (see `{} tasks`)", crate::setup::cli());
        }
        let all = self.db().tasks(None, true, 10_000)?;
        let found: Vec<TaskRow> = all.into_iter().filter(|t| t.direction == direction && t.id.starts_with(id)).collect();
        match found.len() {
            1 => Ok(found.into_iter().next().expect("one")),
            0 => bail!("no task {id} {} (see `{} tasks --all`)", if direction == "in" { "sent to you" } else { "that you sent" }, crate::setup::cli()),
            _ => bail!("task id {id} is ambiguous; use more characters"),
        }
    }

    /// The owner takes a request: the requester is told, and the task (with
    /// its full text) goes to this machine's agents.
    pub fn task_accept(&self, id: &str) -> Result<Value> {
        let t = self.find_task("in", id)?;
        if t.status != "pending" {
            bail!("task {} is {}; only a pending request can be accepted", t.id, t.status);
        }
        {
            let db = self.db();
            if !db.set_task_status_if("in", &t.peer, &t.id, &["pending"], "accepted", None)? {
                bail!("task {} changed meanwhile; see `{} tasks`", t.id, crate::setup::cli());
            }
            Self::queue_out(&db, &t.peer, &new_id(), "task", "", update(&t.id, "accepted"))?;
            db.add_message(&MessageRow {
                id: new_id(),
                direction: "in".into(),
                peer: t.peer.clone(),
                kind: "task".into(),
                // Exactly the text the owner was shown.
                body: display_safe(&t.body),
                data: Some(json!({"task_id": t.id, "op": "accepted", "title": display_safe(&t.title)})),
                created_at: now(),
                read: false,
                delivered: true,
            })?;
        }
        self.outbox_kick.notify_one();
        self.inbox_notify.notify_waiters();
        Ok(json!({"task_id": t.id, "status": "accepted", "peer": self.peer_label(&t.peer), "title": t.title}))
    }

    pub fn task_decline(&self, id: &str, reason: Option<String>) -> Result<Value> {
        let t = self.find_task("in", id)?;
        if t.status != "pending" {
            bail!("task {} is {}; only a pending request can be declined", t.id, t.status);
        }
        let reason = reason.map(|r| clean_text(&r, MAX_MESSAGE_BYTES)).unwrap_or_default();
        {
            let db = self.db();
            if !db.set_task_status_if("in", &t.peer, &t.id, &["pending"], "declined", Some(&reason).filter(|r| !r.is_empty()).map(|r| r.as_str()))? {
                bail!("task {} changed meanwhile; see `{} tasks`", t.id, crate::setup::cli());
            }
            Self::queue_out(&db, &t.peer, &new_id(), "task", &reason, update(&t.id, "declined"))?;
        }
        self.outbox_kick.notify_one();
        Ok(json!({"task_id": t.id, "status": "declined", "peer": self.peer_label(&t.peer), "title": t.title}))
    }

    /// Reports the outcome of an accepted task to the requester.
    pub fn task_finish(&self, id: &str, status: &str, result: &str) -> Result<Value> {
        if !["done", "failed"].contains(&status) {
            bail!("status must be done or failed");
        }
        if result.len() > MAX_MESSAGE_BYTES {
            bail!("the result is limited to {MAX_MESSAGE_BYTES} bytes; send longer results with send_file (reply_to the task id)");
        }
        let t = self.find_task("in", id)?;
        if !["accepted", "cancel_requested"].contains(&t.status.as_str()) {
            bail!(
                "task {} is {}; only a task your user accepted can be finished",
                t.id,
                t.status
            );
        }
        {
            let db = self.db();
            if !db.set_task_status_if("in", &t.peer, &t.id, &["accepted", "cancel_requested"], status, Some(result))? {
                bail!("task {} changed meanwhile; see `{} tasks`", t.id, crate::setup::cli());
            }
            Self::queue_out(&db, &t.peer, &new_id(), "task", result, update(&t.id, status))?;
        }
        self.outbox_kick.notify_one();
        // No title here: it was written by the peer, and this goes to an agent as is.
        Ok(json!({"task_id": t.id, "status": status, "peer": self.peer_label(&t.peer),
                  "note": "sent to them (delivered automatically if they are offline)"}))
    }

    // ---- the requester (outgoing tasks) ----

    pub async fn task_request(&self, who: &str, title: Option<&str>, body: &str) -> Result<Value> {
        let (id, name) = self.resolve_peer(who)?;
        let peer = id.to_string();
        if body.trim().is_empty() {
            bail!("describe the task");
        }
        if body.len() > MAX_MESSAGE_BYTES {
            bail!("a task description is limited to {MAX_MESSAGE_BYTES} bytes; send material with send_file and refer to it");
        }
        if display_safe(body).len() > MAX_SHOWN_BYTES {
            bail!("the task text has too many invisible or control characters (each is shown to the owner as [U+XXXX]); remove them");
        }
        let title = task_title(title, body);
        let task_id = new_task_id();
        self.db().add_task(&TaskRow {
            direction: "out".into(),
            peer: peer.clone(),
            id: task_id.clone(),
            title: title.clone(),
            body: body.into(),
            status: "sent".into(),
            result: None,
            created_at: now(),
            updated_at: now(),
        })?;
        let m = MessageRow {
            id: task_id.clone(),
            direction: "out".into(),
            peer: peer.clone(),
            kind: "task".into(),
            body: body.into(),
            data: Some(json!({"op": "request", "title": title})),
            created_at: now(),
            read: true,
            delivered: false,
        };
        match self.send_row(m, &name).await {
            Ok(mut v) => {
                v["task_id"] = json!(task_id);
                v["title"] = json!(title);
                v["next"] = json!(format!(
                    "{name}'s user decides whether their agent takes it; updates arrive in your inbox \
                     (wait_for_message(task=\"{task_id}\")) and in tasks()"
                ));
                Ok(v)
            }
            Err(e) => {
                let reason = self.task_refusal(&peer, &name, &format!("{e:#}")).await;
                let _ = self.db().set_task_status("out", &peer, &task_id, "failed", Some(&reason), false);
                bail!("{reason}")
            }
        }
    }

    /// Why a peer refused a request, in words: a version before 0.7 does
    /// not know tasks (it answers bad_request, and its Hello has no version).
    async fn task_refusal(&self, peer: &str, name: &str, reason: &str) -> String {
        if reason.contains("(bad_request)") && self.peer_knows_tasks(peer).await == Some(false) {
            format!("{name} cannot receive tasks yet: they need agentdove 0.7 or later")
        } else {
            format!("{name} did not accept the task: {}", clean_text(reason, 300))
        }
    }

    /// Asks the owner to stop a task we sent (or withdraws it if it has not left).
    pub fn task_cancel(&self, id: &str) -> Result<Value> {
        let t = self.find_task("out", id)?;
        if task_final(&t.status) {
            bail!("task {} is already {}", t.id, t.status);
        }
        let status = {
            let db = self.db();
            let unsent = db.is_pending_out(&t.peer, &t.id)?;
            if unsent {
                db.mark_failed(&t.peer, &t.id, "cancelled by you")?;
                db.set_task_status("out", &t.peer, &t.id, "cancelled", None, false)?;
            } else {
                db.set_task_status("out", &t.peer, &t.id, "cancel_pending", None, true)?;
            }
            // Also when it had not left: it may be on its way right now.
            Self::queue_out(&db, &t.peer, &new_id(), "task", "", json!({"op": "cancel", "task_id": t.id}))?;
            if unsent { "cancelled" } else { "cancel_pending" }
        };
        self.outbox_kick.notify_one();
        Ok(json!({"task_id": t.id, "status": status, "peer": self.peer_label(&t.peer), "title": t.title}))
    }

    /// A request we queued could not be delivered (refused, or 7 days passed).
    pub(super) async fn task_send_failed(&self, m: &MessageRow, reason: &str, expired: bool) -> bool {
        if m.data.as_ref().and_then(|d| d["op"].as_str()) != Some("request") {
            return false;
        }
        let name = self.peer_label(&m.peer);
        let (status, text) = if expired {
            ("expired", format!("{name} was not reachable for 7 days, so your task \"{}\" was dropped", self.task_title_of(&m.peer, &m.id)))
        } else {
            ("failed", self.task_refusal(&m.peer, &name, reason).await)
        };
        let changed = self.db().set_task_status("out", &m.peer, &m.id, status, Some(&text), false).unwrap_or(false);
        if changed {
            self.local_notice(&m.peer, format!("{text} (task id {}).", m.id), Some(json!({"type": "task", "task_id": m.id, "status": status})));
        }
        true
    }

    fn task_title_of(&self, peer: &str, id: &str) -> String {
        self.db().task("out", peer, id).ok().flatten().map(|t| t.title).unwrap_or_default()
    }

    // ---- both ----

    /// Tasks as shown to people (`for_agent` false) or to agents: agents
    /// never see a request the owner has not accepted.
    pub fn tasks_view(&self, peer: Option<&str>, all: bool, for_agent: bool, pending: bool) -> Result<Value> {
        let peer = match peer {
            Some(p) => Some(self.resolve_peer(p)?.0.to_string()),
            None => None,
        };
        let rows = if pending { self.db().pending_tasks()? } else { self.db().tasks(peer.as_deref(), all, 100)? };
        let mut hidden = 0;
        let mut out = Vec::new();
        for t in rows {
            let never_accepted = t.direction == "in" && ["pending", "declined", "expired", "cancelled"].contains(&t.status.as_str());
            if for_agent && never_accepted {
                hidden += 1;
                continue;
            }
            out.push(json!({
                "task_id": t.id,
                "direction": if t.direction == "out" { "sent" } else { "received" },
                "peer": self.peer_label(&t.peer),
                "title": display_safe(&t.title),
                "task": display_safe(&t.body),
                "status": t.status,
                "result": t.result.as_deref().map(display_safe),
                "created_at": t.created_at,
                "updated_at": t.updated_at,
            }));
        }
        Ok(json!({"tasks": out, "hidden_requests": hidden}))
    }

    /// Hourly: requests nobody decided on expire; old finished tasks go.
    pub(super) fn task_housekeeping(&self) {
        let stale = self.db().stale_pending_tasks(now() - PENDING_SECS).unwrap_or_default();
        for t in stale {
            let db = self.db();
            if db.set_task_status_if("in", &t.peer, &t.id, &["pending"], "expired", None).unwrap_or(false) {
                let _ = Self::queue_out(&db, &t.peer, &new_id(), "task", "nobody decided on it within 7 days", update(&t.id, "expired"));
            }
        }
        let _ = self.db().prune_tasks(now() - KEEP_SECS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_cut_by_grapheme_and_show_what_agents_get() {
        let apples = format!("{}END", "🍎".repeat(40));
        assert_eq!(task_title(Some(&apples), "x"), apples);
        assert_eq!(task_title(Some("fix\nit a\u{200D}\u{200D}"), "x"), "fix it a[U+200D][U+200D]");
        let long = task_title(None, &"é".repeat(300));
        assert_eq!(long.chars().count(), MAX_TITLE_CHARS);
        assert!(long.ends_with('…'));
    }
}
