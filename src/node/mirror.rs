//! Local copies of peers' shares (0.9): every share this machine may read is
//! kept as a read-only folder under `<home>/mirror/<peer>/<share>`, so agents
//! use a peer's files with their usual tools, like local ones.
//!
//! - A pass runs every INTERVAL and when kicked (access granted, an agent
//!   session starting, `agentdove mirror sync`). For each readable share of a
//!   reachable peer it asks for the share's stamp (0.9+ owners; not logged
//!   there); only when that changed does it list and download (logged on the
//!   owner's side like any read). Older owners are listed every OLD_PEER_EVERY.
//! - Downloads reuse `fetch` in sync mode (validated names, never through
//!   symlinks, resumable). Files are made read-only. Files the owner no longer
//!   has are deleted, but only after a complete listing and never below
//!   folders the owner could not list.
//! - A copy is deleted when access ends (revoked, expired, peer removed, share
//!   gone) and when the user turns it, or all copies, off.
//! - Limits: MAX_SHARE_BYTES per share, MAX_TOTAL_BYTES in all; files above
//!   MAX_FILE_BYTES are left out (agents can still fetch them).
//!
//! Locking: `self.db()` is a non-reentrant mutex; see rooms.rs.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use tracing::{info, warn};

use super::{FetchOpts, FetchTarget, Node, local_name_key};
use crate::{
    localfs::{Dir, Kind},
    proto::{Entry, MAX_LIST_ENTRIES, Req, Resp, Skip, clean_text, listing_stamp},
    store::{MirrorRow, now},
};

const INTERVAL: Duration = Duration::from_secs(120);
/// Owners before 0.9 cannot say whether anything changed: list them this often.
const OLD_PEER_EVERY: i64 = 600;
/// How long an owner that did not answer a stamp request is treated as one
/// from before 0.9.
const NO_STAMP_FOR: i64 = 3600;
/// A copy that left something out (too big, no space) is retried this often.
const INCOMPLETE_EVERY: i64 = 1800;
pub const MAX_SHARE_BYTES: u64 = 1 << 30;
pub const MAX_TOTAL_BYTES: u64 = 5 << 30;
pub const MAX_FILE_BYTES: u64 = 50 << 20;

/// Refusals meaning this machine may no longer read the share.
const NO_ACCESS: [&str; 5] = ["(not_paired)", "(forbidden)", "(expired)", "(revoked)", "(not_found)"];

fn partial_of(name: &str) -> Option<&str> {
    name.strip_suffix(".agentdove-partial.json").or_else(|| name.strip_suffix(".agentdove-partial"))
}

fn is_ours(name: &str) -> bool {
    name.starts_with(".agentdove-") || partial_of(name).is_some()
}

impl Node {
    pub fn mirror_root(&self) -> PathBuf {
        self.paths.home.join("mirror")
    }

    /// Whether copies are kept at all (`agentdove mirror off` turns them off).
    pub fn mirror_enabled(&self) -> bool {
        !crate::config::env_flag("AGENTDOVE_NO_MIRROR")
            && crate::config::load_config(&self.paths).map(|c| c.mirror != Some(false)).unwrap_or(true)
    }

