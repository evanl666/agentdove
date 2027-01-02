//! Handles local control requests inside the daemon.

use std::{
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::{
    ipc::Ctl,
    localfs::Dir,
    node::{FetchTarget, MAX_READ_BYTES, Node, WriteSource, short_id},
    proto::Mode,
    sandbox::{Share, build_excludes, fold, local_write_rel, normalize_rel},
    store::{ShareRow, now},
};

const DEFAULT_FETCH_LIMIT: u64 = 20 * 1024 * 1024 * 1024;

/// Turns a local path supplied by an agent into components below `root`
/// (the agent's working directory). This is a lexical check; symlinks are
/// handled when the path is used, by walking it with O_NOFOLLOW (localfs).
/// `for_write` additionally refuses auto-executed config (.vscode, rc files).
pub fn confine_rel(root: &Path, p: &str, for_write: bool) -> Result<(PathBuf, Vec<String>)> {
    if !root.is_absolute() {
        bail!("working directory {} must be an absolute path", root.display());
    }
    let canon_root = fs::canonicalize(root).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            anyhow!("{p:?} is not in your working directory {} (that folder does not exist yet)", root.display())
        }
        _ => anyhow!("working directory {} is unavailable: {e}", root.display()),
    })?;
    let raw = Path::new(p);
    let rel = if raw.is_absolute() {
        raw.strip_prefix(&canon_root)
            .or_else(|_| raw.strip_prefix(root))
            .map_err(|_| anyhow!("path {p:?} is outside your working directory {}", root.display()))?
            .to_path_buf()
    } else {
        raw.to_path_buf()
    };
    let mut comps = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => comps.push(
                s.to_str()
                    .ok_or_else(|| anyhow!("path {p:?} is not valid UTF-8"))?
                    .to_string(),
            ),
            Component::CurDir => {}
            Component::ParentDir => bail!("'..' is not allowed in local paths"),
            _ => bail!("invalid path {p:?}"),
        }
    }
    if !comps.is_empty() {
        let joined = comps.join("/");
        let ok = if for_write {
            local_write_rel(&joined).is_ok()
        } else {
            let ex = build_excludes(&[])?;
            normalize_rel(&joined).is_ok()
                && !(1..=comps.len()).any(|i| {
                    let pre = comps[..i].join("/");
                    ex.is_match(&pre) || ex.is_match(fold(&pre))
                })
        };
        if !ok {
            bail!("path {p:?} is protected (keys, .env, .git, editor/agent config, shell rc files) or unsafe");
        }
    }
    Ok((canon_root, comps))
}

/// Messages as shown to clients. `trusted` is true only for notices our own
/// node generated; everything else came from a peer.
pub fn inbox_json(node: &Node, msgs: Vec<crate::store::MessageRow>) -> Value {
    let out: Vec<Value> = msgs
        .into_iter()
        .map(|m| {
            let mut v = json!({
                "id": m.id,
                "from": node.peer_label(&m.peer),
                "kind": m.kind,
                "trusted": m.kind == "notice",
                "body": m.body,
                "data": m.data,
                "at": m.created_at,
                "read": m.read,
            });
            if let Some(d) = &m.data {
                if let Some(r) = d.get("reply_to").and_then(|r| r.as_str()) {
                    v["reply_to"] = json!(r);
                }
                // Checked when it arrived: who wrote it, in which room, and
                // the hub that relayed it.
                if m.kind == "room" && m.direction == "in" {
                    if let Some(f) = d.get("from").and_then(|f| f.as_str()) {
                        v["from"] = json!(f);
                    }
                    v["room"] = d.get("room_name").cloned().unwrap_or(Value::Null);
                    if let Some(via) = d.get("via") {
                        v["via"] = via.clone();
                    }
                }
                if m.kind == "file" {
                    v["file"] = d.get("file").cloned().unwrap_or(Value::Null);
                    v["size"] = d.get("size").cloned().unwrap_or(Value::Null);
                    if m.direction == "in" && d.get("saved_to").is_none() {
                        v["kept_until"] = json!(m.created_at + crate::store::KEEP_READ_SECS);
                    }
                }
            }
            v
        })
        .collect();
    json!(out)
}

/// Opens a local file to send. Paths from agents (with `confine`) are walked
/// without following symlinks and may not name protected files.
fn open_source(source: &str, confine: Option<&str>) -> Result<(fs::File, String)> {
    match confine {
        Some(root) => {
            let (root, comps) = confine_rel(Path::new(root), source, false)?;
            let (name, parents) = comps
                .split_last()
                .ok_or_else(|| anyhow!("a file path is required"))?;
            let f = Dir::open(&root, false)?
                .walk(parents, false)?
                .open_file(name, libc::O_RDONLY, 0)
                .map_err(|e| anyhow!("cannot read {source:?}: {e}"))?;
            Ok((f, name.clone()))
        }
        None => {
            let p = absolute(source)?;
            let f = crate::localfs::open_regular(&p).map_err(|e| anyhow!("cannot read {}: {e}", p.display()))?;
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| anyhow!("invalid file"))?;
            Ok((f, name))
        }
    }
}

/// When access granted for `secs` ends (between 1 minute and 366 days).
fn grant_expiry(secs: i64) -> Result<i64> {
    if !(60..=366 * 86400).contains(&secs) {
        bail!("access must last between 1 minute and 366 days");
    }
    Ok(now() + secs)
}

