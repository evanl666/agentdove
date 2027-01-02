//! Rooms: named groups run by one machine (the hub). Members post to the
//! hub, which relays every message to all other members, so members only need
//! to be paired with the hub, not with each other. Messages queue in the
//! outbox like direct ones, so offline members get them when they come back.
//!
//! On the wire a room is the id its hub chose; locally it is a `key`: the id
//! for rooms run here, "<id>.<hub>" for others, so no peer can take over the
//! id of another hub's room.
//!
//! Locking: `self.db()` is a non-reentrant mutex. Never lock again while a
//! guard is alive, and bind results before `if let`/`match`/`for` on them
//! (their temporaries would keep the guard through the whole block).

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{Node, PErr, PResult, short_id, valid_msg_id};
use crate::{
    proto::MAX_MESSAGE_BYTES,
    store::{MessageRow, RoomLogRow, RoomRow, Store, new_id, now},
};

pub const MAX_MEMBERS: usize = 50;
/// Rooms this machine runs.
const MAX_ROOMS: usize = 200;
/// Open rooms one peer may have added this machine to (and closed ones kept).
const MAX_PER_HUB: i64 = 100;

/// "design@alice": a room name with who runs it.
pub fn room_label(name: &str, hub: &str) -> String {
    format!("{name}@{hub}")
}

/// The shape of ids `new_id` makes (a hub-chosen id can never look like a
/// room name or local key).
fn valid_room_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
}

/// Names of everyone in a room this machine runs (this machine first).
fn names_in(db: &Store, me: &str, key: &str) -> Result<Vec<String>> {
    let mut names = vec![me.to_string()];
    for id in db.room_members(key)? {
        let label = db.contact_by_id(&id)?.map(|c| c.name).unwrap_or_else(|| short_id(&id));
        names.push(distinct(&label, me, &id));
    }
    Ok(names)
}

/// Queues news about a room this machine runs for these members.
fn queue_news(db: &Store, me: &str, room: &RoomRow, to: &[String], action: &str, body: &str) -> Result<()> {
    if to.is_empty() {
        return Ok(());
    }
    let members = names_in(db, me, &room.key)?;
    let data = json!({"type": "room", "action": action, "room": {"id": room.id, "name": room.name, "members": members}});
    for peer in to {
        Node::queue_out(db, peer, &new_id(), "event", body, data.clone())?;
    }
    Ok(())
}

fn joined_key(id: &str, hub: &str) -> String {
    format!("{id}.{hub}")
}

/// Checks a room message as it arrives and returns what this machine
/// records with it: {room: <key>, room_name, from, via?, reply_to?}.
/// `me` is this machine's own name: a member named like the hub is shown
/// with its id, so it cannot pass for the hub.
pub(super) fn check_incoming(db: &Store, me: &str, peer: &str, data: Option<&Value>) -> PResult<Value> {
    let d = data.ok_or_else(|| PErr::new("bad_request", "a room message needs its room"))?;
    let id = d["room"].as_str().filter(|r| valid_msg_id(r)).ok_or_else(|| PErr::new("bad_request", "invalid room"))?;
    let not_member = || PErr::new("not_member", "this machine is not in that room");
    let label = |p: &str| db.contact_by_id(p).ok().flatten().map(|c| c.name).unwrap_or_else(|| short_id(p));
    let mut out = json!({});
    if let Some(r) = d["reply_to"].as_str().filter(|r| valid_msg_id(r)) {
        out["reply_to"] = json!(r);
    }
    let own = db.room_of("", id)?.filter(|r| !r.closed);
    if let Some(room) = own {
        // We run it: a member's post.
        if !db.room_members(&room.key)?.iter().any(|m| m == peer) {
            return Err(not_member());
        }
        out["room"] = json!(room.key);
        out["room_name"] = json!(room.name);
        out["from"] = json!(distinct(&label(peer), me, peer));
        return Ok(out);
    }
    let joined = db.room_of(peer, id)?.filter(|r| !r.closed).ok_or_else(not_member)?;
    out["room"] = json!(joined.key);
    out["room_name"] = json!(joined.name);
    // From the hub: its own post, or a member's that it relays.
    match d["from"].as_str().filter(|f| crate::config::valid_peer_name(f)) {
        Some(f) => {
            out["from"] = json!(f);
            out["via"] = json!(label(peer));
        }
        None => out["from"] = json!(label(peer)),
    }
    Ok(out)
}