    pub async fn mirror_loop(self: Arc<Self>) {
        // Give the endpoint a moment to come online.
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            self.mirror_running.store(true, std::sync::atomic::Ordering::SeqCst);
            self.mirror_pass().await;
            self.mirror_running.store(false, std::sync::atomic::Ordering::SeqCst);
            self.mirror_done.send_modify(|n| *n += 1);
            tokio::select! {
                _ = tokio::time::sleep(INTERVAL) => {}
                _ = self.mirror_kick.notified() => {}
            }
        }
    }

    /// Runs a pass now and waits for it (at most `secs`).
    pub async fn mirror_sync_now(&self, secs: u64) -> bool {
        let mut rx = self.mirror_done.subscribe();
        let start = *rx.borrow_and_update();
        // A pass already running started before this request: wait for the next.
        let running = self.mirror_running.load(std::sync::atomic::Ordering::SeqCst);
        self.mirror_kick.notify_one();
        let want = start + 1 + running as u64;
        tokio::time::timeout(Duration::from_secs(secs), async {
            while *rx.borrow_and_update() < want {
                if rx.changed().await.is_err() {
                    return;
                }
            }
        })
        .await
        .is_ok()
    }

    async fn mirror_pass(&self) {
        let root = self.mirror_root();
        let enabled = self.mirror_enabled();
        let (held, contacts, rows) = {
            let db = self.db();
            (db.held().unwrap_or_default(), db.contacts().unwrap_or_default(), db.mirrors().unwrap_or_default())
        };
        let names: HashMap<String, String> = contacts.into_iter().map(|c| (c.id, c.name)).collect();
        let off: HashSet<(&str, &str)> = rows.iter().filter(|r| !r.enabled).map(|r| (r.peer.as_str(), r.share.as_str())).collect();
        let wanted: Vec<(String, String, String)> = if enabled {
            held.iter()
                .filter(|h| !off.contains(&(h.peer.as_str(), h.share.as_str())))
                .filter_map(|h| names.get(&h.peer).map(|n| (h.peer.clone(), n.clone(), h.share.clone())))
                .collect()
        } else {
            Vec::new()
        };
        let keep: HashSet<(String, String)> = wanted.iter().map(|(_, n, s)| (n.clone(), s.clone())).collect();
        // Copies that must go: access ended, turned off, the peer renamed.
        for r in rows.iter().filter(|r| !r.dir.is_empty() && !keep.contains(&(r.dir.clone(), r.share.clone()))) {
            self.mirror_delete(&root, &r.dir, &r.share);
            let _ = self.db().mirror_forget(&r.peer, &r.share);
        }
        // Folders nothing accounts for (left by a crash or an older run).
        if let Ok(top) = Dir::open(&root, false) {
            for peer_dir in top.names().unwrap_or_default() {
                let Ok(pd) = top.sub(&peer_dir, false) else {
                    let _ = top.remove_tree(&peer_dir);
                    continue;
                };
                for share in pd.names().unwrap_or_default() {
                    if !keep.contains(&(peer_dir.clone(), share.clone())) {
                        let _ = pd.remove_tree(&share);
                    }
                }
                if pd.names().is_ok_and(|n| n.is_empty()) {
                    let _ = top.remove_dir(&peer_dir);
                }
            }
        }
        if wanted.is_empty() {
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&root).and_then(|_| {
            std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        }) {
            warn!("cannot create {}: {e}", root.display());
            return;
        }
        let rows: HashMap<(String, String), MirrorRow> =
            rows.into_iter().map(|r| ((r.peer.clone(), r.share.clone()), r)).collect();
        let mut versions: HashMap<String, Option<String>> = HashMap::new();
        for (peer, name, share) in wanted {
            if !self.mirror_enabled() {
                break;
            }
            let row = rows.get(&(peer.clone(), share.clone())).cloned().unwrap_or_else(|| MirrorRow {
                peer: peer.clone(),
                share: share.clone(),
                enabled: true,
                ..Default::default()
            });
            if !versions.contains_key(&peer) {
                let v = self.peer_version(&peer).await;
                versions.insert(peer.clone(), v);
            }
            // Unreachable now: the copy stays as it is.
            if versions[&peer].is_none() {
                continue;
            }
            *self.mirror_busy.lock().unwrap_or_else(|p| p.into_inner()) = Some((peer.clone(), share.clone()));
            let r = self.mirror_share(&root, row, &name).await;
            *self.mirror_busy.lock().unwrap_or_else(|p| p.into_inner()) = None;
            if let Err(e) = r {
                warn!("copy of {name}'s '{share}': {e:#}");
            }
        }
    }

    /// The peer's agentdove version if it answers ("" before 0.7), else None.
    async fn peer_version(&self, peer: &str) -> Option<String> {
        let id = peer.parse().ok()?;
        match tokio::time::timeout(Duration::from_secs(10), self.rpc(id, &Req::Hello { addr: None })).await {
            Ok(Ok(Resp::Hello { version, .. })) => Some(version.unwrap_or_default()),
            _ => None,
        }
    }

    async fn remote_stamp(&self, peer: &str, share: &str) -> Result<String> {
        let (id, name) = self.resolve_peer(peer)?;
        match self.rpc(id, &Req::Stamp { share: share.into() }).await? {
            Resp::Stamp { stamp } => Ok(stamp),
            other => Err(self.remote_err(&name, other)),
        }
    }

    /// Checks one share and brings its copy up to date.
    async fn mirror_share(&self, root: &std::path::Path, mut row: MirrorRow, name: &str) -> Result<()> {
        let (peer, share) = (row.peer.clone(), row.share.clone());
        let copy = if row.dir.is_empty() {
            None
        } else {
            Dir::open(root, false).and_then(|d| d.walk(&[row.dir.clone(), share.clone()], false)).ok()
        };
        let have = copy.is_some();
        row.checked_at = Some(now());
        // Anything changed in the copy since the last copy (an agent edited,
        // added or replaced files) is removed and copied again: the copy
        // shows exactly what the owner shares.
        let mut tampered = false;
        if let Some(dir) = &copy {
            // Between passes no download is in progress: anything named like
            // one was put there by something else.
            remove_partials(dir);
            let before: BTreeMap<String, String> =
                row.manifest.as_deref().and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
            let now_ = manifest(dir);
            if row.manifest.is_none() || now_ != before {
                tampered = true;
                for (path, id) in &now_ {
                    if before.get(path) != Some(id) {
                        remove_rel(dir, path);
                    }
                }
                if row.manifest.is_some() {
                    warn!("the copy of {name}'s '{share}' was changed here; restoring it");
                }
            }
        }
        let old_owner = self.mirror_no_stamp.lock().unwrap_or_else(|p| p.into_inner()).get(&peer).is_some_and(|t| now() - t < NO_STAMP_FOR);
        let stamp = if old_owner {
            None
        } else {
            match self.remote_stamp(&peer, &share).await {
                Ok(s) => Some(s),
                // The owner answered with a refusal (access ended, share gone).
                Err(e) if format!("{e:#}").contains(" refused: ") => return self.mirror_failed(root, row, name, e).await,
                // Owners before 0.9 do not know the request (or the connection
                // broke): fall back to listing, and remember if that works.
                Err(_) => None,
            }
        };
        if stamp.is_none() && have && !tampered && row.synced_at.is_some_and(|t| now() - t < OLD_PEER_EVERY) && row.error.is_none() {
            return Ok(());
        }
        let recent = row.synced_at.is_some_and(|t| now() - t < INCOMPLETE_EVERY);
        if have && !tampered && stamp.is_some() && stamp == row.stamp && row.error.is_none() && (row.skipped.is_empty() || recent) {
            let _ = self.db().mirror_record(&row);
            return Ok(());
        }
        let listing = match self.remote_list(&peer, &share, "", true, MAX_LIST_ENTRIES).await {
            Ok(l) => l,
            Err(e) => return self.mirror_failed(root, row, name, e).await,
        };
        if stamp.is_none() && !old_owner {
            self.mirror_no_stamp.lock().unwrap_or_else(|p| p.into_inner()).insert(peer.clone(), now());
        }
        let listed_stamp = listing_stamp(&listing.0, listing.1, &listing.2);
        self.db().mirror_set_dir(&peer, &share, name)?;
        row.dir = name.to_string();
        let others: u64 = self
            .db()
            .mirrors()?
            .iter()
            .filter(|r| !(r.peer == peer && r.share == share))
            .map(|r| r.bytes.max(0) as u64)
            .sum();
        let budget = MAX_SHARE_BYTES.min(MAX_TOTAL_BYTES.saturating_sub(others));
        let target = FetchTarget { root: root.to_path_buf(), follow_root: false, rel: vec![name.to_string(), share.clone()] };
        let opts = FetchOpts { max_file: Some(MAX_FILE_BYTES), listing: Some(listing.clone()) };
        let res = self.fetch(&peer, &share, "", &target, true, true, budget, opts).await;
        let summary = match res {
            Ok(v) => v,
            Err(e) => return self.mirror_failed(root, row, name, e).await,
        };
        let dir = Dir::open(root, false)?.walk(&[name.to_string(), share.clone()], false)?;
        if !listing.1 {
            prune(&dir, &listing.0, &listing.2);
        }
        let (files, bytes) = make_read_only(&dir, "");
        remove_partials(&dir);
        row.manifest = serde_json::to_string(&manifest(&dir)).ok();
        let skipped: Vec<String> = summary["skipped"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).take(20).collect())
            .unwrap_or_default();
        if !summary["new"].as_array().is_none_or(|a| a.is_empty()) || !summary["updated"].as_array().is_none_or(|a| a.is_empty()) {
            info!("updated the copy of {name}'s '{share}'");
        }
        // The stamp from before the listing: a change made meanwhile shows
        // as a new stamp next time.
        row.stamp = stamp.or(Some(listed_stamp));
        let first = row.synced_at.is_none();
        row.synced_at = Some(now());
        row.files = files as i64;
        row.bytes = bytes as i64;
        row.skipped = skipped;
        row.error = None;
        self.db().mirror_record(&row)?;
        if first {
            let path = root.join(name).join(&share);
            self.local_notice(
                &peer,
                format!(
                    "A read-only copy of {name}'s '{share}' is now at {} ({files} file{}), kept up to date: read it like local files.",
                    path.display(),
                    if files == 1 { "" } else { "s" }
                ),
                Some(json!({"type": "mirror", "share": share, "path": path})),
            );
        }
        Ok(())
    }

    /// A check or copy failed: if access ended, the copy goes; otherwise it
    /// stays as it was and the error is shown.
    async fn mirror_failed(&self, root: &std::path::Path, mut row: MirrorRow, name: &str, e: anyhow::Error) -> Result<()> {
        let text = format!("{e:#}");
        if NO_ACCESS.iter().any(|c| text.contains(c)) {
            // Ask the owner what this machine may read now (updates `held`).
            if let Ok(shares) = self.remote_shares(&row.peer).await {
                if !shares.iter().any(|s| s.name == row.share && s.access.is_some()) {
                    if !row.dir.is_empty() {
                        self.mirror_delete(root, &row.dir, &row.share);
                    }
                    self.db().mirror_forget(&row.peer, &row.share)?;
                    info!("removed the copy of {name}'s '{}': no access any more", row.share);
                    return Ok(());
                }
            }
        }
        row.error = Some(clean_text(&text, 300));
        if row.dir.is_empty() {
            self.db().mirror_set_dir(&row.peer, &row.share, "")?;
        }
        self.db().mirror_record(&row)?;
        Err(anyhow!(text))
    }

    fn mirror_delete(&self, root: &std::path::Path, dir: &str, share: &str) {
        let Ok(top) = Dir::open(root, false) else { return };
        if let Ok(pd) = top.sub(dir, false) {
            if let Err(e) = pd.remove_tree(share) {
                warn!("could not remove the copy {dir}/{share}: {e}");
            }
            if pd.names().is_ok_and(|n| n.is_empty()) {
                let _ = top.remove_dir(dir);
            }
        }
    }

    /// Local copies for people and agents: where each one is and how fresh.
    pub fn mirror_view(&self) -> Value {
        let root = self.mirror_root();
        let enabled = self.mirror_enabled();
        let busy = self.mirror_busy.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let (held, contacts, rows) = {
            let db = self.db();
            (db.held().unwrap_or_default(), db.contacts().unwrap_or_default(), db.mirrors().unwrap_or_default())
        };
        let names: HashMap<String, String> = contacts.into_iter().map(|c| (c.id, c.name)).collect();
        let rows: HashMap<(String, String), MirrorRow> =
            rows.into_iter().map(|r| ((r.peer.clone(), r.share.clone()), r)).collect();
        let copies: Vec<Value> = held
            .iter()
            .filter_map(|h| names.get(&h.peer).map(|n| (h, n)))
            .map(|(h, name)| {
                let r = rows.get(&(h.peer.clone(), h.share.clone()));
                let on = enabled && r.is_none_or(|r| r.enabled);
                let path = r.filter(|r| on && !r.dir.is_empty() && r.synced_at.is_some()).map(|r| root.join(&r.dir).join(&h.share));
                let state = if !on {
                    "off"
                } else if busy.as_ref() == Some(&(h.peer.clone(), h.share.clone())) {
                    "copying"
                } else if r.is_some_and(|r| r.error.is_some()) {
                    "error"
                } else if path.is_some() {
                    "ok"
                } else {
                    "waiting"
                };
                json!({
                    "peer": name,
                    "share": h.share,
                    "mode": h.mode.as_str(),
                    "state": state,
                    "path": path.map(|p| p.display().to_string()),
                    "synced_at": r.and_then(|r| r.synced_at),
                    "files": r.map(|r| r.files).unwrap_or(0),
                    "bytes": r.map(|r| r.bytes).unwrap_or(0),
                    "left_out": r.map(|r| r.skipped.clone()).unwrap_or_default(),
                    "error": r.and_then(|r| r.error.clone()),
                })
            })
            .collect();
        json!({"enabled": enabled, "root": root.display().to_string(), "copies": copies})
    }
}