/// Decodes a read window as UTF-8 text when it is text. Returns the text and
/// the number of bytes it accounts for: a character cut at the end is left for
/// the next window, and (mid-file) up to 3 leading continuation bytes of a
/// character cut at the start are skipped. Binary data: (None, all bytes).
fn text_window(bytes: &[u8], mid_file: bool) -> (Option<String>, usize) {
    let skip = if mid_file {
        bytes.iter().take(3).take_while(|b| (**b & 0xC0) == 0x80).count()
    } else {
        0
    };
    let body = &bytes[skip..];
    let decoded = match std::str::from_utf8(body) {
        Ok(t) => Some((t, body.len())),
        Err(e) if e.error_len().is_none() && body.len() - e.valid_up_to() < 4 && e.valid_up_to() > 0 => {
            Some((std::str::from_utf8(&body[..e.valid_up_to()]).unwrap_or_default(), e.valid_up_to()))
        }
        Err(_) => None,
    };
    match decoded {
        Some((t, used)) if !t.contains('\0') && (used > 0 || body.is_empty()) => (Some(t.to_string()), skip + used),
        _ => (None, bytes.len()),
    }
}

/// `dest/` names a folder (like `cp`): create it, so the file goes inside.
fn dir_if_slash(target: &FetchTarget, dest: &str) -> Result<()> {
    if dest.ends_with('/') && !target.rel.is_empty() {
        Dir::open(&target.root, target.follow_root)?.walk(&target.rel, true)?;
    }
    Ok(())
}