/// A member's name as relayed: never the same as the hub's own name.
fn distinct(label: &str, me: &str, peer: &str) -> String {
    if label != me {
        return label.to_string();
    }
    let short: String = label.chars().take(24).collect();
    format!("{}-{}", short.trim_end_matches('-'), &short_id(peer)[..6])
}

impl Node {
    pub(super) fn queue_out(db: &Store, peer: &str, id: &str, kind: &str, body: &str, data: Value) -> Result<()> {
        db.add_message(&MessageRow {
            id: id.into(),
            direction: "out".into(),
            peer: peer.into(),
            kind: kind.into(),
            body: body.into(),
            data: Some(data),
            created_at: now(),
            read: true,
            delivered: false,
        })?;
        Ok(())
    }

    fn hub_label(&self, r: &RoomRow) -> String {
        if r.hub.is_empty() { "you".into() } else { self.peer_label(&r.hub) }
    }

    /// Everyone in a room this machine runs, by name (this machine first).
    fn member_names(&self, key: &str) -> Result<Vec<String>> {
        names_in(&self.db(), &self.name, key)
    }

    /// Tells members of a room this machine runs about a change.
    fn announce(&self, room: &RoomRow, to: &[String], action: &str, body: &str) -> Result<()> {
        queue_news(&self.db(), &self.name, room, to, action, body)?;
        self.outbox_kick.notify_one();
        Ok(())
    }

    /// A room by local key, id, name, or name@<who runs it>.
    pub fn resolve_room(&self, who: &str) -> Result<RoomRow> {
        let rooms = self.db().rooms()?;
        // Never another hub's id: it is chosen by that peer.
        if let Some(r) = rooms.iter().find(|r| r.key == who || (r.hub.is_empty() && r.id == who)) {
            return Ok(r.clone());
        }
        let (name, hub) = match who.rsplit_once('@') {
            Some((n, h)) => (n, Some(h)),
            None => (who, None),
        };
        let open: Vec<&RoomRow> = rooms.iter().filter(|r| !r.closed).collect();
        let found: Vec<&&RoomRow> = open.iter().filter(|r| r.name == name && hub.is_none_or(|h| self.hub_label(r) == h)).collect();
        match found.as_slice() {
            [r] => Ok((**r).clone()),
            [] if rooms.iter().any(|r| r.closed && r.name == name) => {
                bail!("you are no longer in the room '{name}' (it was closed, or you left or were removed)")
            }
            [] => {
                let mut names: Vec<String> = open.iter().map(|r| r.name.clone()).collect();
                names.sort();
                names.dedup();
                let more = names.len().saturating_sub(20);
                names.truncate(20);
                bail!(
                    "no room {who:?}{}",
                    match (names.is_empty(), more) {
                        (true, _) => " (you are in no rooms)".to_string(),
                        (false, 0) => format!("; your rooms: {}", names.join(", ")),
                        (false, n) => format!("; your rooms: {} and {n} more (see the rooms tool)", names.join(", ")),
                    }
                )
            }
            many => bail!(
                "several rooms are named {name:?}; say which: {}",
                many.iter().map(|r| room_label(&r.name, &self.hub_label(r))).collect::<Vec<_>>().join(", ")
            ),
        }
    }

    fn own_room(&self, who: &str) -> Result<RoomRow> {
        let r = self.resolve_room(who)?;
        if r.closed {
            bail!("the room '{}' is closed", r.name);
        }
        if !r.hub.is_empty() {
            bail!("{} runs the room '{}'; only they can change who is in it", self.hub_label(&r), r.name);
        }
        Ok(r)
    }