/// Deletes what the owner no longer has (and what nobody put there through
/// agentdove), except below folders the owner could not list and partial
/// downloads of files the owner still has.
fn prune(dir: &Dir, entries: &[Entry], left_out: &[Skip]) {
    let real = dir.real_path().unwrap_or_default();
    let key = |p: &str| p.split('/').map(|c| local_name_key(&real, c)).collect::<Vec<_>>().join("/");
    let remote: HashSet<String> = entries.iter().map(|e| key(&e.path)).collect();
    let kept: Vec<String> = left_out.iter().map(|s| key(&s.path)).collect();
    prune_in(dir, "", &remote, &kept, &key);
}

fn prune_in(dir: &Dir, prefix: &str, remote: &HashSet<String>, kept: &[String], key: &dyn Fn(&str) -> String) {
    for n in dir.names().unwrap_or_default() {
        let rel = if prefix.is_empty() { n.clone() } else { format!("{prefix}/{n}") };
        let k = key(&rel);
        if kept.iter().any(|s| k == *s || k.starts_with(&format!("{s}/"))) {
            continue;
        }
        if let Some(base) = partial_of(&n) {
            let file = if prefix.is_empty() { base.to_string() } else { format!("{prefix}/{base}") };
            if remote.contains(&key(&file)) {
                continue;
            }
        }
        match dir.stat(&n) {
            Ok(Some((Kind::Dir, ..))) if remote.contains(&k) => {
                if let Ok(sub) = dir.sub(&n, false) {
                    prune_in(&sub, &rel, remote, kept, key);
                }
            }
            Ok(Some((Kind::File, ..))) if remote.contains(&k) => {}
            Ok(Some(_)) => {
                let _ = dir.remove_tree(&n);
            }
            _ => {}
        }
    }
}