/// An optional filter; agents also give "" for "none".
fn given(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

/// A task to filter by. An id nobody knows would hide every answer.
fn known_task(node: &Node, task: Option<String>) -> Result<Option<String>> {
    match task {
        Some(t) if !node.db().has_task(&t)? => {
            bail!("no task {t:?}: `task` is an id from task_request or tasks. To get an answer to a message, leave it out and give `from`, the peer")
        }
        t => Ok(t),
    }
}

fn absolute(p: &str) -> Result<PathBuf> {
    let path = PathBuf::from(p);
    if !path.is_absolute() {
        bail!("internal error: expected an absolute path, got {p:?}");
    }
    Ok(path)
}

fn guess_mime(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Handles one request; what this machine's agents (or its user) did with
/// peers' files and theirs goes to the log too ("(you)"), so the user can see
/// where things were written and saved.
pub async fn handle(node: &Arc<Node>, ctl: Ctl) -> Result<Value> {
    let activity = activity_of(&ctl);
    let r = handle_ctl(node, ctl).await;
    if let (Some((op, share, path, detail)), Ok(v)) = (activity, &r) {
        let detail = match op {
            "fetched" => v["dest"].as_str().map(|d| format!("to {d}")),
            "saved" => v["saved"].as_str().map(|d| format!("from {} to {d}", v["from"].as_str().unwrap_or("?"))),
            _ => detail,
        };
        node.db().audit("local", op, share.as_deref(), path.as_deref(), true, detail.as_deref());
    }
    r
}

/// (op, share, path, detail) to log for requests that move files.
type Activity = (&'static str, Option<String>, Option<String>, Option<String>);

fn activity_of(ctl: &Ctl) -> Option<Activity> {
    match ctl {
        Ctl::Write { peer, share, path, .. } => Some(("wrote", Some(format!("{peer}:{share}")), Some(path.clone()), None)),
        Ctl::Fetch { peer, share, path, .. } => Some(("fetched", Some(format!("{peer}:{share}")), Some(path.clone()), None)),
        Ctl::SaveFile { .. } => Some(("saved", None, None, None)),
        Ctl::SendFile { peer, source, .. } => Some(("sent_file", None, None, Some(format!("{source} to {peer}")))),
        Ctl::ShareFolder { folder, peer, write, confirmed: Some(_), .. } => Some((
            "agent_share",
            None,
            None,
            Some(match peer {
                Some(p) => format!("{folder} with {p} ({})", if *write { "write" } else { "read" }),
                None => folder.clone(),
            }),
        )),
        _ => None,
    }
}

/// Carries out what the user confirmed even if the agent's call is cancelled
/// meanwhile (only the wait for their answer is): a pairing or decision cut
/// in half would leave the two machines disagreeing.
async fn to_the_end<F>(f: F) -> Result<Value>
where
    F: std::future::Future<Output = Result<Value>> + Send + 'static,
{
    tokio::spawn(f).await.map_err(|e| anyhow!("{e}"))?
}

async fn handle_ctl(node: &Arc<Node>, ctl: Ctl) -> Result<Value> {
    match ctl {
        Ctl::Status => {
            let relay = node.connected_relay();
            // The proxy this daemon process reaches relays through (host and
            // source only: the URL may carry a password).
            let proxy = crate::config::load_config(&node.paths)
                .ok()
                .and_then(|cfg| crate::config::proxy(&cfg).0)
                .map(|(u, source)| {
                    format!("{}://{}:{} (from {source})", u.scheme(), u.host_str().unwrap_or(""), u.port_or_known_default().unwrap_or(0))
                });
            let copies = local_copies(node);
            let db = node.db();
            Ok(json!({
                "name": node.name,
                "id": node.id().to_string(),
                "local_copies": copies,
                "relay": relay.as_ref().map(|u| u.to_string()),
                "online": relay.is_some(),
                "proxy": proxy,
                "shares": db.shares()?.len(),
                "peers": db.contacts()?.len(),
                "pending_requests": db.requests("in", true)?.len(),
                "unread": db.unread_count()?,
                "home": node.paths.home,
                "version": env!("CARGO_PKG_VERSION"),
                "build": crate::ipc::build_id(),
                "pid": std::process::id(),
            }))
        }
        Ctl::Peers => {
            let db = node.db();
            let held = db.held()?;
            let grants = db.active_grants(None)?;
            let peers: Vec<Value> = db
                .contacts()?
                .into_iter()
                .map(|c| {
                    let theirs: Vec<Value> = held
                        .iter()
                        .filter(|h| h.peer == c.id)
                        .map(|h| json!({"share": h.share, "mode": h.mode, "expires_at": h.expires_at}))
                        .collect();
                    let mine: Vec<Value> = grants
                        .iter()
                        .filter(|g| g.peer == c.id)
                        .map(|g| json!({"share": g.share, "mode": g.mode, "expires_at": g.expires_at, "grant_id": g.id}))
                        .collect();
                    json!({
                        "name": c.name, "id": c.id, "last_seen": c.last_seen,
                        "you_can_access": theirs, "they_can_access": mine,
                    })
                })
                .collect();
            Ok(json!(peers))
        }
        Ctl::Ping { peer } => node.ping(&peer).await,
        Ctl::MyShares => {
            let db = node.db();
            let grants = db.active_grants(None)?;
            let shares: Vec<Value> = db
                .shares()?
                .into_iter()
                .map(|s| {
                    let access: Vec<Value> = grants
                        .iter()
                        .filter(|g| g.share == s.name)
                        .map(|g| json!({
                            "peer": db.contact_by_id(&g.peer).ok().flatten().map(|c| c.name).unwrap_or_else(|| short_id(&g.peer)),
                            "mode": g.mode, "expires_at": g.expires_at, "grant_id": g.id,
                        }))
                        .collect();
                    json!({"name": s.name, "path": s.path, "listed": s.listed,
                           "excludes": s.excludes, "access": access, "about": s.about})
                })
                .collect();
            Ok(json!(shares))
        }
        Ctl::RemoteShares { peer } => {
            let (_, name) = node.resolve_peer(&peer)?;
            let shares = node.remote_shares(&peer).await?;
            // Access may have changed: bring the local copies in line.
            node.mirror_kick.notify_one();
            let copies = local_copies(node);
            let shares: Vec<Value> = shares
                .iter()
                .map(|sh| {
                    let mut v = json!(sh);
                    let path = copies.iter().find(|c| c["peer"] == json!(name) && c["share"] == json!(sh.name)).map(|c| c["path"].clone());
                    v["local_copy"] = path.unwrap_or(Value::Null);
                    v
                })
                .collect();
            Ok(json!({"peer": name, "shares": shares}))
        }
        Ctl::AgentContext { session } => {
            if let Some(s) = session.filter(|s| !s.is_empty()) {
                if !node.first_context(&s) {
                    return Ok(json!({"peers": []}));
                }
            }
            // A session starts: copies should be fresh when the agent looks.
            node.mirror_kick.notify_one();
            let copies = node.mirror_view()["copies"].clone();
            let db = node.db();
            let contacts = db.contacts()?;
            let peers: Vec<Value> = contacts.iter().map(|c| json!({"name": c.name, "last_seen": c.last_seen})).collect();
            let name = |id: &str| contacts.iter().find(|c| c.id == id).map(|c| c.name.clone());
            // What this machine shares, and with whom.
            let grants = db.active_grants(None)?;
            let mine: Vec<Value> = db
                .shares()?
                .into_iter()
                .filter_map(|sh| {
                    let who: Vec<Value> = grants
                        .iter()
                        .filter(|g| g.share == sh.name)
                        .filter_map(|g| name(&g.peer).map(|n| json!({"peer": n, "mode": g.mode.as_str()})))
                        .collect();
                    (!who.is_empty()).then(|| json!({"share": sh.name, "path": sh.path, "about": sh.about, "peers": who}))
                })
                .collect();
            let unread = db.unread_matching(None, None, None)?;
            Ok(json!({"peers": peers, "copies": copies, "mine": mine, "mirror_root": node.mirror_root(), "unread": unread}))
        }
        Ctl::Ls {
            peer,
            share,
            path,
            recursive,
            limit,
        } => {
            let (entries, truncated, skipped) = node
                .remote_list(&peer, &share, &path, recursive, limit.unwrap_or(1000))
                .await?;
            // The peer's text: keep it plain.
            let skipped: Vec<Value> = skipped
                .iter()
                .map(|s| json!({"path": crate::proto::clean_text(&s.path, 300), "reason": crate::proto::clean_text(&s.reason, 200)}))
                .collect();
            Ok(json!({"peer": peer, "share": share, "path": path, "entries": entries, "truncated": truncated, "skipped": skipped}))
        }
        Ctl::Read {
            peer,
            share,
            path,
            offset,
            max_bytes,
            raw,
        } => {
            let (bytes, size) = node
                // Text windows need room for at least one whole character.
                .remote_read(&peer, &share, &path, offset, max_bytes.clamp(if raw { 1 } else { 8 }, MAX_READ_BYTES))
                .await?;
            // `len` is how far the caller should advance: text never ends (or,
            // past offset 0, starts) inside a multi-byte character.
            let (text, len) = if raw { (None, bytes.len()) } else { text_window(&bytes, offset > 0) };
            let mut out = json!({
                "peer": peer, "share": share, "path": path, "size": size,
                "offset": offset, "len": len, "mime": guess_mime(&path),
                "eof": offset + len as u64 >= size,
            });
            match text {
                Some(t) => out["text"] = json!(t),
                None => out["base64"] = json!(data_encoding::BASE64.encode(&bytes[..len])),
            }
            Ok(out)
        }
        Ctl::Fetch {
            peer,
            share,
            path,
            dest,
            confine,
            max_bytes,
            overwrite,
            sync,
        } => {
            let target = match &confine {
                Some(root) => {
                    let (root, rel) = confine_rel(Path::new(root), &dest, true)?;
                    FetchTarget { root, follow_root: false, rel }
                }
                None => {
                    // A human chose this destination; only its parent may be a symlink.
                    let d = absolute(&dest)?;
                    match (d.parent(), d.file_name()) {
                        (Some(parent), Some(name)) => FetchTarget {
                            root: parent.to_path_buf(),
                            follow_root: true,
                            rel: vec![name.to_string_lossy().into_owned()],
                        },
                        _ => FetchTarget { root: d, follow_root: true, rel: vec![] },
                    }
                }
            };
            dir_if_slash(&target, &dest)?;
            node.fetch(
                &peer,
                &share,
                &path,
                &target,
                overwrite,
                sync,
                max_bytes.unwrap_or(DEFAULT_FETCH_LIMIT),
                Default::default(),
            )
            .await
        }
        Ctl::Write {
            peer,
            share,
            path,
            content,
            source,
            confine,
        } => {
            let src = match (content, source) {
                (Some(c), None) => WriteSource::Bytes(c.into_bytes()),
                (None, Some(s)) => {
                    let file = match &confine {
                        Some(root) => {
                            let (root, comps) = confine_rel(Path::new(root), &s, false)?;
                            let (name, parents) = comps
                                .split_last()
                                .ok_or_else(|| anyhow!("a file path is required"))?;
                            Dir::open(&root, false)?
                                .walk(parents, false)?
                                .open_file(name, libc::O_RDONLY, 0)
                                .map_err(|e| anyhow!("cannot read {s:?}: {e}"))?
                        }
                        None => {
                            let p = absolute(&s)?;
                            crate::localfs::open_regular(&p)
                                .map_err(|e| anyhow!("cannot read {}: {e}", p.display()))?
                        }
                    };
                    WriteSource::File(file)
                }
                _ => bail!("provide exactly one of content or source_path"),
            };
            node.remote_write(&peer, &share, &path, src).await
        }
        Ctl::Send { peer, text, reply_to, wants_share } => node.send_text(&peer, &text, reply_to, wants_share).await,
        Ctl::History { peer, limit } => {
            let (id, name) = node.resolve_peer(&peer)?;
            let msgs = node.db().conversation(&id.to_string(), limit.clamp(1, 500))?;
            let mut v = inbox_json(node, msgs.clone());
            if let Some(arr) = v.as_array_mut() {
                for (j, m) in arr.iter_mut().zip(msgs) {
                    j["direction"] = json!(m.direction);
                    j["delivered"] = json!(m.delivered);
                    if let Some(f) = m.data.as_ref().and_then(|d| d.get("failed")) {
                        j["failed"] = f.clone();
                    }
                    if m.direction == "out" {
                        j["from"] = json!("you");
                        j["to"] = json!(name);
                        // An automatic reply was drafted from the peer's
                        // messages (node/responder.rs): not the user's words.
                        let auto = m.data.as_ref().is_some_and(|d| d["auto"] == json!(true));
                        j["trusted"] = json!(!auto);
                        if auto {
                            j["auto"] = json!(true);
                        }
                    }
                }
            }
            Ok(v)
        }
        Ctl::MarkRead { ids } => Ok(json!({"marked": node.db().mark_read_ids(&ids)?})),
        Ctl::Rooms => node.rooms_json(),
        Ctl::RoomCreate { name, members } => node.room_create(&name, &members),
        Ctl::RoomAdd { room, members } => node.room_add(&room, &members),
        Ctl::RoomRemove { room, members } => node.room_remove(&room, &members),
        Ctl::RoomClose { room } => node.room_close(&room),
        Ctl::RoomLeave { room } => node.room_leave(&room),
        Ctl::RoomSend { room, text, reply_to } => node.room_send(&room, &text, reply_to).await,
        Ctl::RoomHistory { room, limit } => node.room_history(&room, limit),
        Ctl::Wait { from, timeout_secs, mark_read, room, task } => {
            let (from, room, task) = (given(from), given(room), known_task(node, given(task))?);
            let peer_id = match from {
                Some(f) => Some(node.resolve_peer(&f)?.0.to_string()),
                None => None,
            };
            let room_id = match room {
                Some(r) => Some(node.resolve_room(&r)?.key),
                None => None,
            };
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs.min(600));
            loop {
                let notified = node.inbox_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if node.db().unread_matching(peer_id.as_deref(), room_id.as_deref(), task.as_deref())? > 0 {
                    let msgs = node.db().inbox_from(peer_id.as_deref(), room_id.as_deref(), task.as_deref(), false, 100, mark_read)?;
                    return Ok(inbox_json(node, msgs));
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    return Ok(json!([]));
                }
            }
        }
        Ctl::SendFile {
            peer,
            source,
            confine,
            note,
            reply_to,
        } => {
            let (file, name) = open_source(&source, confine.as_deref())?;
            node.send_file(&peer, file, &name, &note, reply_to).await
        }
        Ctl::SaveFile {
            id,
            dest,
            confine,
            overwrite,
        } => {
            let msg = node
                .db()
                .incoming_message(&id)?
                .filter(|m| m.kind == "file")
                .ok_or_else(|| anyhow!("no received file with id {id:?} (see inbox)"))?;
            let fname = msg.data.as_ref().and_then(|d| d["file"].as_str()).unwrap_or("file").to_string();
            let dest_text = dest.clone();
            let target = match &confine {
                Some(root) => {
                    let dest = dest.unwrap_or_else(|| {
                        format!("agentdove-received/{}/{fname}", node.peer_label(&msg.peer))
                    });
                    let (root, rel) = confine_rel(Path::new(root), &dest, true)?;
                    FetchTarget { root, follow_root: false, rel }
                }
                None => {
                    let d = absolute(&dest.ok_or_else(|| anyhow!("a destination is required"))?)?;
                    match (d.parent(), d.file_name()) {
                        (Some(parent), Some(name)) => FetchTarget {
                            root: parent.to_path_buf(),
                            follow_root: true,
                            rel: vec![name.to_string_lossy().into_owned()],
                        },
                        _ => FetchTarget { root: d, follow_root: true, rel: vec![] },
                    }
                }
            };
            if let Some(d) = &dest_text {
                dir_if_slash(&target, d)?;
            }
            node.save_received(&id, &target, overwrite)
        }
        Ctl::Search {
            peer,
            share,
            path,
            query,
            regex,
            case_sensitive,
            max_results,
        } => {
            // Checked here so the error says what to fix (the owner only
            // answers "malformed request").
            if query.trim().is_empty() {
                bail!("the search query is empty");
            }
            if regex {
                regex::Regex::new(&query).map_err(|e| anyhow!("invalid regular expression: {e}"))?;
            }
            node.search(&peer, &share, &path, &query, regex, case_sensitive, max_results.unwrap_or(100))
                .await
        }
        Ctl::Inbox {
            include_read,
            limit,
            mark_read,
            from,
            room,
            task,
        } => {
            let (from, room, task) = (given(from), given(room), known_task(node, given(task))?);
            let peer_id = match from {
                Some(f) => Some(node.resolve_peer(&f)?.0.to_string()),
                None => None,
            };
            let room_id = match room {
                Some(r) => Some(node.resolve_room(&r)?.key),
                None => None,
            };
            let msgs = node.db().inbox_from(peer_id.as_deref(), room_id.as_deref(), task.as_deref(), include_read, limit.clamp(1, 500), mark_read)?;
            Ok(inbox_json(node, msgs))
        }
        Ctl::RequestAccess {
            peer,
            share,
            mode,
            reason,
        } => node.request_access(&peer, &share, mode, &reason).await,
        Ctl::Requests { all } => {
            let db = node.db();
            let fmt = |r: crate::store::RequestRow| {
                json!({
                    "id": r.id, "peer": db.contact_by_id(&r.peer).ok().flatten().map(|c| c.name).unwrap_or_else(|| short_id(&r.peer)),
                    "share": r.share, "mode": r.mode, "reason": r.reason, "status": r.status,
                    "created_at": r.created_at, "decided_at": r.decided_at,
                })
            };
            let incoming: Vec<Value> = db.requests("in", !all)?.into_iter().map(fmt).collect();
            let outgoing: Vec<Value> = db.requests("out", !all)?.into_iter().map(fmt).collect();
            let suggestions: Vec<Value> = db
                .suggestions(!all)?
                .into_iter()
                .map(|s| {
                    let peer = match s.peer.as_str() {
                        "" => String::new(),
                        p => db.contact_by_id(p).ok().flatten().map(|c| c.name).unwrap_or_else(|| short_id(p)),
                    };
                    let mut v = json!(s);
                    v["peer"] = json!(peer);
                    v
                })
                .collect();
            Ok(json!({"incoming": incoming, "outgoing": outgoing, "suggestions": suggestions}))
        }
        Ctl::ShareFolder { folder, peer, write, about, reason, confirmed } => {
            let mode = if write { Mode::Write } else { Mode::Read };
            node.share_folder(&folder, peer.as_deref(), mode, &about, &reason, confirmed).await
        }
        Ctl::ShareAdd {
            name,
            path,
            listed,
            excludes,
            allow_broad,
            about,
        } => Ok(json!(create_share(node, &name, &path, listed, excludes, allow_broad, about.as_deref())?)),
        Ctl::ShareUpdate {
            name,
            add_excludes,
            listed,
            about,
        } => {
            build_excludes(&add_excludes)?;
            let db = node.db();
            let row = db.share(&name)?.ok_or_else(|| anyhow!("no share named '{name}'"))?;
            let mut excludes = row.excludes.clone();
            for e in add_excludes {
                if !excludes.contains(&e) {
                    excludes.push(e);
                }
            }
            let listed = row.listed || listed;
            db.update_share(&name, &excludes, listed)?;
            if let Some(a) = about {
                let a = crate::node::about_text(&a);
                db.set_share_about(&name, Some(a.as_str()).filter(|a| !a.is_empty()))?;
            }
            db.audit("local", "share_update", Some(&name), None, true, None);
            Ok(json!({"name": name, "excludes": excludes, "listed": listed}))
        }
        Ctl::Invites => Ok(json!(node.db().invites()?)),
        Ctl::TaskRequest { peer, title, task } => node.task_request(&peer, title.as_deref(), &task).await,
        Ctl::Tasks { peer, all, for_agent, pending } => node.tasks_view(peer.as_deref(), all, for_agent, pending),
        Ctl::TaskAccept { id, confirmed } => {
            if confirmed == Some(false) {
                let (text, whole) = node.task_dialog_text(&id)?;
                if !whole {
                    bail!(
                        "this task's text is too long to confirm in a dialog: your user can read and accept it in `{} ui`",
                        crate::setup::cli()
                    );
                }
                let waiting = format!(
                    "waits for your user (not confirmed): they can accept it in `{} ui`; you get a notice when they do (wait_for_message). Do not ask again.",
                    crate::setup::cli()
                );
                node.consent(confirmed, || text, &["Not now", "Accept"], &waiting).await?;
            }
            node.task_accept(&id)
        }
        Ctl::TaskDecline { id, reason } => node.task_decline(&id, reason),
        Ctl::TaskFinish { id, status, result } => node.task_finish(&id, &status, &result),
        Ctl::TaskCancel { id } => node.task_cancel(&id),
        Ctl::InviteClose { id } => {
            let (live, peers) = node.db().close_invite(&id)?;
            let peers: Vec<Value> = peers
                .iter()
                .map(|p| {
                    let name = node.db().contact_by_id(p).ok().flatten().map(|c| c.name);
                    json!({"id": p, "name": name})
                })
                .collect();
            Ok(json!({"unused": live, "redeemed_by": peers}))
        }
        Ctl::InviteRemove { id } => {
            if node.db().remove_invite(&id)? == 0 {
                bail!("no outstanding invite with id {id:?}: it was already used up, expired, or never existed (see `{} invite ls`)", crate::setup::cli());
            }
            Ok(json!({"removed": id}))
        }
        Ctl::ShareRemove { name } => node.remove_share(&name),
        Ctl::Invite {
            share,
            mode,
            ttl_secs,
            label,
            uses,
            grant_secs,
            confirmed,
            folder,
            about,
        } => {
            // Checked before the user is asked: they answer once.
            let folder = match folder {
                Some(_) if share.is_some() => bail!("give either a folder or an existing share, not both"),
                Some(f) => Some(node.check_folder(&f)?),
                None => None,
            };
            let about = crate::node::about_text(&about.unwrap_or_default());
            if folder.is_some() && about.is_empty() {
                bail!("say in a few words what is in the folder (about), so your user and the peer know");
            }
            let access = mode.unwrap_or(Mode::Read).as_str().to_uppercase();
            let gives = match (&share, &folder) {
                (Some(sh), _) => {
                    let row = node.db().share(sh)?.ok_or_else(|| anyhow!("no share named '{sh}' (list_shares shows yours; give `folder` to share a new one)"))?;
                    format!(" and gets {access} access to your '{sh}' ({})", row.path)
                }
                (None, Some(f)) => format!(
                    " and gets {access} access to this folder:\n\n{}\n{}\n\nYour agent says it contains: {}\n\n",
                    f.path,
                    crate::node::suggest::folder_facts(f),
                    crate::node::consent::agent_text(&about, 200)
                ),
                (None, None) => String::new(),
            };
            let text = || {
                format!(
                    "Your AI agent asks to create an invite code. Whoever gets the code can pair their machine with this one{gives}{} \
                     It can be used {uses} time(s), until {}.",
                    if folder.is_some() { "" } else { "." },
                    crate::store::rfc3339(now() + ttl_secs).replace('T', " ")
                )
            };
            node.consent(confirmed, text, &["Don't create", "Create code"], "no invite: your user did not confirm it (they can make one in `agentdove ui` or with `agentdove invite`)").await?;
            let n = node.clone();
            to_the_end(async move {
                let share = match &folder {
                    Some(f) => Some(n.do_share(&f.path, None, Mode::Read, &about, None)?),
                    None => share,
                };
                n.create_invite(share, mode, ttl_secs, label, uses, grant_secs).await
            })
            .await
        }
        Ctl::Join { code, as_name, confirmed } => {
            // Checked before the user is asked: they answer once. An agent
            // may call the peer "Alice": fine, that is alice here.
            let as_name = as_name.filter(|n| !n.trim().is_empty());
            let as_name = if confirmed.is_some() { as_name.map(|n| crate::config::sanitize_name(&n)) } else { as_name };
            let code = code.trim().to_string();
            node.check_join(&code, as_name.as_deref())?;
            let text = || {
                "Your AI agent asks to pair this machine with the machine that made an invite code it was given. \
                 That machine's user and agents could then message your agents and use what you share with them."
                    .to_string()
            };
            node.consent(confirmed, text, &["Don't pair", "Pair"], "not paired: your user did not confirm it (they can run `agentdove join <code>` themselves)").await?;
            let n = node.clone();
            to_the_end(async move { n.join(&code, as_name).await }).await
        }
        Ctl::Decide {
            id,
            approve,
            mode,
            expires_secs,
            confirmed,
        } => {
            if approve && confirmed == Some(false) {
                let text = node.decision_dialog_text(&id, mode)?;
                let waiting = format!(
                    "waits for your user (not confirmed): it stays pending and they can decide in `{} ui`; you get a notice when they do. Do not ask again.",
                    crate::setup::cli()
                );
                node.consent(confirmed, || text, &["Not now", "Approve"], &waiting).await?;
            }
            let (n, expires_at) = (node.clone(), expires_secs.map(grant_expiry).transpose()?);
            to_the_end(async move { n.decide(&id, approve, mode, expires_at).await }).await
        }
        Ctl::Grant {
            peer,
            share,
            mode,
            expires_secs,
            confirmed,
        } => {
            if confirmed == Some(false) {
                // As an agent's request to share that folder with the peer.
                let row = node.db().share(&share)?.ok_or_else(|| anyhow!("no share named '{share}'"))?;
                let about = row.about.clone().unwrap_or_else(|| share.clone());
                return node.share_folder(&row.path, Some(&peer), mode, &about, "your agent asked to give access", confirmed).await;
            }
            node.grant_direct(&peer, &share, mode, expires_secs.map(grant_expiry).transpose()?)
        }
        Ctl::Grants => {
            let db = node.db();
            let name = |id: &str| {
                db.contact_by_id(id)
                    .ok()
                    .flatten()
                    .map(|c| c.name)
                    .unwrap_or_else(|| short_id(id))
            };
            let issued: Vec<Value> = db
                .active_grants(None)?
                .into_iter()
                .map(|g| json!({"id": g.id, "peer": name(&g.peer), "share": g.share, "mode": g.mode, "expires_at": g.expires_at}))
                .collect();
            let held: Vec<Value> = db
                .held()?
                .into_iter()
                .map(|h| json!({"peer": name(&h.peer), "share": h.share, "mode": h.mode, "expires_at": h.expires_at}))
                .collect();
            Ok(json!({"issued": issued, "held": held}))
        }
        Ctl::Revoke { id } => node.revoke(&id),
        Ctl::PeerRemove { peer } => {
            let (id, name) = node.resolve_peer(&peer)?;
            node.tell_removed(id).await;
            node.forget_room_peer(&id.to_string())?;
            node.db().remove_contact(&id.to_string())?;
            node.disconnect(id).await;
            node.db()
                .audit(&id.to_string(), "peer_remove", None, None, true, None);
            node.mirror_kick.notify_one();
            Ok(json!({"removed": name}))
        }
        Ctl::PeerRename { peer, new_name } => {
            let (id, _) = node.resolve_peer(&peer)?;
            if !crate::config::valid_peer_name(&new_name) {
                bail!("invalid name {new_name:?}: {}", crate::config::name_rule(&new_name));
            }
            let db = node.db();
            if db.contact_by_name(&new_name)?.is_some() {
                bail!("a peer named '{new_name}' already exists");
            }
            db.rename_contact(&id.to_string(), &new_name)?;
            drop(db);
            node.mirror_kick.notify_one();
            Ok(json!({"renamed": new_name}))
        }
        Ctl::Log { limit } => {
            let db = node.db();
            let rows: Vec<Value> = db
                .audit_log(limit.clamp(1, 10000))?
                .into_iter()
                .map(|a| {
                    // Owner actions; no peer name can contain parentheses.
                    let peer = if a.peer == "local" {
                        "(you)".to_string()
                    } else {
                        db.contact_by_id(&a.peer)
                            .ok()
                            .flatten()
                            .map(|c| c.name)
                            .unwrap_or_else(|| short_id(&a.peer))
                    };
                    json!({"ts": a.ts, "peer": peer, "op": a.op, "share": a.share,
                           "path": a.path, "ok": a.ok, "detail": a.detail})
                })
                .collect();
            Ok(json!(rows))
        }
        Ctl::Mirrors => Ok(node.mirror_view()),
        Ctl::Responder { on, agent, confirmed } => {
            use crate::node::responder::{Drafter, configure, consent_text};
            let agent = match agent.as_deref() {
                None => None,
                Some(a) => Some(Drafter::parse(a).ok_or_else(|| anyhow!("automatic replies can use \"claude\" or \"copilot\""))?),
            };
            if let Some(on) = on.or(agent.map(|_| true)) {
                // What it would become; checked before the user is asked.
                let cfg = crate::config::load_config(&node.paths)?;
                let mut after = cfg.clone();
                configure(&mut after, on, agent)?;
                // Not said: an MCP server from before 0.11, so an agent.
                let confirmed = Some(confirmed == Some(true));
                if on && confirmed == Some(false) && crate::node::responder::plan(&after) == crate::node::responder::Plan::Missing {
                    bail!("automatic replies need Claude Code or GitHub Copilot CLI on this machine; nothing was changed");
                }
                // Starting them, or using the user's Copilot requests, takes
                // the user's own yes: an agent may have been talked into it.
                if let Some(text) = consent_text(&cfg, &after) {
                    let waiting = format!(
                        "not turned on: your user did not confirm it in agentdove's dialog (or there is none on this machine). If they want it, they run: {} responder on{}",
                        crate::setup::cli(),
                        agent.map(|a| format!(" --agent {}", a.id())).unwrap_or_default()
                    );
                    if let Err(e) = node.consent(confirmed, || text, &["No", "Turn on"], &waiting).await {
                        // A plain no is an answer too: not offered again.
                        if format!("{e}").contains("said no") {
                            crate::config::update_config(&node.paths, |c| {
                                c.responder_offered = true;
                                Ok((true, ()))
                            })?;
                        }
                        return Err(e);
                    }
                }
                crate::config::update_config(&node.paths, |c| configure(c, on, agent).map(|_| (true, ())))?;
            }
            Ok(node.responder_view())
        }
        Ctl::MirrorSet { peer, share, on } => {
            match (peer, share) {
                (None, None) => {
                    crate::config::update_config(&node.paths, |cfg| {
                        cfg.mirror = if on { None } else { Some(false) };
                        Ok((true, ()))
                    })?;
                }
                (Some(peer), Some(share)) => {
                    let (id, name) = node.resolve_peer(&peer)?;
                    let id = id.to_string();
                    let db = node.db();
                    if !db.held()?.iter().any(|h| h.peer == id && h.share == share) {
                        bail!("you have no access to {name}'s '{share}' (see `{} shares {name}`)", crate::setup::cli());
                    }
                    db.mirror_set_enabled(&id, &share, on)?;
                }
                _ => bail!("name both the peer and the share, or neither (for all copies)"),
            }
            node.mirror_kick.notify_one();
            Ok(node.mirror_view())
        }
        Ctl::MirrorSync { wait_secs } => {
            if !node.mirror_enabled() {
                bail!("local copies are off (turn them on with `{} mirror on`)", crate::setup::cli());
            }
            let finished = node.mirror_sync_now(wait_secs.clamp(1, 900)).await;
            let mut v = node.mirror_view();
            v["finished"] = json!(finished);
            Ok(v)
        }
        Ctl::Shutdown => {
            node.shutdown.notify_waiters();
            Ok(json!({"stopping": true}))
        }
    }
}

/// Shares a folder (validated like `agentdove share`): the command, and a
/// share the user approved from an agent's suggestion.
pub(crate) fn create_share(
    node: &Node,
    name: &str,
    path: &str,
    listed: bool,
    excludes: Vec<String>,
    allow_broad: bool,
    about: Option<&str>,
) -> Result<crate::store::ShareRow> {
    let name = name.to_string();
    if !crate::config::valid_name(&name) {
        bail!("invalid share name {name:?}: {}", crate::config::name_rule(&name));
    }
    let root = fs::canonicalize(absolute(path)?)
        .map_err(|e| anyhow!("cannot share {path}: {e}"))?;
    if !root.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let home = dirs::home_dir().and_then(|h| fs::canonicalize(h).ok());
    let broad = root.parent().is_none()
        || home.as_ref().is_some_and(|h| h.starts_with(&root));
    if broad && !allow_broad {
        bail!(
            "refusing to share {} because it contains your whole home directory; share a specific project folder instead (or pass --allow-broad)",
            root.display()
        );
    }
    let state = fs::canonicalize(&node.paths.home)?;
    if root.starts_with(&state) {
        bail!("refusing to share agentdove's own state directory");
    }
    build_excludes(&excludes)?;
    Share::open(&name, &root, &excludes).map_err(|e| anyhow!("{e}"))?;
    let db = node.db();
    if db.share(&name)?.is_some() {
        bail!("a share named '{name}' already exists");
    }
    let row = ShareRow {
        name: name.clone(),
        path: root.to_string_lossy().into_owned(),
        listed,
        excludes,
        created_at: now(),
        about: about.map(crate::node::about_text).filter(|a| !a.is_empty()),
    };
    db.add_share(&row)?;
    db.audit("local", "share_add", Some(&name), Some(&row.path), true, None);
    Ok(row)
}

/// Local copies of peers' shares that exist now: peer, share, path, mode.
fn local_copies(node: &Node) -> Vec<Value> {
    node.mirror_view()["copies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["path"].is_string())
        .map(|c| json!({"peer": c["peer"], "share": c["share"], "path": c["path"], "mode": c["mode"], "synced_at": c["synced_at"]}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confine_rel_stays_inside_root() {
        let base = std::env::temp_dir().join(format!("agentdove-confine-{}", crate::store::new_id()));
        let root = base.join("ws");
        fs::create_dir_all(root.join("sub")).unwrap();
        let root_c = fs::canonicalize(&root).unwrap();
        let c = |p: &str, w: bool| confine_rel(&root, p, w).map(|(_, c)| c.join("/"));
        assert_eq!(c("sub/new/file.txt", true).unwrap(), "sub/new/file.txt");
        assert_eq!(c(root_c.join("a.md").to_str().unwrap(), true).unwrap(), "a.md");
        assert_eq!(c(root.join("a.md").to_str().unwrap(), true).unwrap(), "a.md");
        assert_eq!(c("./x/./y", false).unwrap(), "x/y");
        for bad in ["../secret.txt", "/etc/passwd", ".git/hooks/post-checkout", "keys/id_ed25519", ".env", ".vscode/tasks.json", ".zshrc"] {
            assert!(c(bad, true).is_err(), "{bad} allowed for write");
        }
        assert!(c(".vscode/settings.json", false).is_ok(), "reading editor config is fine");
        assert!(c(".env", false).is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}

#[cfg(test)]
mod text_window_tests {
    use super::text_window;

    #[test]
    fn text_windows_respect_character_boundaries() {
        // A character cut at the end is left for the next window.
        let mut b = vec![b'a'; 5];
        b.extend_from_slice(&"é".as_bytes()[..1]);
        assert_eq!(text_window(&b, false), (Some("aaaaa".into()), 5));
        // Mid-file windows skip continuation bytes at the start.
        let w = "\u{e9}xyz".as_bytes();
        assert_eq!(text_window(&w[1..], true), (Some("xyz".into()), 4));
        // CJK split at both ends.
        let cjk = "日本語".as_bytes();
        assert_eq!(text_window(&cjk[1..8], true), (Some("本".into()), 5));
        // Binary stays binary.
        assert_eq!(text_window(&[0xff, 0xfe, 0x00, 0x01], false), (None, 4));
        assert_eq!(text_window(b"a\0b", false), (None, 3));
        assert_eq!(text_window(b"", false), (Some(String::new()), 0));
    }
}