    fn peer_ids(&self, peers: &[String]) -> Result<Vec<(String, String)>> {
        let mut out: Vec<(String, String)> = Vec::new();
        for p in peers {
            let (id, name) = self.resolve_peer(p)?;
            if !out.iter().any(|(i, _)| *i == id.to_string()) {
                out.push((id.to_string(), name));
            }
        }
        Ok(out)
    }

    pub fn room_create(&self, name: &str, members: &[String]) -> Result<Value> {
        if !crate::config::valid_name(name) {
            bail!("invalid room name {name:?}: {}", crate::config::name_rule(name));
        }
        let rooms = self.db().rooms()?;
        let own: Vec<&RoomRow> = rooms.iter().filter(|r| r.hub.is_empty() && !r.closed).collect();
        if own.iter().any(|r| r.name == name) {
            bail!("you already have a room named '{name}'");
        }
        if own.len() >= MAX_ROOMS {
            bail!("you run {MAX_ROOMS} rooms already; close some first");
        }
        let peers = self.peer_ids(members)?;
        if peers.len() > MAX_MEMBERS {
            bail!("a room has at most {MAX_MEMBERS} members");
        }
        let id = new_id();
        let room = RoomRow { key: id.clone(), id, name: name.into(), hub: String::new(), members: vec![], created_at: now(), closed: false };
        // One lock for the members and their "added" news, so no relay can
        // reach a new member before it knows the room.
        let names = {
            let db = self.db();
            db.put_room(&room, true)?;
            for (id, _) in &peers {
                db.add_room_member(&room.key, id)?;
            }
            let names = names_in(&db, &self.name, &room.key)?;
            let ids: Vec<String> = peers.iter().map(|(i, _)| i.clone()).collect();
            let body = format!("{} added you to the room '{name}' (members: {})", self.name, names.join(", "));
            queue_news(&db, &self.name, &room, &ids, "added", &body)?;
            names
        };
        self.outbox_kick.notify_one();
        Ok(json!({"room": name, "id": room.key, "members": names}))
    }

    pub fn room_add(&self, room: &str, members: &[String]) -> Result<Value> {
        let r = self.own_room(room)?;
        let peers = self.peer_ids(members)?;
        // One lock: see room_create.
        let (names, all) = {
            let db = self.db();
            let before = db.room_members(&r.key)?;
            if before.len() + peers.iter().filter(|(i, _)| !before.contains(i)).count() > MAX_MEMBERS {
                bail!("a room has at most {MAX_MEMBERS} members");
            }
            let mut added = Vec::new();
            for (id, name) in &peers {
                if db.add_room_member(&r.key, id)? {
                    added.push((id.clone(), name.clone()));
                }
            }
            let names: Vec<String> = added.iter().map(|(_, n)| n.clone()).collect();
            let all = names_in(&db, &self.name, &r.key)?;
            if !added.is_empty() {
                let ids: Vec<String> = added.iter().map(|(i, _)| i.clone()).collect();
                let body = format!("{} added you to the room '{}' (members: {})", self.name, r.name, all.join(", "));
                queue_news(&db, &self.name, &r, &ids, "added", &body)?;
                queue_news(&db, &self.name, &r, &before, "members", &format!("{} joined the room '{}'", names.join(", "), r.name))?;
            }
            (names, all)
        };
        self.outbox_kick.notify_one();
        Ok(json!({"room": r.name, "added": names, "members": all}))
    }

    pub fn room_remove(&self, room: &str, members: &[String]) -> Result<Value> {
        let r = self.own_room(room)?;
        let peers = self.peer_ids(members)?;
        let mut removed = Vec::new();
        for (id, name) in &peers {
            let gone = self.db().remove_room_member(&r.key, id)?;
            if gone {
                removed.push((id.clone(), name.clone()));
            }
        }
        let names: Vec<String> = removed.iter().map(|(_, n)| n.clone()).collect();
        if !removed.is_empty() {
            let ids: Vec<String> = removed.iter().map(|(i, _)| i.clone()).collect();
            self.announce(&r, &ids, "removed", &format!("{} removed you from the room '{}'", self.name, r.name))?;
            let rest = self.db().room_members(&r.key)?;
            self.announce(&r, &rest, "members", &format!("{} left the room '{}'", names.join(", "), r.name))?;
        }
        Ok(json!({"room": r.name, "removed": names, "members": self.member_names(&r.key)?}))
    }