/// What the copy holds on disk: path → identity (see `Dir::identity`).
fn manifest(dir: &Dir) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    manifest_in(dir, "", &mut out);
    out
}

fn manifest_in(dir: &Dir, prefix: &str, out: &mut BTreeMap<String, String>) {
    for n in dir.names().unwrap_or_default() {
        if is_ours(&n) {
            continue;
        }
        let rel = if prefix.is_empty() { n.clone() } else { format!("{prefix}/{n}") };
        match dir.identity(&n) {
            Ok(Some((Kind::Dir, ..))) => {
                out.insert(rel.clone(), "dir".into());
                if let Ok(sub) = dir.sub(&n, false) {
                    manifest_in(&sub, &rel, out);
                }
            }
            Ok(Some((kind, size, ino, mtime, ctime))) => {
                out.insert(rel, format!("{kind:?}:{size}:{ino}:{mtime}:{ctime}"));
            }
            _ => {}
        }
    }
}

/// Removes one path of the copy (a file, a link, or a whole directory).
fn remove_rel(dir: &Dir, rel: &str) {
    let comps: Vec<String> = rel.split('/').map(String::from).collect();
    let Some((last, parents)) = comps.split_last() else { return };
    if let Ok(d) = dir.walk(parents, false) {
        let _ = d.remove_tree(last);
    }
}

