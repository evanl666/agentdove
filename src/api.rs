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
    sandbox::{Share, build_excludes, fold, local_write_rel, normalize_rel},
    store::{ShareRow, now},
};

const DEFAULT_FETCH_LIMIT: u64 = 20 * 1024 * 1024 * 1024;

/// Turns a local path supplied by an agent into components below `root`
/// (the agent's working directory). This is a lexical check; symlinks are
/// handled when the path is used, by walking it with O_NOFOLLOW (localfs).
/// `for_write` additionally refuses auto-executed config (.vscode, rc files).
pub fn confine_rel(root: &Path, p: &str, for_write: bool) -> Result<(PathBuf, Vec<String>)> {
    let canon_root = fs::canonicalize(root)
        .map_err(|e| anyhow!("working directory {} is unavailable: {e}", root.display()))?;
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

pub async fn handle(node: &Arc<Node>, ctl: Ctl) -> Result<Value> {
    match ctl {
        Ctl::Status => {
            let addr = node.endpoint.addr();
            let db = node.db();
            Ok(json!({
                "name": node.name,
                "id": node.id().to_string(),
                "relay": addr.relay_urls().next().map(|u| u.to_string()),
                "online": addr.relay_urls().next().is_some(),
                "shares": db.shares()?.len(),
                "peers": db.contacts()?.len(),
                "pending_requests": db.requests("in", true)?.len(),
                "unread": db.unread_count()?,
                "home": node.paths.home,
                "version": env!("CARGO_PKG_VERSION"),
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
                           "excludes": s.excludes, "access": access})
                })
                .collect();
            Ok(json!(shares))
        }
        Ctl::RemoteShares { peer } => {
            let (_, name) = node.resolve_peer(&peer)?;
            let shares = node.remote_shares(&peer).await?;
            Ok(json!({"peer": name, "shares": shares}))
        }
        Ctl::Ls {
            peer,
            share,
            path,
            recursive,
            limit,
        } => {
            let (entries, truncated) = node
                .remote_list(&peer, &share, &path, recursive, limit.unwrap_or(1000))
                .await?;
            Ok(json!({"peer": peer, "share": share, "path": path, "entries": entries, "truncated": truncated}))
        }
        Ctl::Read {
            peer,
            share,
            path,
            offset,
            max_bytes,
        } => {
            let (bytes, size) = node
                .remote_read(&peer, &share, &path, offset, max_bytes.min(MAX_READ_BYTES))
                .await?;
            let len = bytes.len();
            let text = std::str::from_utf8(&bytes)
                .ok()
                .map(|s| s.to_string())
                .or_else(|| {
                    // A read window may cut a multi-byte character at the end.
                    let valid = std::str::from_utf8(&bytes).err()?.valid_up_to();
                    (len - valid < 4 && valid > 0 && !bytes[..valid].contains(&0))
                        .then(|| String::from_utf8_lossy(&bytes[..valid]).into_owned())
                })
                .filter(|s| !s.contains('\0'));
            let mut out = json!({
                "peer": peer, "share": share, "path": path, "size": size,
                "offset": offset, "len": len, "mime": guess_mime(&path),
                "eof": offset + len as u64 >= size,
            });
            match text {
                Some(t) => out["text"] = json!(t),
                None => out["base64"] = json!(data_encoding::BASE64.encode(&bytes)),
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
            node.fetch(
                &peer,
                &share,
                &path,
                &target,
                overwrite,
                max_bytes.unwrap_or(DEFAULT_FETCH_LIMIT),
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
                            let f = fs::File::open(&p)
                                .map_err(|e| anyhow!("cannot read {}: {e}", p.display()))?;
                            if !f.metadata()?.is_file() {
                                bail!("{} is not a regular file", p.display());
                            }
                            f
                        }
                    };
                    WriteSource::File(file)
                }
                _ => bail!("provide exactly one of content or source"),
            };
            node.remote_write(&peer, &share, &path, src).await
        }
        Ctl::Send { peer, text } => node.send_text(&peer, &text).await,
        Ctl::Inbox {
            include_read,
            limit,
            mark_read,
        } => {
            let msgs = node.db().inbox(include_read, limit.clamp(1, 500), mark_read)?;
            let out: Vec<Value> = msgs
                .into_iter()
                .map(|m| {
                    json!({
                        "from": node.peer_label(&m.peer),
                        "kind": m.kind,
                        "trusted": m.kind == "notice",
                        "body": m.body,
                        "data": m.data,
                        "at": m.created_at,
                        "read": m.read,
                    })
                })
                .collect();
            Ok(json!(out))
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
            Ok(json!({"incoming": incoming, "outgoing": outgoing}))
        }
        Ctl::ShareAdd {
            name,
            path,
            listed,
            excludes,
            allow_broad,
        } => {
            if !crate::config::valid_name(&name) {
                bail!("invalid share name {name:?} (use lowercase letters, digits, - and _)");
            }
            let root = fs::canonicalize(absolute(&path)?)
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
                bail!("refusing to share agentlink's own state directory");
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
            };
            db.add_share(&row)?;
            db.audit("local", "share_add", Some(&name), Some(&row.path), true, None);
            Ok(json!(row))
        }
        Ctl::ShareRemove { name } => {
            if !node.db().remove_share(&name)? {
                bail!("no share named '{name}'");
            }
            node.db().audit("local", "share_remove", Some(&name), None, true, None);
            Ok(json!({"removed": name}))
        }
        Ctl::Invite {
            share,
            mode,
            ttl_secs,
            label,
        } => node.create_invite(share, mode, ttl_secs, label).await,
        Ctl::Join { code, as_name } => node.join(&code, as_name).await,
        Ctl::Decide {
            id,
            approve,
            mode,
            expires_secs,
        } => {
            node.decide(&id, approve, mode, expires_secs.map(|s| now() + s))
                .await
        }
        Ctl::Grant {
            peer,
            share,
            mode,
            expires_secs,
        } => node.grant_direct(&peer, &share, mode, expires_secs.map(|s| now() + s)),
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
            node.db().remove_contact(&id.to_string())?;
            node.disconnect(id).await;
            node.db()
                .audit(&id.to_string(), "peer_remove", None, None, true, None);
            Ok(json!({"removed": name}))
        }
        Ctl::PeerRename { peer, new_name } => {
            let (id, _) = node.resolve_peer(&peer)?;
            if !crate::config::valid_name(&new_name) {
                bail!("invalid name {new_name:?}");
            }
            let db = node.db();
            if db.contact_by_name(&new_name)?.is_some() {
                bail!("a peer named '{new_name}' already exists");
            }
            db.rename_contact(&id.to_string(), &new_name)?;
            Ok(json!({"renamed": new_name}))
        }
        Ctl::Log { limit } => {
            let db = node.db();
            let rows: Vec<Value> = db
                .audit_log(limit.clamp(1, 10000))?
                .into_iter()
                .map(|a| {
                    let peer = if a.peer == "local" {
                        "local".to_string()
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
        Ctl::Shutdown => {
            node.shutdown.notify_waiters();
            Ok(json!({"stopping": true}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confine_rel_stays_inside_root() {
        let base = std::env::temp_dir().join(format!("agentlink-confine-{}", crate::store::new_id()));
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