    pub fn room_close(&self, room: &str) -> Result<Value> {
        let r = self.own_room(room)?;
        let members = self.db().room_members(&r.key)?;
        self.announce(&r, &members, "closed", &format!("{} closed the room '{}'", self.name, r.name))?;
        self.db().close_room(&r.key)?;
        Ok(json!({"closed": r.name}))
    }

    pub fn room_leave(&self, room: &str) -> Result<Value> {
        let r = self.resolve_room(room)?;
        if r.hub.is_empty() {
            bail!("you run the room '{}': close it instead (`{} room close {}`)", r.name, crate::setup::cli(), r.name);
        }
        if !r.closed {
            let data = json!({"type": "room", "action": "leave", "room": {"id": r.id}});
            let db = self.db();
            Self::queue_out(&db, &r.hub, &new_id(), "event", &format!("{} left the room '{}'", self.name, r.name), data)?;
            db.close_room(&r.key)?;
            drop(db);
            self.outbox_kick.notify_one();
        }
        Ok(json!({"left": r.name}))
    }

    pub async fn room_send(&self, room: &str, text: &str, reply_to: Option<String>) -> Result<Value> {
        let r = self.resolve_room(room)?;
        if r.closed {
            bail!("the room '{}' is closed", r.name);
        }
        if reply_to.as_ref().is_some_and(|x| !valid_msg_id(x)) {
            bail!("invalid reply_to id (use the id shown in the inbox)");
        }
        if text.trim().is_empty() {
            bail!("message is empty");
        }
        if text.len() > MAX_MESSAGE_BYTES {
            bail!("message is too long (max {MAX_MESSAGE_BYTES} bytes)");
        }
        let id = new_id();
        let log = RoomLogRow { id: id.clone(), sender: String::new(), via: None, body: text.into(), reply_to: reply_to.clone(), created_at: now() };
        let mut data = json!({"room": r.id});
        if let Some(x) = &reply_to {
            data["reply_to"] = json!(x);
        }
        if r.hub.is_empty() {
            let members = self.db().room_members(&r.key)?;
            {
                let db = self.db();
                db.add_room_log(&r.key, &log)?;
                for m in &members {
                    Self::queue_out(&db, m, &id, "room", text, data.clone())?;
                }
            }
            self.outbox_kick.notify_one();
            let to: Vec<String> = members.iter().map(|m| self.peer_label(m)).collect();
            let note = if to.is_empty() { "nobody else is in the room yet" } else { "everyone else in the room gets it: right away, or when their machine comes online. Nothing to check." };
            return Ok(json!({"status": "sent", "room": r.name, "id": id, "members": members.len(), "to": to, "note": note}));
        }
        let m = MessageRow {
            id: id.clone(),
            direction: "out".into(),
            peer: r.hub.clone(),
            kind: "room".into(),
            body: text.into(),
            data: Some(data),
            created_at: now(),
            read: true,
            delivered: false,
        };
        let hub = self.peer_label(&r.hub);
        let v = match self.send_row(m, &hub).await {
            Ok(v) => v,
            Err(e) => {
                // The hub says we are not in it (any more): end it here too.
                if format!("{e:#}").contains("(not_member)") {
                    self.db().close_room(&r.key)?;
                }
                return Err(e);
            }
        };
        self.db().add_room_log(&r.key, &log)?;
        let mut out = json!({"status": v["status"], "room": r.name, "id": id, "via": hub});
        if let Some(n) = v.get("note") {
            out["note"] = n.clone();
        }
        Ok(out)
    }