fn remove_partials(dir: &Dir) {
    for n in dir.names().unwrap_or_default() {
        if is_ours(&n) {
            let _ = dir.remove_tree(&n);
        } else if let Ok(Some((Kind::Dir, ..))) = dir.stat(&n) {
            if let Ok(sub) = dir.sub(&n, false) {
                remove_partials(&sub);
            }
        }
    }
}

/// Makes every copied file read-only; returns (files, bytes) in the copy.
fn make_read_only(dir: &Dir, prefix: &str) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    for n in dir.names().unwrap_or_default() {
        if is_ours(&n) {
            continue;
        }
        match dir.stat(&n) {
            Ok(Some((Kind::Dir, ..))) => {
                if let Ok(sub) = dir.sub(&n, false) {
                    let rel = if prefix.is_empty() { n.clone() } else { format!("{prefix}/{n}") };
                    let (f, b) = make_read_only(&sub, &rel);
                    files += f;
                    bytes += b;
                }
            }
            Ok(Some((Kind::File, size, _))) => {
                files += 1;
                bytes += size;
                if dir.file_mode(&n).ok().flatten().is_some_and(|m| m & 0o222 != 0) {
                    let _ = dir.set_file_mode(&n, 0o444);
                }
            }
            _ => {}
        }
    }
    (files, bytes)
}