    pub fn rooms_json(&self) -> Result<Value> {
        let rooms = self.db().rooms()?;
        let mut out = Vec::new();
        for r in rooms {
            let members = if r.hub.is_empty() { self.member_names(&r.key)? } else { r.members.clone() };
            out.push(json!({"name": r.name, "id": r.key, "run_by": self.hub_label(&r), "members": members, "closed": r.closed}));
        }
        Ok(json!(out))
    }

    pub fn room_history(&self, room: &str, limit: usize) -> Result<Value> {
        let r = self.resolve_room(room)?;
        let rows = self.db().room_log(&r.key, limit.clamp(1, 500))?;
        let msgs: Vec<Value> = rows
            .into_iter()
            .map(|e| {
                json!({"id": e.id, "from": if e.sender.is_empty() { "you".to_string() } else { e.sender },
                    "via": e.via, "body": e.body, "reply_to": e.reply_to, "at": e.created_at})
            })
            .collect();
        Ok(json!({"room": r.name, "run_by": self.hub_label(&r), "closed": r.closed, "messages": msgs}))
    }

    /// After a room message was stored: log it, and as the hub pass it on.
    pub(super) fn on_room_message(&self, peer: &str, id: &str, body: &str, d: &Value, created_at: i64) {
        let key = d["room"].as_str().unwrap_or("").to_string();
        let room = self.db().room(&key).ok().flatten();
        let Some(room) = room else { return };
        let from = d["from"].as_str().unwrap_or("?").to_string();
        let reply_to = d["reply_to"].as_str().map(String::from);
        let log = RoomLogRow {
            id: id.into(),
            sender: from.clone(),
            via: d["via"].as_str().map(String::from),
            body: body.into(),
            reply_to: reply_to.clone(),
            created_at,
        };
        let db = self.db();
        if !db.add_room_log(&room.key, &log).unwrap_or(false) || !room.hub.is_empty() {
            return;
        }
        let mut data = json!({"room": room.id, "from": from});
        if let Some(x) = &reply_to {
            data["reply_to"] = json!(x);
        }
        let members = db.room_members(&room.key).unwrap_or_default();
        for m in members.into_iter().filter(|m| m != peer) {
            let _ = Self::queue_out(&db, &m, id, "room", body, data.clone());
        }
        drop(db);
        self.outbox_kick.notify_one();
    }

    /// A room event from a peer: membership news from a hub, or a member
    /// leaving a room this machine runs.
    pub(super) fn on_room_event(&self, peer: &str, d: &Value) {
        let room = &d["room"];
        let Some(id) = room["id"].as_str().filter(|r| valid_room_id(r)) else { return };
        let joined = self.db().room_of(peer, id).ok().flatten();
        match d["action"].as_str() {
            Some(action @ ("added" | "members")) => {
                let Some(name) = room["name"].as_str().filter(|n| crate::config::valid_name(n)) else { return };
                let members: Vec<String> = room["members"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| m.as_str().filter(|m| crate::config::valid_peer_name(m)).map(String::from))
                    .take(MAX_MEMBERS + 1)
                    .collect();
                let added = action == "added";
                match &joined {
                    // News about a room we left or were removed from: not a way back in.
                    Some(r) if r.closed && !added => return,
                    Some(_) => {}
                    None if !added => return,
                    None => {
                        let open = self.db().open_rooms_of_hub(peer).unwrap_or(i64::MAX);
                        if open >= MAX_PER_HUB {
                            return;
                        }
                    }
                }
                let _ = self.db().prune_closed_rooms(peer, MAX_PER_HUB);
                let row = RoomRow {
                    key: joined_key(id, peer),
                    id: id.into(),
                    name: name.into(),
                    hub: peer.into(),
                    members,
                    created_at: now(),
                    closed: false,
                };
                let _ = self.db().put_room(&row, added);
            }
            Some("removed") | Some("closed") => {
                if let Some(r) = joined {
                    let _ = self.db().close_room(&r.key);
                }
            }
            Some("leave") => {
                let own = self.db().room_of("", id).ok().flatten();
                let Some(r) = own.filter(|r| !r.closed) else { return };
                let gone = self.db().remove_room_member(&r.key, peer).unwrap_or(false);
                if gone {
                    let rest = self.db().room_members(&r.key).unwrap_or_default();
                    let label = self.peer_label(peer);
                    let _ = self.announce(&r, &rest, "members", &format!("{label} left the room '{}'", r.name));
                }
            }
            _ => {}
        }
    }

    /// Takes a peer out of every room this machine runs, telling the others.
    pub(super) fn leave_own_rooms(&self, peer: &str, why: &str) -> Result<Vec<String>> {
        let label = self.peer_label(peer);
        let keys = self.db().rooms_with_member(peer)?;
        let mut names = Vec::new();
        for key in keys {
            self.db().remove_room_member(&key, peer)?;
            let room = self.db().room(&key)?;
            if let Some(r) = room {
                let rest = self.db().room_members(&key)?;
                self.announce(&r, &rest, "members", &format!("{label} {why} the room '{}'", r.name))?;
                names.push(r.name);
            }
        }
        Ok(names)
    }

    /// A peer is being removed: out of our rooms, and its rooms end here.
    pub fn forget_room_peer(&self, peer: &str) -> Result<()> {
        self.leave_own_rooms(peer, "is no longer in")?;
        self.db().close_rooms_of_hub(peer)?;
        Ok(())
    }

    /// A relay to a member of our room was not delivered within 7 days
    /// (relays expire one by one): take the member out of the room on the
    /// first one, with one notice, and give up the rest of its queue for that
    /// room. Returns whether it was a relay (handled).
    pub(super) fn room_relay_expired(&self, m: &MessageRow) -> bool {
        let Some(id) = m.data.as_ref().and_then(|d| d["room"].as_str()) else { return false };
        let own = self.db().room_of("", id).ok().flatten();
        let Some(room) = own else { return false };
        let gone = self.db().remove_room_member(&room.key, &m.peer).unwrap_or(false);
        if gone {
            let _ = self.db().fail_room_relays(&m.peer, &room.id, "not delivered within 7 days");
            let label = self.peer_label(&m.peer);
            let _ = self.announce(&room, std::slice::from_ref(&m.peer), "removed", &format!("{} removed you from the room '{}' (you were away for more than 7 days)", self.name, room.name));
            let rest = self.db().room_members(&room.key).unwrap_or_default();
            let _ = self.announce(&room, &rest, "members", &format!("{label} is no longer in the room '{}'", room.name));
            self.local_notice(
                &m.peer,
                format!(
                    "{label} was taken out of the room '{}': its messages could not be delivered to them within 7 days. Add them again when they are back: `{} room add {} {label}`",
                    room.name,
                    crate::setup::cli(),
                    room.name
                ),
                None,
            );
        }
        true
    }

    /// A room message we relayed was refused for good (the member removed
    /// us, or runs a version without rooms): take them out of that room once
    /// instead of failing every message. Returns whether it was handled.
    pub(super) fn room_relay_failed(&self, m: &MessageRow, reason: &str) -> bool {
        let Some(id) = m.data.as_ref().and_then(|d| d["room"].as_str()) else { return false };
        let own = self.db().room_of("", id).ok().flatten();
        let Some(room) = own else { return false };
        let gone = self.db().remove_room_member(&room.key, &m.peer).unwrap_or(false);
        if gone {
            let rest = self.db().room_members(&room.key).unwrap_or_default();
            let label = self.peer_label(&m.peer);
            let _ = self.announce(&room, &rest, "members", &format!("{label} is no longer in the room '{}'", room.name));
            self.local_notice(
                &m.peer,
                format!(
                    "{label} was taken out of the room '{}': they cannot receive its messages ({reason}){}",
                    room.name,
                    if reason.contains("(bad_request)") { "; they may need to update agentdove (rooms need 0.5 or later)" } else { "" }
                ),
                None,
            );
        }
        true
    }
}
