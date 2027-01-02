use std::{
    collections::{HashMap, HashSet},
    io::SeekFrom,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use std::os::unix::fs::MetadataExt;

use anyhow::{Context, Result, anyhow, bail};
use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
    protocol::{AcceptError, ProtocolHandler},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::{Notify, Semaphore},
};
use tracing::{debug, info, warn};

use crate::{
    config::Paths,
    notify,
    proto::{
        ALPN, Entry, GrantInfo, MAX_ATTACHMENT_BYTES, MAX_LIST_ENTRIES, MAX_MESSAGE_BYTES, MAX_REASON_BYTES, MAX_SEARCH_RESULTS, Match, Mode,
        RemoteShare, Req, Resp, clean_text, read_frame, write_frame,
    },
    localfs::{Dir, Kind},
    sandbox::{SandboxError, Share, bare_repo_dirs, fold, local_write_rel},
    store::{MessageRow, RequestRow, Store, new_id, now, random_token},
};

pub const MAX_WRITE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_PENDING_PER_PEER: usize = 5;
pub const MAX_UNREAD_PER_PEER: i64 = 1000;
pub const MAX_STREAMS_PER_PEER: usize = 16;
pub const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;
/// Unsaved files a single peer may have sitting in our inbox.
pub const MAX_RECEIVED_PER_PEER: u64 = 1024 * 1024 * 1024;
/// Files waiting in our outbox for offline peers.
pub const MAX_OUTBOX_BYTES: u64 = 1024 * 1024 * 1024;

/// Why pushing a file failed: try again later, or never.
pub enum PushErr {
    Retry(anyhow::Error),
    Refused(anyhow::Error),
}
const MAX_BACKUP_BYTES: u64 = 1024 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
/// A transfer that makes no progress for this long is aborted.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MESSAGE_TTL_SECS: i64 = 7 * 24 * 3600;
/// Writes and backups must leave this much disk space free (at most 5% of a
/// small volume; see `has_room`).
const MIN_FREE_BYTES: u64 = 1024 * 1024 * 1024;
/// Concurrent connections from unpaired machines (they may only redeem invites).
const MAX_STRANGER_CONNS: usize = 32;

/// Bytes available to unprivileged users on the filesystem holding `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path and st is a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// Whether `need` more bytes fit on the volume holding `path` while leaving
/// a margin free: 1 GiB, or 5% of the volume when that is smaller (so small
/// volumes stay usable). None if the volume cannot be queried.
pub fn has_room(path: &Path, need: u64) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path and st is a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let free = st.f_bavail as u64 * st.f_frsize as u64;
    let total = st.f_blocks as u64 * st.f_frsize as u64;
    let margin = MIN_FREE_BYTES.min(total / 20);
    Some(free >= need.saturating_add(margin))
}

/// Error returned to a remote peer. Never contains local filesystem paths.
#[derive(Debug)]
pub struct PErr {
    code: String,
    message: String,
}

impl PErr {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
    fn into_resp(self) -> Resp {
        Resp::Err {
            code: self.code,
            message: self.message,
        }
    }
}

impl From<SandboxError> for PErr {
    fn from(e: SandboxError) -> Self {
        Self::new(e.code, e.message)
    }
}

impl From<anyhow::Error> for PErr {
    fn from(e: anyhow::Error) -> Self {
        warn!("internal error serving peer: {e:#}");
        Self::new("internal", "the peer hit an internal error")
    }
}

impl From<rusqlite::Error> for PErr {
    fn from(e: rusqlite::Error) -> Self {
        anyhow::Error::from(e).into()
    }
}

type PResult<T> = std::result::Result<T, PErr>;

/// Invite codes (compact binary, base64url, prefix `ad2`):
///   version(2) | flags | inviter public key (32) | single-use token (16)
///   | [n0 relay region] | [custom relay URL] | [direct addresses]
/// They carry the inviter's key (so the joiner authenticates the inviter), how
/// to reach it, and a 128-bit secret. IP addresses are only included when no
/// relay is available, so codes pasted in chats do not leak network details.
pub const INVITE_PREFIX: &str = "ad2";
const N0_RELAY_SUFFIX: &str = ".relay.n0.iroh.link";
const F_N0_RELAY: u8 = 1;
const F_RELAY_URL: u8 = 2;
const F_DIRECT: u8 = 4;

pub fn encode_invite(addr: &EndpointAddr, token: &str) -> Result<String> {
    let token = data_encoding::BASE32_NOPAD
        .decode(token.to_ascii_uppercase().as_bytes())
        .context("invalid token")?;
    anyhow::ensure!(token.len() == 16, "invalid token length");
    let mut flags = 0u8;
    let mut tail = Vec::new();
    match addr.relay_urls().next() {
        Some(url) => {
            let host = url.host_str().unwrap_or("").trim_end_matches('.');
            let short = host.strip_suffix(N0_RELAY_SUFFIX).filter(|p| {
                url.scheme() == "https" && url.port().is_none() && url.path() == "/" && !p.is_empty() && p.len() < 64
            });
            match short {
                Some(region) => {
                    flags |= F_N0_RELAY;
                    tail.push(region.len() as u8);
                    tail.extend_from_slice(region.as_bytes());
                }
                None => {
                    let s = url.to_string();
                    anyhow::ensure!(s.len() < 256, "relay URL too long");
                    flags |= F_RELAY_URL;
                    tail.push(s.len() as u8);
                    tail.extend_from_slice(s.as_bytes());
                }
            }
        }
        None => {
            let ips: Vec<std::net::SocketAddr> = addr.ip_addrs().copied().take(8).collect();
            if !ips.is_empty() {
                flags |= F_DIRECT;
                tail.push(ips.len() as u8);
                for ip in ips {
                    match ip {
                        std::net::SocketAddr::V4(v4) => {
                            tail.push(4);
                            tail.extend_from_slice(&v4.ip().octets());
                        }
                        std::net::SocketAddr::V6(v6) => {
                            tail.push(6);
                            tail.extend_from_slice(&v6.ip().octets());
                        }
                    }
                    tail.extend_from_slice(&ip.port().to_be_bytes());
                }
            }
        }
    }
    let mut buf = vec![2u8, flags];
    buf.extend_from_slice(addr.id.as_bytes());
    buf.extend_from_slice(&token);
    buf.extend_from_slice(&tail);
    Ok(format!("{INVITE_PREFIX}{}", data_encoding::BASE64URL_NOPAD.encode(&buf)))
}

/// How long access granted with an invite may last.
pub fn check_grant_secs(secs: i64) -> Result<()> {
    if !(60..=366 * 86400).contains(&secs) {
        bail!("access lifetime must be between 1 minute and 366 days");
    }
    Ok(())
}

/// Parses an invite code into the inviter's address and the token string.
pub fn decode_invite(code: &str) -> Result<(EndpointAddr, String)> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let body = code
        .strip_prefix(INVITE_PREFIX)
        .context("not an agentdove invite code (it should start with ad2)")?;
    let corrupt = || anyhow!("invite code is corrupted (was it copied completely?)");
    let buf = data_encoding::BASE64URL_NOPAD
        .decode(body.as_bytes())
        .map_err(|_| corrupt())?;
    if buf.len() < 50 || buf[0] != 2 {
        return Err(corrupt());
    }
    let flags = buf[1];
    let id = EndpointId::from_bytes(buf[2..34].try_into().expect("32 bytes")).map_err(|_| corrupt())?;
    let token = data_encoding::BASE32_NOPAD.encode(&buf[34..50]).to_ascii_lowercase();
    let mut rest = &buf[50..];
    let mut take = |n: usize| -> Result<&[u8]> {
        if rest.len() < n {
            return Err(corrupt());
        }
        let (a, b) = rest.split_at(n);
        rest = b;
        Ok(a)
    };
    let mut addrs = Vec::new();
    if flags & F_N0_RELAY != 0 {
        let n = take(1)?[0] as usize;
        let region = std::str::from_utf8(take(n)?).map_err(|_| corrupt())?;
        if !region.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(corrupt());
        }
        let url: iroh::RelayUrl = format!("https://{region}{N0_RELAY_SUFFIX}./").parse().map_err(|_| corrupt())?;
        addrs.push(iroh::TransportAddr::Relay(url));
    }
    if flags & F_RELAY_URL != 0 {
        let n = take(1)?[0] as usize;
        let s = std::str::from_utf8(take(n)?).map_err(|_| corrupt())?;
        addrs.push(iroh::TransportAddr::Relay(s.parse().map_err(|_| corrupt())?));
    }
    if flags & F_DIRECT != 0 {
        let count = take(1)?[0];
        for _ in 0..count {
            let ip: std::net::IpAddr = match take(1)?[0] {
                4 => <[u8; 4]>::try_from(take(4)?).expect("4").into(),
                6 => <[u8; 16]>::try_from(take(16)?).expect("16").into(),
                _ => return Err(corrupt()),
            };
            let port = u16::from_be_bytes(take(2)?.try_into().expect("2"));
            addrs.push(iroh::TransportAddr::Ip((ip, port).into()));
        }
    }
    if !rest.is_empty() {
        return Err(corrupt());
    }
    Ok((EndpointAddr::from_parts(id, addrs), token))
}

pub enum WriteSource {
    Bytes(Vec<u8>),
    /// An already-opened regular file (opened without following symlinks
    /// when the path came from an agent).
    File(std::fs::File),
}

/// What happened to one file of a fetch.
pub enum Fetched {
    /// Downloaded (size, whether it replaced a file that was there).
    Bytes(u64, bool),
    /// Downloaded, but the download record could not be saved (why), so a
    /// later sync will not dare to replace this copy.
    Unrecorded(u64, String, bool),
    Unchanged,
    /// Not downloaded: the local copy was kept (why).
    Kept(String),
}

/// Where a download goes: `rel` below `root`. Only `root` itself may be a
/// symlink (when `follow_root`); everything below is opened with O_NOFOLLOW.
pub struct FetchTarget {
    pub root: PathBuf,
    pub follow_root: bool,
    pub rel: Vec<String>,
}

/// Extra settings for a folder download.
#[derive(Default)]
pub struct FetchOpts {
    /// Skip files larger than this (they can be fetched on their own).
    pub max_file: Option<u64>,
    /// A whole-share listing the caller already has (skips listing again).
    pub listing: Option<(Vec<Entry>, bool, Vec<crate::proto::Skip>)>,
}

impl FetchTarget {
    pub fn display(&self) -> String {
        let mut p = self.root.clone();
        for c in &self.rel {
            p.push(c);
        }
        p.display().to_string()
    }
}

thread_local! {
    /// Databases this thread holds locked (see [`Node::db`]).
    static DB_HELD: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The locked database.
pub struct Db<'a> {
    guard: MutexGuard<'a, Store>,
    key: usize,
}

impl std::ops::Deref for Db<'_> {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.guard
    }
}

impl std::ops::DerefMut for Db<'_> {
    fn deref_mut(&mut self) -> &mut Store {
        &mut self.guard
    }
}

impl Drop for Db<'_> {
    fn drop(&mut self) {
        DB_HELD.with(|h| {
            let mut h = h.borrow_mut();
            if let Some(i) = h.iter().rposition(|k| *k == self.key) {
                h.remove(i);
            }
        });
    }
}

pub struct Node {
    pub paths: Paths,
    pub name: String,
    pub endpoint: Endpoint,
    store: Mutex<Store>,
    conns: tokio::sync::Mutex<HashMap<EndpointId, Connection>>,
    pub shutdown: Notify,
    pub outbox_kick: Notify,
    /// Woken whenever something arrives in the local inbox.
    pub inbox_notify: Notify,
    notify_times: Mutex<HashMap<String, i64>>,
    dialog_lock: tokio::sync::Mutex<()>,
    peer_limits: Mutex<HashMap<EndpointId, Arc<Semaphore>>>,
    invite_failures: Mutex<HashMap<EndpointId, (u32, i64)>>,
    stranger_conns: Arc<Semaphore>,
    active: Mutex<HashMap<EndpointId, Vec<Connection>>>,
    /// Bytes of pushed files currently being received, per peer.
    receiving: Mutex<HashMap<String, u64>>,
    /// Bytes being copied into the outbox right now (not yet on disk).
    outbox_reserved: Mutex<u64>,
    /// Bytes of uploads in progress, per share folder: parallel uploads must
    /// not all pass the free-space check and then fill the disk together.
    writing: Mutex<HashMap<PathBuf, u64>>,
    /// Local files being downloaded right now (one download per file).
    fetching: Mutex<HashSet<PathBuf>>,
    /// When we last told the owner a peer's file did not fit (per peer).
    capacity_notices: Mutex<HashMap<String, i64>>,
    /// Queued messages the outbox is delivering now ("peer/id"), so a
    /// sender withdrawing one can stop the upload.
    delivering: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// Wakes the loop keeping local copies of peers' shares (mirror.rs).
    pub mirror_kick: Notify,
    /// Counts finished copy passes (to wait for one).
    mirror_done: tokio::sync::watch::Sender<u64>,
    /// The (peer, share) being copied right now.
    mirror_busy: Mutex<Option<(String, String)>>,
    mirror_running: std::sync::atomic::AtomicBool,
    /// Owners that did not answer a stamp request (before 0.9), and when.
    mirror_no_stamp: Mutex<HashMap<String, i64>>,
    /// Agent sessions told what they can use, and when (see AgentContext).
    contexts_given: Mutex<HashMap<String, i64>>,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node").field("name", &self.name).finish()
    }
}

/// A share description as stored and shown: one line, plain, capped.
pub fn about_text(a: &str) -> String {
    let line = crate::proto::display_safe(a).replace('\n', " ");
    let line = line.trim();
    if line.chars().count() > crate::proto::MAX_ABOUT_CHARS {
        format!("{}…", line.chars().take(crate::proto::MAX_ABOUT_CHARS - 1).collect::<String>())
    } else {
        line.to_string()
    }
}

pub fn short_id(id: &str) -> String {
    id.chars().take(10).collect()
}

impl Node {
    pub fn new(paths: Paths, name: String, endpoint: Endpoint, store: Store) -> Self {
        Self {
            paths,
            name,
            endpoint,
            store: Mutex::new(store),
            conns: Default::default(),
            shutdown: Notify::new(),
            outbox_kick: Notify::new(),
            inbox_notify: Notify::new(),
            notify_times: Default::default(),
            dialog_lock: Default::default(),
            peer_limits: Default::default(),
            invite_failures: Default::default(),
            stranger_conns: Arc::new(Semaphore::new(MAX_STRANGER_CONNS)),
            active: Default::default(),
            receiving: Default::default(),
            outbox_reserved: Default::default(),
            writing: Default::default(),
            fetching: Default::default(),
            capacity_notices: Default::default(),
            delivering: Default::default(),
            mirror_kick: Notify::new(),
            mirror_done: tokio::sync::watch::channel(0).0,
            mirror_busy: Default::default(),
            mirror_running: Default::default(),
            mirror_no_stamp: Default::default(),
            contexts_given: Default::default(),
        }
    }

    /// The database. Never take it again while holding it (that would
    /// deadlock): doing so panics instead, failing only that request.
    pub fn db(&self) -> Db<'_> {
        let key = std::ptr::from_ref(&self.store) as usize;
        if DB_HELD.with(|h| h.borrow().contains(&key)) {
            panic!("agentdove bug: the database is already locked on this thread");
        }
        let guard = self.store.lock().unwrap_or_else(|p| p.into_inner());
        DB_HELD.with(|h| h.borrow_mut().push(key));
        Db { guard, key }
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Name we use for a peer id (contact name or short id).
    pub fn peer_label(&self, id: &str) -> String {
        match self.db().contact_by_id(id) {
            Ok(Some(c)) => c.name,
            _ => short_id(id),
        }
    }

    /// Resolves a contact by name (or full endpoint id).
    pub fn resolve_peer(&self, who: &str) -> Result<(EndpointId, String)> {
        let db = self.db();
        // "Bob" is how a person writes the peer bob, unless there are both.
        let any_case = || -> Result<Option<crate::store::Contact>> {
            let mut same = db.contacts()?.into_iter().filter(|c| c.name.to_lowercase() == who.trim().to_lowercase());
            Ok(same.next().filter(|_| same.next().is_none()))
        };
        let c = match db.contact_by_name(who)? {
            Some(c) => c,
            None => db.contact_by_id(who)?.map_or_else(any_case, |c| Ok(Some(c)))?.ok_or_else(|| {
                anyhow!("unknown peer {who:?}; known peers: {}", {
                    let names: Vec<String> =
                        db.contacts().unwrap_or_default().into_iter().map(|c| c.name).collect();
                    if names.is_empty() {
                        let cli = crate::setup::cli();
                        format!("(none yet — pair with `{cli} pair` / `{cli} pair <code>`, or `{cli} invite` / `{cli} join`)")
                    } else {
                        names.join(", ")
                    }
                })
            })?,
        };
        let id: EndpointId = c.id.parse().context("stored peer id is invalid")?;
        Ok((id, c.name))
    }

    fn register_conn(&self, id: EndpointId, conn: &Connection) {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        let list = active.entry(id).or_default();
        list.retain(|c| c.close_reason().is_none());
        list.push(conn.clone());
    }

    /// Immediately drops every connection to/from a peer (used on removal).
    pub async fn disconnect(&self, id: EndpointId) {
        let conns = self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id)
            .unwrap_or_default();
        for c in conns {
            c.close(2u32.into(), b"removed");
        }
        if let Some(c) = self.conns.lock().await.remove(&id) {
            c.close(2u32.into(), b"removed");
        }
    }

    fn peer_semaphore(&self, id: EndpointId) -> Arc<Semaphore> {
        self.peer_limits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(id)
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_STREAMS_PER_PEER)))
            .clone()
    }

    /// Stores a notice generated by this node (trusted) in the local inbox.
    fn local_notice(&self, peer: &str, body: String, data: Option<Value>) {
        let _ = self.db().add_message(&MessageRow {
            id: new_id(),
            direction: "in".into(),
            peer: peer.into(),
            kind: "notice".into(),
            body,
            data,
            created_at: now(),
            read: false,
            delivered: true,
        });
        self.inbox_notify.notify_waiters();
    }

    /// Desktop notification for the human, at most one per peer per minute.
    fn notify_human(&self, peer: &str, what: &str, preview: &str) {
        if !notify::notifications_enabled() {
            return;
        }
        {
            let mut times = self.notify_times.lock().unwrap_or_else(|p| p.into_inner());
            let last = times.get(peer).copied().unwrap_or(0);
            if now() - last < 60 {
                return;
            }
            times.insert(peer.to_string(), now());
        }
        let name = self.peer_label(peer);
        let preview = clean_text(preview, 140).replace(['\n', '\t'], " ");
        notify::notify(&format!("agentdove: {what} from {name}"), &preview);
    }

    // =====================================================================
    // Server side
    // =====================================================================

    async fn serve_stream(
        self: Arc<Self>,
        peer: EndpointId,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        let req: Req = tokio::time::timeout(HEADER_TIMEOUT, read_frame(&mut recv))
            .await
            .map_err(|_| anyhow!("timed out waiting for request"))??;
        let peer_s = peer.to_string();
        let is_contact = self.db().contact_by_id(&peer_s)?.is_some();
        if !is_contact {
            let resp = match req {
                Req::RedeemInvite { token, name, addr } => self
                    .on_redeem(peer, &token, &name, addr)
                    .unwrap_or_else(PErr::into_resp),
                other => {
                    self.db().audit(
                        &peer_s,
                        op_name(&other),
                        None,
                        None,
                        false,
                        Some("rejected: not a paired peer"),
                    );
                    PErr::new(
                        "not_paired",
                        "this node does not know you; ask its owner for an invite code",
                    )
                    .into_resp()
                }
            };
            write_frame(&mut send, &resp).await?;
            send.finish()?;
            return Ok(());
        }
        let _ = self.db().touch_contact(&peer_s);
        match req {
            Req::Read {
                share,
                path,
                offset,
                len,
            } => {
                self.serve_read(&peer_s, &share, &path, offset, len, &mut send)
                    .await?
            }
            Req::Write { share, path, len } => {
                self.serve_write(&peer_s, &share, &path, len, &mut send, &mut recv)
                    .await?
            }
            Req::SendFile {
                id,
                name,
                len,
                note,
                reply_to,
            } => {
                self.serve_send_file(&peer_s, &id, &name, len, &note, reply_to, &mut send, &mut recv)
                    .await?
            }
            Req::Search {
                share,
                path,
                query,
                regex,
                case_sensitive,
                max_results,
            } => {
                let resp = self
                    .serve_search(&peer_s, share, path, query, regex, case_sensitive, max_results)
                    .await
                    .unwrap_or_else(PErr::into_resp);
                write_frame(&mut send, &resp).await?;
            }
            other => {
                let resp = self
                    .handle_simple(peer, &peer_s, other)
                    .unwrap_or_else(PErr::into_resp);
                write_frame(&mut send, &resp).await?;
            }
        }
        send.finish()?;
        Ok(())
    }

    fn handle_simple(self: &Arc<Self>, peer: EndpointId, peer_s: &str, req: Req) -> PResult<Resp> {
        match req {
            Req::Hello { addr } => {
                if let Some(a) = addr.filter(|a| a.id == peer) {
                    if let Ok(j) = serde_json::to_string(&a) {
                        self.db().set_contact_addr(peer_s, &j)?;
                    }
                }
                Ok(Resp::Hello {
                    name: self.name.clone(),
                    version: Some(env!("CARGO_PKG_VERSION").into()),
                })
            }
            Req::RedeemInvite { token, name, addr } => self.on_redeem(peer, &token, &name, addr),
            Req::Message {
                id,
                kind,
                body,
                data,
                sent_at,
            } => self.on_message(peer_s, id, kind, body, data, sent_at),
            Req::RequestAccess {
                id,
                share,
                mode,
                reason,
            } => self.on_request_access(peer_s, &id, &share, mode, &reason),
            Req::ListShares => self.on_list_shares(peer_s),
            Req::List {
                share,
                path,
                recursive,
                limit,
            } => {
                let sh = self.check_access(peer_s, &share, Mode::Read)?;
                let res = sh.list(&path, recursive, limit.clamp(1, MAX_LIST_ENTRIES));
                self.db()
                    .audit(peer_s, "list", Some(&share), Some(&path), res.is_ok(), None);
                let listing = res?;
                Ok(Resp::Entries { entries: listing.entries, truncated: listing.truncated, skipped: listing.skipped })
            }
            Req::Stat { share, path } => {
                let sh = self.check_access(peer_s, &share, Mode::Read)?;
                let r = sh.resolve_existing(&path)?;
                Ok(Resp::Stat { entry: r.entry() })
            }
            Req::Stamp { share } => {
                let sh = self.check_access(peer_s, &share, Mode::Read)?;
                let l = sh.list("", true, MAX_LIST_ENTRIES)?;
                Ok(Resp::Stamp { stamp: crate::proto::listing_stamp(&l.entries, l.truncated, &l.skipped) })
            }
            Req::Read { .. } | Req::Write { .. } | Req::SendFile { .. } | Req::Search { .. } => {
                Err(PErr::new("bad_request", "unexpected request"))
            }
        }
    }

    fn check_access(&self, peer: &str, share: &str, need: Mode) -> PResult<Share> {
        let (row, grant) = {
            let db = self.db();
            (db.share(share)?, db.effective_grant(peer, share)?)
        };
        let row = match (row, &grant) {
            (Some(r), Some(_)) => r,
            (Some(r), None) if r.listed => {
                return Err(PErr::new(
                    "forbidden",
                    format!("you have no access to share '{share}'; use request_access to ask its owner"),
                ));
            }
            (Some(_), None) if self.db().had_expired_grant(peer, share)? => {
                return Err(PErr::new(
                    "expired",
                    format!("your access to share '{share}' has ended; use request_access to ask its owner again"),
                ));
            }
            _ => return Err(PErr::new("not_found", format!("no such share '{share}'"))),
        };
        let grant = grant.expect("checked above");
        if grant.mode < need {
            return Err(PErr::new(
                "forbidden",
                format!(
                    "your access to share '{share}' is read-only; use request_access with mode=write"
                ),
            ));
        }
        let sh = Share::open(&row.name, Path::new(&row.path), &row.excludes)?;
        // The stored path is canonical (resolved when shared). If it now
        // resolves elsewhere, the folder was replaced (e.g. by a link to the
        // home directory): never follow it.
        if sh.root != Path::new(&row.path) {
            return Err(PErr::new(
                "share_unavailable",
                "the shared folder was moved or replaced on the owner's machine; the owner needs to share it again",
            ));
        }
        Ok(sh.forbid(&self.paths.home))
    }

    fn on_redeem(
        &self,
        peer: EndpointId,
        token: &str,
        name: &str,
        addr: Option<EndpointAddr>,
    ) -> PResult<Resp> {
        let peer_s = peer.to_string();
        {
            let mut fails = self.invite_failures.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((n, since)) = fails.get(&peer) {
                if *n >= 10 && now() - since < 600 {
                    return Err(PErr::new("rate_limited", "too many invalid invite attempts"));
                }
            }
            fails.retain(|_, (_, since)| now() - *since < 600);
        }
        let inv = self.db().redeem_invite(token, &peer_s)?;
        let Some((inv, again)) = inv else {
            let mut fails = self.invite_failures.lock().unwrap_or_else(|p| p.into_inner());
            let e = fails.entry(peer).or_insert((0, now()));
            e.0 += 1;
            drop(fails);
            self.db()
                .audit(&peer_s, "join", None, None, false, Some("invalid invite"));
            return Err(PErr::new(
                "invalid_invite",
                "invite code is invalid, expired or already used",
            ));
        };
        let remote_name = clean_text(name, 64);
        if again {
            // The joiner's side failed to save the pairing and it retries:
            // answer again with the access it has now (nothing new granted).
            let db = self.db();
            let grant = match &inv.share {
                Some(share) => db.effective_grant(&peer_s, share)?.map(|g| GrantInfo {
                    share: share.clone(),
                    mode: g.mode,
                    expires_at: g.expires_at,
                }),
                None => None,
            };
            db.audit(&peer_s, "join", inv.share.as_deref(), None, true, Some("invite answered again (retry)"));
            return Ok(Resp::Invited { name: self.name.clone(), grant });
        }
        let hint = inv.label.clone().unwrap_or_else(|| remote_name.clone());
        let (contact, grant) = {
            let db = self.db();
            // Only accept an address that belongs to the authenticated peer.
            let addr_json = addr
                .filter(|a| a.id == peer)
                .and_then(|a| serde_json::to_string(&a).ok());
            let contact = db.add_contact(&peer_s, &hint, addr_json.as_deref())?;
            let grant = match (&inv.share, inv.mode) {
                (Some(share), Some(mode)) if db.share(share)?.is_some() => {
                    let until = inv.grant_ttl.map(|t| now() + t);
                    // Access they already have that is at least as strong and
                    // lasts at least as long is kept as is (no second grant).
                    let covered = |e: &crate::store::GrantRow| {
                        e.mode >= mode
                            && match (e.expires_at, until) {
                                (None, _) => true,
                                (Some(old), Some(new)) => old >= new,
                                (Some(_), None) => false,
                            }
                    };
                    let g = match db.effective_grant(&peer_s, share)? {
                        Some(existing) if covered(&existing) => existing,
                        _ => db.add_grant(&peer_s, share, mode, until)?,
                    };
                    Some(GrantInfo {
                        share: g.share,
                        mode: g.mode,
                        expires_at: g.expires_at,
                    })
                }
                _ => None,
            };
            db.audit(
                &peer_s,
                "join",
                inv.share.as_deref(),
                None,
                true,
                Some(&format!("invite redeemed by '{remote_name}'")),
            );
            (contact, grant)
        };
        let access = grant
            .as_ref()
            .map(|g| format!(" with {} access to '{}'", g.mode, g.share))
            .unwrap_or_default();
        let body = format!(
            "{} ({}) joined using your invite{access}. Remove them any time with `{} peers rm {}`.",
            contact.name,
            short_id(&peer_s),
            crate::setup::cli(),
            contact.name
        );
        notify::notify("agentdove: new peer", &body);
        self.local_notice(&peer_s, body, Some(json!({"type": "peer_joined"})));
        Ok(Resp::Invited {
            name: self.name.clone(),
            grant,
        })
    }

    fn on_message(
        self: &Arc<Self>,
        peer: &str,
        id: String,
        kind: String,
        body: String,
        data: Option<Value>,
        sent_at: i64,
    ) -> PResult<Resp> {
        if !valid_msg_id(&id) {
            return Err(PErr::new("bad_request", "invalid message id"));
        }
        if kind != "text" && kind != "event" && kind != "room" && kind != "task" {
            return Err(PErr::new("bad_request", "invalid message kind"));
        }
        if body.len() > MAX_MESSAGE_BYTES {
            return Err(PErr::new(
                "too_large",
                format!("messages are limited to {MAX_MESSAGE_BYTES} bytes"),
            ));
        }
        if data.as_ref().map(|d| d.to_string().len()).unwrap_or(0) > 16 * 1024 {
            return Err(PErr::new("too_large", "message data too large"));
        }
        // Tasks keep their own books (a request is not shown to agents until
        // the owner accepts it) and limits (updates bypass the inbox quota).
        if kind == "task" {
            return self.on_task_message(peer, &id, &body, data.as_ref());
        }
        let db = self.db();
        // A retry of a message we already have is acknowledged even when
        // the inbox is full (it adds nothing).
        if db.has_message("in", peer, &id)? {
            return Ok(Resp::Ok);
        }
        if db.unread_from(peer)? >= MAX_UNREAD_PER_PEER {
            return Err(PErr::new(
                "rate_limited",
                "the recipient's inbox is full; wait for them to read it",
            ));
        }
        // reply_to is shown to agents next to trusted text: keep it a plain token.
        let mut data = data;
        if let Some(d) = data.as_mut().and_then(|d| d.as_object_mut()) {
            if d.get("reply_to").is_some_and(|r| !r.as_str().is_some_and(valid_msg_id)) {
                d.remove("reply_to");
            }
        }
        let created_at = if (sent_at - now()).abs() < 86400 { sent_at } else { now() };
        // A room message: only from the room's hub, or (to us as hub) from a
        // member; `data` becomes what this machine knows about it.
        let room = if kind == "room" {
            let d = rooms::check_incoming(&db, &self.name, peer, data.as_ref())?;
            data = Some(d.clone());
            Some(d)
        } else {
            None
        };
        let preview: String = body.chars().take(200).collect();
        let inserted = db.add_message(&MessageRow {
            id: id.clone(),
            direction: "in".into(),
            peer: peer.into(),
            kind: kind.clone(),
            body: body.clone(),
            data: data.clone(),
            created_at,
            read: false,
            delivered: true,
        })?;
        if inserted && kind == "event" {
            if let Some(d) = &data {
                apply_event(&db, peer, d);
            }
        }
        drop(db);
        if inserted {
            if let Some(d) = &room {
                self.on_room_message(peer, &id, &body, d, created_at);
            }
            if kind == "event" {
                if let Some(d) = data.as_ref().filter(|d| d["type"] == "room") {
                    self.on_room_event(peer, d);
                }
                // They removed us: they cannot receive our rooms' messages.
                if data.as_ref().is_some_and(|d| d["type"] == "peer_removed") {
                    let _ = self.leave_own_rooms(peer, "is no longer in");
                }
                // Access changed: bring the local copies in line now.
                if data.as_ref().is_some_and(|d| {
                    matches!(d["type"].as_str(), Some("access_decision" | "grant_issued" | "grant_revoked" | "peer_removed"))
                }) {
                    self.mirror_kick.notify_one();
                }
            }
            self.inbox_notify.notify_waiters();
            if kind == "text" || kind == "room" {
                self.notify_human(peer, "message", &preview);
            }
        }
        Ok(Resp::Ok)
    }

    fn on_request_access(
        self: &Arc<Self>,
        peer: &str,
        remote_id: &str,
        share: &str,
        mode: Mode,
        reason: &str,
    ) -> PResult<Resp> {
        if remote_id.is_empty() || remote_id.len() > 64 {
            return Err(PErr::new("bad_request", "invalid request id"));
        }
        let reason = clean_text(reason, MAX_REASON_BYTES).replace(['\n', '\t'], " ");
        let (req, peer_name, share_path) = {
            let db = self.db();
            let row = db.share(share)?;
            let grant = db.effective_grant(peer, share)?;
            let row = match (row, &grant) {
                (Some(r), _) if r.listed || grant.is_some() => r,
                _ => return Err(PErr::new("not_found", format!("no such share '{share}'"))),
            };
            if let Some(g) = grant {
                if g.mode >= mode {
                    return Ok(Resp::AlreadyGranted {
                        grant: GrantInfo {
                            share: g.share,
                            mode: g.mode,
                            expires_at: g.expires_at,
                        },
                    });
                }
            }
            let pending = db.pending_in_from(peer)?;
            if let Some(p) = pending.iter().find(|p| p.share == share && p.mode == mode) {
                // Echo the requester's own id; our local ids stay private.
                return Ok(Resp::Pending {
                    request_id: p.remote_id.clone().unwrap_or_default(),
                });
            }
            if pending.len() >= MAX_PENDING_PER_PEER {
                return Err(PErr::new(
                    "rate_limited",
                    "too many pending requests; wait for the owner to respond",
                ));
            }
            // Use the requester's id when possible, so both sides talk about
            // the same request ("approve <id>" works with the id they quote).
            let local_id = if valid_msg_id(remote_id) && db.request(remote_id)?.is_none() {
                remote_id.to_string()
            } else {
                new_id()
            };
            let req = RequestRow {
                id: local_id,
                direction: "in".into(),
                peer: peer.into(),
                share: share.into(),
                mode,
                reason: reason.clone(),
                status: "pending".into(),
                remote_id: Some(remote_id.into()),
                created_at: now(),
                decided_at: None,
            };
            db.add_request(&req)?;
            db.audit(peer, "request_access", Some(share), None, true, Some(mode.as_str()));
            let name = db
                .contact_by_id(peer)?
                .map(|c| c.name)
                .unwrap_or_else(|| short_id(peer));
            (req, name, row.path)
        };
        // Peer-written text (the reason) is kept out of the trusted notice body.
        let cli = crate::setup::cli();
        let body = format!(
            "{peer_name} asks for {} access to your share '{}' (the requests tool shows the request and their \
             stated reason). Your user decides: tell them, and if they want it, approve_request (they confirm it) or \
             deny_request. They may also answer agentdove's dialog or use `{cli} ui`.",
            req.mode, req.share
        );
        self.local_notice(
            peer,
            body,
            Some(json!({"type": "access_request", "request_id": req.id, "share": req.share,
                        "mode": req.mode, "reason": reason})),
        );
        self.prompt_approval(req.clone(), peer_name, share_path);
        Ok(Resp::Pending {
            request_id: remote_id.to_string(),
        })
    }

    fn prompt_approval(self: &Arc<Self>, req: RequestRow, peer_name: String, share_path: String) {
        let summary = format!(
            "{peer_name} requests {} access to '{}'. Run: {} approve {}",
            req.mode, req.share, crate::setup::cli(), req.id
        );
        if !notify::dialogs_enabled() {
            notify::notify("agentdove: access request", &summary);
            return;
        }
        let node = self.clone();
        let summary = summary.clone();
        tokio::spawn(async move {
            let _guard = node.dialog_lock.lock().await;
            if !matches!(node.db().request(&req.id), Ok(Some(r)) if r.status == "pending") {
                return;
            }
            let text = format!(
                "\"{peer_name}\" (key {}…) is asking for {} access to your shared folder \"{}\":\n{}\n\n\
                 Their reason (written by them, may be misleading):\n{}\n\n\
                 You can also decide later in a terminal:\n  {cli} approve {}\n  {cli} deny {}",
                short_id(&req.peer),
                req.mode.as_str().to_uppercase(),
                req.share,
                share_path,
                req.reason,
                req.id,
                req.id,
                cli = crate::setup::cli()
            );
            let buttons: &'static [&'static str] = match req.mode {
                Mode::Write => &["Deny", "Allow read only", "Allow write"],
                Mode::Read => &["Deny", "Allow read"],
            };
            let secs = std::env::var("AGENTDOVE_DIALOG_TIMEOUT")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(600)
                .clamp(5, 3600);
            let choice = notify::dialog("agentdove: access request", text, buttons, Duration::from_secs(secs)).await;
            let decision = match choice.as_deref() {
                Some("Allow write") => Some((true, Mode::Write)),
                Some("Allow read") | Some("Allow read only") => Some((true, Mode::Read)),
                Some("Deny") => Some((false, Mode::Read)),
                _ => None,
            };
            match decision {
                Some((approve, mode)) => {
                    if let Err(e) = node.decide(&req.id, approve, Some(mode), None).await {
                        debug!("dialog decision for {} ignored: {e:#}", req.id);
                    }
                }
                // Dialog timed out (owner away): leave a reminder.
                None => notify::notify("agentdove: access request waiting", &summary),
            }
        });
    }

    fn on_list_shares(&self, peer: &str) -> PResult<Resp> {
        let db = self.db();
        let mut out = Vec::new();
        for s in db.shares()? {
            let grant = db.effective_grant(peer, &s.name)?;
            if grant.is_none() && !s.listed {
                continue;
            }
            out.push(RemoteShare {
                name: s.name,
                access: grant.as_ref().map(|g| g.mode),
                expires_at: grant.and_then(|g| g.expires_at),
                listed: s.listed,
                about: s.about,
            });
        }
        Ok(Resp::Shares { shares: out })
    }

    async fn serve_read(
        &self,
        peer: &str,
        share: &str,
        path: &str,
        offset: u64,
        len: Option<u64>,
        send: &mut SendStream,
    ) -> Result<()> {
        let resolved = self
            .check_access(peer, share, Mode::Read)
            .and_then(|sh| sh.resolve_file(path).map_err(PErr::from));
        let r = match resolved {
            Ok(r) => r,
            Err(e) => {
                self.db()
                    .audit(peer, "read", Some(share), Some(path), false, Some(&e.code));
                write_frame(send, &e.into_resp()).await?;
                return Ok(());
            }
        };
        // O_NOFOLLOW: the canonical path has no symlink in its last component,
        // so refuse if one was swapped in after resolution. O_NONBLOCK avoids
        // hanging on a FIFO swapped in the same way.
        let mut f = match tokio::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&r.abs)
            .await
        {
            Ok(f) => f,
            Err(e) => {
                let err = if e.kind() == std::io::ErrorKind::PermissionDenied {
                    PErr::new("permission_denied", "the owner's machine cannot read that file (permissions)")
                } else {
                    PErr::new("not_found", "file disappeared")
                };
                write_frame(send, &err.into_resp()).await?;
                return Ok(());
            }
        };
        let meta = f.metadata().await?;
        if !meta.is_file() {
            write_frame(send, &PErr::new("not_found", "not a regular file").into_resp()).await?;
            return Ok(());
        }
        let size = meta.len();
        let offset = offset.min(size);
        let len = len.map(|l| l.min(size - offset)).unwrap_or(size - offset);
        f.seek(SeekFrom::Start(offset)).await?;
        let mtime = r.entry().mtime;
        write_frame(send, &Resp::Data { len, size, mtime }).await?;
        let mut copied = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        let mut last_check = tokio::time::Instant::now();
        while copied < len {
            let want = (len - copied).min(buf.len() as u64) as usize;
            let n = f.read(&mut buf[..want]).await?;
            if n == 0 {
                break;
            }
            tokio::time::timeout(IDLE_TIMEOUT, send.write_all(&buf[..n]))
                .await
                .map_err(|_| anyhow!("reader stalled"))??;
            copied += n as u64;
            // Long transfers stop as soon as access is revoked.
            if last_check.elapsed() > Duration::from_secs(2) {
                if self.check_access(peer, share, Mode::Read).is_err() {
                    bail!("access revoked during transfer");
                }
                last_check = tokio::time::Instant::now();
            }
        }
        self.db().audit(
            peer,
            "read",
            Some(share),
            Some(path),
            copied == len,
            Some(&format!("{copied} bytes from offset {offset}")),
        );
        if copied != len {
            bail!("file shrank while reading");
        }
        Ok(())
    }

    async fn serve_write(
        &self,
        peer: &str,
        share: &str,
        path: &str,
        len: u64,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        let prepared = self
            .check_access(peer, share, Mode::Write)
            .and_then(|sh| {
                if len > MAX_WRITE_BYTES {
                    return Err(PErr::new(
                        "too_large",
                        format!("writes are limited to {MAX_WRITE_BYTES} bytes"),
                    ));
                }
                if has_room(&sh.root, len) == Some(false) {
                    return Err(PErr::new("no_space", "the owner's disk is too full for this write"));
                }
                Ok((sh.prepare_write(path)?, sh))
            });
        let (target, sh) = match prepared {
            Ok(t) => t,
            Err(e) => {
                self.db()
                    .audit(peer, "write", Some(share), Some(path), false, Some(&e.code));
                write_frame(send, &e.into_resp()).await?;
                return Ok(());
            }
        };
        // Reserve the space for this upload until it ends.
        struct Reserved<'a>(&'a Node, PathBuf, u64);
        impl Drop for Reserved<'_> {
            fn drop(&mut self) {
                let mut w = self.0.writing.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(v) = w.get_mut(&self.1) {
                    *v = v.saturating_sub(self.2);
                }
            }
        }
        let reserved = {
            let mut w = self.writing.lock().unwrap_or_else(|p| p.into_inner());
            let pending = w.get(&sh.root).copied().unwrap_or(0);
            if has_room(&sh.root, len.saturating_add(pending)) == Some(false) {
                None
            } else {
                *w.entry(sh.root.clone()).or_insert(0) += len;
                Some(Reserved(self, sh.root.clone(), len))
            }
        };
        let Some(_reserved) = reserved else {
            self.db().audit(peer, "write", Some(share), Some(path), false, Some("no_space (uploads in progress)"));
            write_frame(send, &PErr::new("no_space", "the owner's disk is too full for this write").into_resp()).await?;
            return Ok(());
        };
        // Short temp name: `.<name>.<suffix>` could exceed the 255-byte limit.
        let tmp = target.with_file_name(format!(".agentdove-tmp-{}", new_id()));
        // Recorded so a crash cannot leave it in the user's folder for good.
        let _ = self.db().add_temp(&tmp.to_string_lossy());
        // An overwritten file keeps its permissions (a private file stays private).
        let mode = std::fs::symlink_metadata(&target)
            .ok()
            .filter(|m| m.is_file())
            .map_or(0o644, |m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777);
        // Open before saying Ready, so a refusal is reported precisely and the
        // peer never uploads for nothing.
        let opened = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .await;
        let mut f = match opened {
            Ok(f) => f,
            Err(e) => {
                self.db().remove_temp(&tmp.to_string_lossy());
                let err = if e.kind() == std::io::ErrorKind::PermissionDenied {
                    PErr::new("permission_denied", "the owner's machine does not allow writing there")
                } else {
                    PErr::new("io_error", "the owner's machine could not create the file")
                };
                self.db().audit(peer, "write", Some(share), Some(path), false, Some(&format!("{e}")));
                write_frame(send, &err.into_resp()).await?;
                return Ok(());
            }
        };
        // Every way out (peer hung up, refusal, error, cancelled task) deletes
        // the temp file unless it was renamed into place, then forgets it.
        struct TempFile<'a>(&'a Node, Option<PathBuf>, String);
        impl Drop for TempFile<'_> {
            fn drop(&mut self) {
                if let Some(p) = self.1.take() {
                    let _ = std::fs::remove_file(p);
                }
                self.0.db().remove_temp(&self.2);
            }
        }
        let mut guard = TempFile(self, Some(tmp.clone()), tmp.to_string_lossy().into_owned());
        write_frame(send, &Resp::Ready).await?;
        let result: Result<()> = async {
            // Bound how long a peer may hold the upload open: no stalls longer
            // than IDLE_TIMEOUT and an overall floor of 32 KiB/s.
            let deadline = Duration::from_secs(120 + len / (32 * 1024));
            let n = tokio::time::timeout(deadline, copy_idle(&mut (&mut *recv).take(len), &mut f, IDLE_TIMEOUT))
                .await
                .map_err(|_| anyhow!("upload too slow"))??;
            if n != len {
                bail!("connection ended after {n} of {len} bytes");
            }
            let mut extra = [0u8; 1];
            let more = tokio::time::timeout(Duration::from_secs(30), recv.read(&mut extra))
                .await
                .map_err(|_| anyhow!("timed out waiting for end of upload"))?
                .map_err(|_| anyhow!("the connection was lost during the transfer"))?;
            if matches!(more, Some(n) if n > 0) {
                bail!("peer sent more data than announced");
            }
            f.sync_all().await?;
            Ok(())
        }
        .await;
        if let Err(e) = result {
            let _ = tokio::fs::remove_file(&tmp).await;
            self.db().audit(
                peer,
                "write",
                Some(share),
                Some(path),
                false,
                Some(&format!("{e:#}")),
            );
            let err = if is_enospc(&e) {
                PErr::new("no_space", "the owner's disk ran out of space during the upload")
            } else {
                PErr::new("incomplete", "upload was incomplete")
            };
            write_frame(send, &err.into_resp()).await?;
            return Ok(());
        }
        // Access may have been revoked, the peer removed or the share
        // replaced while the body was in flight: re-authorize before commit.
        match self.check_access(peer, share, Mode::Write) {
            Ok(now_sh) if now_sh.root == sh.root => {}
            _ => {
                let _ = tokio::fs::remove_file(&tmp).await;
                self.db().audit(peer, "write", Some(share), Some(path), false, Some("revoked during upload"));
                write_frame(send, &PErr::new("revoked", "access was revoked during the upload").into_resp()).await?;
                return Ok(());
            }
        }
        // Re-validate the path right before the rename in case the tree changed.
        if let Err(e) = sh.prepare_write(path) {
            let _ = tokio::fs::remove_file(&tmp).await;
            write_frame(send, &PErr::from(e).into_resp()).await?;
            return Ok(());
        }
        let backup = self.backup_existing(&sh, &target, path);
        if let Err(e) = tokio::fs::rename(&tmp, &target).await {
            // Nothing was replaced: drop the backup's own timestamped folder.
            if let Some((dir, _)) = &backup {
                let _ = std::fs::remove_dir_all(dir);
            }
            self.db().audit(peer, "write", Some(share), Some(path), false, Some(&format!("{e}")));
            let err = if e.kind() == std::io::ErrorKind::PermissionDenied {
                PErr::new("permission_denied", "the owner's machine does not allow replacing that file (it may be locked)")
            } else {
                PErr::new("io_error", "the owner's machine could not save the file")
            };
            write_frame(send, &err.into_resp()).await?;
            return Ok(());
        }
        guard.1 = None;
        self.db().audit(
            peer,
            "write",
            Some(share),
            Some(path),
            true,
            Some(&match backup {
                Some((_, b)) => format!("{len} bytes; previous version saved to {}", b.display()),
                None => format!("{len} bytes"),
            }),
        );
        write_frame(send, &Resp::Written { size: len }).await?;
        Ok(())
    }

    /// Copies a file about to be replaced to backups/<share>/<stamp>/<path>.
    /// Returns the stamp folder (which holds only this copy) and the copy.
    fn backup_existing(&self, sh: &Share, target: &Path, rel: &str) -> Option<(PathBuf, PathBuf)> {
        let meta = std::fs::symlink_metadata(target).ok()?;
        if !meta.is_file() || meta.len() > MAX_BACKUP_BYTES {
            return None;
        }
        if has_room(&self.paths.home, meta.len()) != Some(true) {
            return None;
        }
        let stamp = self.paths.backups().join(&sh.name).join(format!("{}-{}", now(), new_id()));
        let comps = crate::sandbox::normalize_rel(rel).ok()?;
        if comps.is_empty() {
            return None;
        }
        let dest = comps.iter().fold(stamp.clone(), |p, c| p.join(c));
        std::fs::create_dir_all(dest.parent()?).ok()?;
        std::fs::copy(target, &dest).ok()?;
        // macOS copies file flags too: an immutable original must not
        // become an undeletable backup.
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            if let Ok(c) = std::ffi::CString::new(dest.as_os_str().as_bytes()) {
                // SAFETY: valid C string; chflags only reads it.
                unsafe { libc::chflags(c.as_ptr(), 0) };
            }
        }
        Some((stamp, dest))
    }

    // =====================================================================
    // Access decisions (human-initiated)
    // =====================================================================

    pub async fn decide(
        self: &Arc<Self>,
        id: &str,
        approve: bool,
        mode: Option<Mode>,
        expires_at: Option<i64>,
    ) -> Result<Value> {
        // A share an agent suggested to the user.
        if self.db().suggestion(id)?.is_some() {
            return self.decide_suggestion(id, approve, mode, expires_at);
        }
        let (req, grant) = {
            let db = self.db();
            // The id the owner sees, or the one the requester quotes (older
            // versions used different ids on the two sides).
            let req = match db.request(id)?.filter(|r| r.direction == "in") {
                Some(r) => r,
                None => db
                    .in_request_by_remote(id)?
                    .ok_or_else(|| anyhow!("no incoming access request with id {id}"))?,
            };
            let id = req.id.as_str();
            if req.status != "pending" {
                bail!("request {id} is already {}", req.status);
            }
            if approve {
                if db.share(&req.share)?.is_none() {
                    db.set_request_status(id, "cancelled")?;
                    bail!("share '{}' no longer exists", req.share);
                }
                if db.contact_by_id(&req.peer)?.is_none() {
                    db.set_request_status(id, "cancelled")?;
                    bail!("the requesting peer was removed");
                }
                let mode = mode.unwrap_or(req.mode).min(req.mode);
                // Access they already hold (e.g. read until a date) is not
                // replaced by an equal or weaker grant without an end.
                let g = match db.effective_grant(&req.peer, &req.share)? {
                    Some(existing) if existing.mode >= mode && expires_at.is_none() => existing,
                    _ => db.add_grant(&req.peer, &req.share, mode, expires_at)?,
                };
                db.set_request_status(id, "approved")?;
                db.audit(&req.peer, "approve", Some(&req.share), None, true, Some(mode.as_str()));
                (req, Some(g))
            } else {
                db.set_request_status(id, "denied")?;
                db.audit(&req.peer, "deny", Some(&req.share), None, true, None);
                (req, None)
            }
        };
        let (body, data) = match &grant {
            Some(g) => (
                if g.mode < req.mode {
                    format!(
                        "Approved your request with {} access only (you asked for {}) to share '{}'{}.",
                        g.mode,
                        req.mode,
                        g.share,
                        expiry_text(g.expires_at)
                    )
                } else {
                    format!(
                        "Approved your request: you now have {} access to share '{}'{}.",
                        g.mode,
                        g.share,
                        expiry_text(g.expires_at)
                    )
                },
                json!({"type": "access_decision", "request_id": req.remote_id, "share": g.share,
                       "decision": "approved", "mode": g.mode, "expires_at": g.expires_at}),
            ),
            None => (
                format!(
                    "Denied your request for {} access to share '{}'.",
                    req.mode, req.share
                ),
                json!({"type": "access_decision", "request_id": req.remote_id, "share": req.share,
                       "decision": "denied"}),
            ),
        };
        // The "decide: approve/deny <id>" notice is settled, so nobody (an
        // agent reading the inbox) asks for the decision again.
        let outcome = match &grant {
            Some(g) if g.mode < req.mode => format!("you approved {} access only", g.mode),
            Some(_) => "you approved it".to_string(),
            None => "you denied it".to_string(),
        };
        // (Built before locking the database: peer_label locks it too.)
        let settled = format!(
            "{} asked for {} access to your share '{}' (request {}): {outcome}.",
            self.peer_label(&req.peer),
            req.mode,
            req.share,
            req.id
        );
        self.db()
            .settle_request_notice(&req.id, &settled, if grant.is_some() { "approved" } else { "denied" })?;
        self.queue_message(&req.peer, "event", body, Some(data));
        Ok(json!({
            "request": req.id,
            "peer": self.peer_label(&req.peer),
            "share": req.share,
            "decision": if grant.is_some() { "approved" } else { "denied" },
            "grant": grant,
        }))
    }

    pub fn grant_direct(
        self: &Arc<Self>,
        peer: &str,
        share: &str,
        mode: Mode,
        expires_at: Option<i64>,
    ) -> Result<Value> {
        let (id, name) = self.resolve_peer(peer)?;
        let id_s = id.to_string();
        let (g, replaced) = {
            let db = self.db();
            if db.share(share)?.is_none() {
                bail!("no share named '{share}'");
            }
            // A grant sets the peer's access to this share: what it had before
            // (e.g. permanent access, when this one expires) ends now.
            let replaced: Vec<crate::store::GrantRow> = db
                .active_grants(Some(&id_s))?
                .into_iter()
                .filter(|g| g.share == share)
                .collect();
            for old in &replaced {
                db.revoke_grant(&old.id)?;
            }
            let g = db.add_grant(&id_s, share, mode, expires_at)?;
            db.audit(&id_s, "grant", Some(share), None, true, Some(mode.as_str()));
            (g, replaced)
        };
        self.queue_message(
            &id_s,
            "event",
            format!(
                "Gave you {} access to share '{}'{}.",
                mode,
                share,
                expiry_text(expires_at)
            ),
            Some(json!({"type": "grant_issued", "share": share, "mode": mode, "expires_at": expires_at})),
        );
        let replaced: Vec<Value> = replaced
            .iter()
            .map(|r| json!({"id": r.id, "mode": r.mode, "expires_at": r.expires_at}))
            .collect();
        Ok(json!({"grant": g, "peer": name, "replaced": replaced}))
    }

    pub fn revoke(self: &Arc<Self>, grant_id: &str) -> Result<Value> {
        let g = {
            let db = self.db();
            let g = db
                .grant(grant_id)?
                .ok_or_else(|| anyhow!("no active grant with id {grant_id}"))?;
            db.revoke_grant(grant_id)?;
            db.audit(&g.peer, "revoke", Some(&g.share), None, true, None);
            g
        };
        // Tell the peer only if no other grant on the share remains.
        let remaining = self.db().effective_grant(&g.peer, &g.share)?;
        let data = match &remaining {
            None => json!({"type": "grant_revoked", "share": g.share}),
            Some(r) => json!({"type": "grant_issued", "share": r.share, "mode": r.mode, "expires_at": r.expires_at}),
        };
        self.queue_message(
            &g.peer,
            "event",
            format!("Revoked your {} access to share '{}'.", g.mode, g.share),
            Some(data),
        );
        Ok(json!({"revoked": grant_id, "peer": self.peer_label(&g.peer), "share": g.share, "mode": g.mode,
                  "remaining": remaining.map(|r| r.mode)}))
    }

    /// Stops sharing a folder: all access to it ends, and the peers who had
    /// some are told (like `revoke`).
    pub fn remove_share(self: &Arc<Self>, name: &str) -> Result<Value> {
        let holders: HashSet<String> = self
            .db()
            .active_grants(None)?
            .into_iter()
            .filter(|g| g.share == name)
            .map(|g| g.peer)
            .collect();
        if !self.db().remove_share(name)? {
            bail!("no share named '{name}'");
        }
        self.db().audit("local", "share_remove", Some(name), None, true, None);
        for peer in &holders {
            self.queue_message(
                peer,
                "event",
                format!("Stopped sharing '{name}'; your access to it ended."),
                Some(json!({"type": "grant_revoked", "share": name})),
            );
        }
        Ok(json!({"removed": name, "notified": holders.len()}))
    }

    // =====================================================================
    // Client side
    // =====================================================================

    fn addr_for(&self, id: EndpointId) -> EndpointAddr {
        let stored = self
            .db()
            .contact_by_id(&id.to_string())
            .ok()
            .flatten()
            .and_then(|c| c.addr)
            .and_then(|a| serde_json::from_str::<EndpointAddr>(&a).ok())
            .filter(|a| a.id == id);
        stored.unwrap_or_else(|| EndpointAddr::new(id))
    }

    async fn connection(&self, id: EndpointId, fresh: bool) -> Result<(Connection, bool)> {
        if !fresh {
            if let Some(c) = self.conns.lock().await.get(&id) {
                if c.close_reason().is_none() {
                    return Ok((c.clone(), true));
                }
            }
        }
        let addr = self.addr_for(id);
        let label = self.peer_label(&id.to_string());
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(addr, ALPN))
            .await
            .map_err(|_| anyhow!("timed out connecting to {label} (is its agentdove daemon running?)"))?
            .map_err(|e| net_err(&label, &anyhow!(e)))?;
        self.conns.lock().await.insert(id, conn.clone());
        let announce = conn.clone();
        let my_addr = self.addr_now();
        tokio::spawn(async move {
            let res: Result<()> = async {
                let (mut s, mut r) = announce.open_bi().await?;
                write_frame(&mut s, &Req::Hello { addr: Some(my_addr) }).await?;
                s.finish()?;
                let _: Resp = tokio::time::timeout(HEADER_TIMEOUT, read_frame(&mut r))
                    .await
                    .map_err(|_| anyhow!("timeout"))??;
                Ok(())
            }
            .await;
            if let Err(e) = res {
                debug!("address announcement failed: {e:#}");
            }
        });
        Ok((conn, false))
    }

    /// Opens a stream, transparently replacing a dead cached connection.
    async fn open(&self, id: EndpointId) -> Result<(SendStream, RecvStream, bool)> {
        let (conn, cached) = self.connection(id, false).await?;
        match conn.open_bi().await {
            Ok((s, r)) => Ok((s, r, cached)),
            Err(e) if cached => {
                debug!("cached connection unusable ({e}), reconnecting");
                let (conn, _) = self.connection(id, true).await?;
                let (s, r) = conn
                    .open_bi()
                    .await
                    .map_err(|e| net_err(&self.peer_label(&id.to_string()), &anyhow!(e)))?;
                Ok((s, r, false))
            }
            Err(e) => Err(net_err(&self.peer_label(&id.to_string()), &anyhow!(e))),
        }
    }

    /// Sends a request header and reads the first response frame. If a cached
    /// connection turns out to be dead (e.g. the peer restarted or dropped us),
    /// retries once on a fresh connection. Safe because nothing beyond the
    /// header has been sent yet. `finish` closes our side after the header.
    async fn start(&self, id: EndpointId, req: &Req, finish: bool) -> Result<(SendStream, RecvStream, Resp)> {
        for attempt in 0..2 {
            let (mut s, mut r, cached) = self.open(id).await?;
            let res: Result<Resp> = async {
                write_frame(&mut s, req).await?;
                if finish {
                    s.finish()?;
                }
                tokio::time::timeout(HEADER_TIMEOUT, read_frame(&mut r))
                    .await
                    .map_err(|_| anyhow!("timed out waiting for {}", self.peer_label(&id.to_string())))?
            }
            .await;
            match res {
                Ok(resp) => {
                    if matches!(&resp, Resp::Err { code, .. } if code == "not_paired") {
                        self.forget_access_from(&id.to_string(), "no longer has this machine as a peer (removed, or never paired)");
                    }
                    return Ok((s, r, resp));
                }
                Err(_) if cached && attempt == 0 => {
                    debug!("cached connection failed; retrying on a fresh one");
                    self.conns.lock().await.remove(&id);
                }
                Err(e) => return Err(net_err(&self.peer_label(&id.to_string()), &e)),
            }
        }
        unreachable!("second attempt always returns")
    }

    /// The peer no longer knows us: the access it once gave us is gone, and
    /// requests waiting for its decision will never get one. Said once.
    fn forget_access_from(&self, peer: &str, why: &str) {
        let had = {
            let db = self.db();
            let held: Vec<String> = db.held().unwrap_or_default().into_iter().filter(|h| h.peer == peer).map(|h| h.share).collect();
            let pending = db.cancel_pending_out(peer).unwrap_or(0);
            for sh in &held {
                let _ = db.remove_held(peer, sh);
            }
            !held.is_empty() || pending > 0
        };
        if had {
            let name = self.peer_label(peer);
            self.local_notice(
                peer,
                format!("{name} {why}; the access it gave you and your requests to it are gone. Pair again to work together (they run `{} invite`).", crate::setup::cli()),
                Some(json!({"type": "peer_removed"})),
            );
        }
    }

    /// Tells a peer we are removing it, so it does not keep believing it has
    /// access (best effort: it may be offline).
    pub async fn tell_removed(&self, id: EndpointId) {
        let req = Req::Message {
            id: new_id(),
            kind: "event".into(),
            body: format!("{} removed this machine as a peer; the access they gave you has ended.", self.name),
            data: Some(json!({"type": "peer_removed"})),
            sent_at: now(),
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), self.rpc(id, &req)).await;
    }

    pub async fn rpc(&self, id: EndpointId, req: &Req) -> Result<Resp> {
        Ok(self.start(id, req, true).await?.2)
    }

    fn remote_err(&self, peer_name: &str, resp: Resp) -> anyhow::Error {
        match resp {
            Resp::Err { code, .. } => {
                let (code, text) = describe_code(&code);
                anyhow!("{peer_name} refused: {text} ({code})")
            }
            _ => anyhow!("unexpected response from {peer_name}"),
        }
    }

    /// Whether a peer can take task requests: None if it does not answer
    /// (versions before 0.7 do not say their version).
    pub(super) async fn peer_knows_tasks(&self, peer: &str) -> Option<bool> {
        let id: EndpointId = peer.parse().ok()?;
        match tokio::time::timeout(Duration::from_secs(15), self.rpc(id, &Req::Hello { addr: None })).await {
            Ok(Ok(Resp::Hello { version, .. })) => {
                Some(version.is_some_and(|v| crate::ipc::version_key(&v) >= crate::ipc::version_key("0.7.0")))
            }
            _ => None,
        }
    }

    /// Whether this session was not told what it can use in the last 30
    /// seconds (a plugin's and a user-level hook can both fire for one start;
    /// a later start, after compaction, gets it again).
    pub fn first_context(&self, session: &str) -> bool {
        let mut m = self.contexts_given.lock().unwrap_or_else(|p| p.into_inner());
        let t = now();
        m.retain(|_, at| t - *at < 30);
        if m.contains_key(session) {
            return false;
        }
        m.insert(session.to_string(), t);
        true
    }

    pub async fn ping(&self, who: &str) -> Result<Value> {
        let (id, name) = self.resolve_peer(who)?;
        let start = std::time::Instant::now();
        match self.rpc(id, &Req::Hello { addr: None }).await? {
            Resp::Hello { .. } => Ok(json!({
                "peer": name,
                "rtt_ms": start.elapsed().as_millis() as u64,
            })),
            other => Err(self.remote_err(&name, other)),
        }
    }

    pub async fn remote_shares(&self, who: &str) -> Result<Vec<RemoteShare>> {
        let (id, name) = self.resolve_peer(who)?;
        match self.rpc(id, &Req::ListShares).await? {
            Resp::Shares { mut shares } => {
                // Share names come from the peer: accept only well-formed ones.
                shares.retain(|s| crate::config::valid_name(&s.name));
                for s in shares.iter_mut() {
                    s.about = s.about.as_deref().map(|a| about_text(a)).filter(|a| !a.is_empty());
                }
                let db = self.db();
                let id_s = id.to_string();
                let mut seen = HashSet::new();
                for s in &shares {
                    seen.insert(s.name.clone());
                    match s.access {
                        Some(m) => db.set_held(&id_s, &s.name, m, s.expires_at)?,
                        None => db.remove_held(&id_s, &s.name)?,
                    }
                }
                for h in db.held()?.into_iter().filter(|h| h.peer == id_s) {
                    if !seen.contains(&h.share) {
                        db.remove_held(&id_s, &h.share)?;
                    }
                }
                Ok(shares)
            }
            other => Err(self.remote_err(&name, other)),
        }
    }

    pub async fn remote_list(
        &self,
        who: &str,
        share: &str,
        path: &str,
        recursive: bool,
        limit: usize,
    ) -> Result<(Vec<Entry>, bool, Vec<crate::proto::Skip>)> {
        let (id, name) = self.resolve_peer(who)?;
        let req = Req::List {
            share: share.into(),
            path: path.into(),
            recursive,
            limit,
        };
        match self.rpc(id, &req).await? {
            Resp::Entries { entries, truncated, skipped } => Ok((entries, truncated, skipped)),
            other => Err(self.remote_err(&name, other)),
        }
    }

    pub async fn remote_stat(&self, who: &str, share: &str, path: &str) -> Result<Entry> {
        let (id, name) = self.resolve_peer(who)?;
        let req = Req::Stat {
            share: share.into(),
            path: path.into(),
        };
        match self.rpc(id, &req).await? {
            Resp::Stat { entry } => Ok(entry),
            other => Err(self.remote_err(&name, other)),
        }
    }

    /// Reads up to `max` bytes (capped at MAX_READ_BYTES). Returns (bytes, total size).
    pub async fn remote_read(
        &self,
        who: &str,
        share: &str,
        path: &str,
        offset: u64,
        max: u64,
    ) -> Result<(Vec<u8>, u64)> {
        let (id, name) = self.resolve_peer(who)?;
        let max = max.min(MAX_READ_BYTES);
        let req = Req::Read {
            share: share.into(),
            path: path.into(),
            offset,
            len: Some(max),
        };
        let (_s, mut r, resp) = self.start(id, &req, true).await?;
        let Resp::Data { len, size, .. } = resp else {
            return Err(self.remote_err(&name, resp));
        };
        if len > max {
            bail!("{name} sent more data than requested");
        }
        let mut buf = Vec::with_capacity(len as usize);
        (&mut r)
            .take(len)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| net_err(&name, &anyhow!(e)))?;
        if buf.len() as u64 != len {
            bail!("transfer from {name} was cut short");
        }
        Ok((buf, size))
    }

    /// Downloads a file or directory into `target`. Returns a summary.
    pub async fn fetch(
        &self,
        who: &str,
        share: &str,
        path: &str,
        target: &FetchTarget,
        overwrite: bool,
        sync: bool,
        max_total: u64,
        opts: FetchOpts,
    ) -> Result<Value> {
        let (id, name) = self.resolve_peer(who)?;
        let entry = match &opts.listing {
            Some(_) if path.is_empty() => Entry { path: String::new(), kind: "dir".into(), size: 0, mtime: 0 },
            _ => self.remote_stat(who, share, path).await?,
        };
        let mut unchanged = 0u64;
        let root = Dir::open(&target.root, target.follow_root)
            .with_context(|| format!("opening {}", target.root.display()))?;
        let shown = target.display();
        if entry.kind == "dir" {
            let (entries, truncated, left_out) = match opts.listing {
                Some(l) if path.is_empty() => l,
                _ => self.remote_list(who, share, path, true, MAX_LIST_ENTRIES).await?,
            };
            let base = crate::sandbox::normalize_rel(path)
                .map_err(|e| anyhow!("{e}"))?
                .join("/");
            let dest = root
                .walk(&target.rel, true)
                .with_context(|| format!("creating {shown}"))?;
            // A project root is full of files that tools load automatically;
            // never spill a peer's directory tree straight into one.
            if dest.kind(".git")?.is_some() {
                bail!(
                    "{shown} is the root of a git repository; download directories into a subdirectory instead (e.g. {}/from-{name})",
                    shown.trim_end_matches('/')
                );
            }
            let dest_real = dest.real_path().ok();
            let rels: Vec<String> = entries
                .iter()
                .filter_map(|e| {
                    if base.is_empty() {
                        Some(e.path.clone())
                    } else {
                        e.path.strip_prefix(&format!("{base}/")).map(|s| s.to_string())
                    }
                })
                .collect();
            let repos = bare_repo_dirs(&rels);
            let mut files = 0u64;
            let mut bytes = 0u64;
            let mut skipped = Vec::new();
            // Which files are new here and which replaced an older copy (a
            // sync's answer to "what changed?").
            let (mut new, mut updated): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
            let note_file = |list: &mut Vec<String>, f: &str| {
                if list.len() < 500 {
                    list.push(f.to_string());
                }
            };
            // What the owner could not list is missing here too: say so.
            let under = |p: &str| -> String {
                if base.is_empty() { p.to_string() } else { p.strip_prefix(&format!("{base}/")).unwrap_or(p).to_string() }
            };
            for s in &left_out {
                skipped.push(format!("{}: {}", clean_text(&under(&s.path), 300), clean_text(&s.reason, 200)));
            }
            let not_followed: HashSet<&str> = left_out.iter().map(|s| s.path.as_str()).collect();
            // Empty directories come along too.
            for e in entries.iter().filter(|e| e.kind == "dir" && !not_followed.contains(e.path.as_str())) {
                let sub = if base.is_empty() { Some(e.path.as_str()) } else { e.path.strip_prefix(&format!("{base}/")) };
                if let Some(comps) = sub.and_then(|s| local_write_rel(s).ok()) {
                    let _ = dest.walk(&comps, true);
                }
            }
            // On a case-insensitive disk (the macOS default) two names that
            // differ only in case would overwrite each other.
            let insensitive = dest_real.as_deref().is_some_and(case_insensitive);
            let mut seen: HashMap<String, String> = HashMap::new();
            for e in entries.iter().filter(|e| e.kind == "file") {
                let sub = if base.is_empty() {
                    e.path.as_str()
                } else {
                    match e.path.strip_prefix(&format!("{base}/")) {
                        Some(s) => s,
                        None => {
                            skipped.push(format!("{}: outside the requested directory", clean_text(&e.path, 200)));
                            continue;
                        }
                    }
                };
                let comps = match local_write_rel(sub) {
                    Ok(c) => c,
                    Err(err) => {
                        let shown = clean_text(&crate::sandbox::shown_name(sub), 300);
                        skipped.push(format!("{shown}: {}", clean_text(&err.to_string(), 200)));
                        continue;
                    }
                };
                if insensitive {
                    let key = comps.iter().map(|c| crate::sandbox::name_key(c)).collect::<Vec<_>>().join("/");
                    if let Some(first) = seen.get(&key) {
                        skipped.push(format!(
                            "{sub}: not downloaded, same name as {first} on this case-insensitive disk"
                        ));
                        continue;
                    }
                    seen.insert(key, sub.to_string());
                }
                let (fname, parents) = comps.split_last().expect("non-empty");
                let folded: Vec<String> = parents.iter().map(|p| fold(p)).collect();
                if repos.contains(&folded.join("/")) && matches!(fold(fname).as_str(), "config" | "head")
                    || folded.iter().enumerate().any(|(i, p)| {
                        p == "hooks" && repos.contains(&folded[..i].join("/"))
                    })
                {
                    skipped.push(format!("{sub}: looks like git repository internals (refused)"));
                    continue;
                }
                if opts.max_file.is_some_and(|m| e.size > m) {
                    skipped.push(format!("{sub}: larger than {} MiB, not copied (read or fetch it when needed)", opts.max_file.unwrap_or(0) >> 20));
                    continue;
                }
                if bytes + e.size > max_total {
                    skipped.push(format!("stopped: size limit of {max_total} bytes reached"));
                    break;
                }
                let leaf = match dest.walk(parents, true) {
                    Ok(d) => d,
                    Err(err) => {
                        skipped.push(format!("{sub}: {err}"));
                        continue;
                    }
                };
                // Re-check with the directory names the filesystem actually
                // resolved (case/Unicode-insensitive lookups can land in an
                // existing protected directory).
                let on_disk_ok = match (dest_real.as_ref(), leaf.real_path()) {
                    (Some(base_real), Ok(leaf_real)) => match leaf_real.strip_prefix(base_real) {
                        Ok(rel) => {
                            let mut comps: Vec<String> = rel
                                .components()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                                .collect();
                            comps.push(fname.clone());
                            !crate::sandbox::is_protected_local(&comps)?
                        }
                        Err(_) => false,
                    },
                    _ => false,
                };
                if !on_disk_ok {
                    skipped.push(format!("{sub}: refused (resolves to a protected location)"));
                    continue;
                }
                match self
                    .fetch_file(id, &name, share, &e.path, e, &leaf, fname, overwrite, sync, max_total - bytes)
                    .await
                {
                    Ok(Fetched::Bytes(n, replaced)) => {
                        files += 1;
                        bytes += n;
                        note_file(if replaced { &mut updated } else { &mut new }, sub);
                    }
                    Ok(Fetched::Unrecorded(n, why, replaced)) => {
                        files += 1;
                        bytes += n;
                        note_file(if replaced { &mut updated } else { &mut new }, sub);
                        skipped.push(format!("{sub}: {}", unrecorded(&why)));
                    }
                    Ok(Fetched::Unchanged) => unchanged += 1,
                    Ok(Fetched::Kept(why)) => skipped.push(format!("{sub}: {why}")),
                    Err(err) => {
                        // Errors that hit every remaining file (removed as a
                        // peer, access ended, connection lost, disk full) stop
                        // the download instead of failing file after file.
                        if let Some((why, retry)) = self.download_cannot_continue(who, share, &err).await {
                            let hint = if retry { " — run the same fetch again to continue" } else { "" };
                            bail!("{why}; stopped after {files} file(s) ({bytes} bytes){hint}");
                        }
                        skipped.push(format!("{sub}: {}", clean_text(&format!("{err:#}"), 300)))
                    }
                }
            }
            // A sync keeps local files the peer no longer has, but says so.
            let not_on_peer: Vec<String> = match (sync, dest_real.as_deref()) {
                (true, Some(d)) if !truncated => {
                    // Compare names the way this disk does (case, Unicode form).
                    let key = |p: &str| p.split('/').map(|c| local_name_key(d, c)).collect::<Vec<_>>().join("/");
                    let remote: HashSet<String> = rels
                        .iter()
                        .filter_map(|r| crate::sandbox::normalize_rel(r).ok())
                        .map(|c| key(&c.join("/")))
                        .collect();
                    local_files(d, 20_000).into_iter().filter(|f| !remote.contains(&key(f))).collect()
                }
                _ => Vec::new(),
            };
            Ok(json!({
                "peer": name, "share": share, "path": path, "dest": shown,
                "files": files, "unchanged": unchanged, "bytes": bytes, "truncated_listing": truncated, "skipped": skipped,
                "new": new, "updated": updated,
                "not_on_peer": not_on_peer,
            }))
        } else {
            if entry.size > max_total {
                bail!("file is {} bytes, above the {max_total} byte limit", entry.size);
            }
            let remote_name = entry.path.rsplit('/').next().unwrap_or("download").to_string();
            let (leaf, fname, shown) = file_target(&root, target, &remote_name)?;
            let (files, unchanged, bytes, skipped, replaced) = match self
                .fetch_file(id, &name, share, &entry.path, &entry, &leaf, &fname, overwrite, sync, max_total)
                .await?
            {
                Fetched::Bytes(n, r) => (1u64, 0u64, n, vec![], Some(r)),
                Fetched::Unrecorded(n, why, r) => (1, 0, n, vec![format!("{fname}: {}", unrecorded(&why))], Some(r)),
                Fetched::Unchanged => (0, 1, 0, vec![], None),
                Fetched::Kept(why) => (0, 0, 0, vec![format!("{fname}: {why}")], None),
            };
            let (new, updated): (Vec<&str>, Vec<&str>) = match replaced {
                Some(true) => (vec![], vec![fname.as_str()]),
                Some(false) => (vec![fname.as_str()], vec![]),
                None => (vec![], vec![]),
            };
            Ok(json!({"peer": name, "share": share, "path": path, "dest": shown,
                      "files": files, "unchanged": unchanged, "bytes": bytes,
                      "truncated_listing": false, "skipped": skipped, "not_on_peer": [],
                      "new": new, "updated": updated}))
        }
    }

    /// Why a folder download cannot go on after this error, if it cannot,
    /// and whether running it again later can help.
    async fn download_cannot_continue(&self, who: &str, share: &str, err: &anyhow::Error) -> Option<(String, bool)> {
        let text = format!("{err:#}");
        const NO_ACCESS: [&str; 5] = ["(not_paired)", "(forbidden)", "(expired)", "(share_unavailable)", "(revoked)"];
        if NO_ACCESS.iter().any(|c| text.contains(c)) {
            return Some((clean_text(&text, 300), false));
        }
        if text.contains("your disk is full") || text.contains("not enough free disk space") {
            return Some((clean_text(&text, 300), true));
        }
        // Network trouble as our own messages word it (refusals by the owner
        // were handled above): lost, unreachable, or not answering.
        let lost = text.contains("the connection")
            || text.contains("is not reachable")
            || text.contains("transfer interrupted")
            || text.contains("timed out");
        if !lost && !text.contains("(not_found)") {
            return None;
        }
        // Ask the owner once: a refusal names the real reason (removed as a
        // peer, access revoked, share gone); otherwise the connection is down
        // (or just this file vanished).
        match tokio::time::timeout(Duration::from_secs(10), self.remote_stat(who, share, "")).await {
            Ok(Err(e)) if format!("{e:#}").contains("refused") => Some((clean_text(&format!("{e:#}"), 300), false)),
            // The owner answers: only this file failed (it vanished, or the
            // transfer of just this file broke off). Skip it and go on.
            Ok(Ok(_)) => None,
            _ if lost => {
                let why = text.split("; run fetch again").next().unwrap_or(&text).to_string();
                Some((clean_text(&why, 300), true))
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_file(
        &self,
        id: EndpointId,
        name: &str,
        share: &str,
        rpath: &str,
        entry: &Entry,
        leaf: &Dir,
        fname: &str,
        overwrite: bool,
        sync: bool,
        max: u64,
    ) -> Result<Fetched> {
        // One download per local file: two would append to the same partial.
        let dir_real = leaf.real_path().unwrap_or_default();
        let key = dir_real.join(local_name_key(&dir_real, fname));
        let mut tries = 0;
        while !self.fetching.lock().unwrap_or_else(|p| p.into_inner()).insert(key.clone()) {
            // A download interrupted a moment ago may still be letting go.
            tries += 1;
            if tries > 20 {
                bail!("a download to this file is already in progress (wait for it to finish, or interrupt it)");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        struct Done<'a>(&'a Node, PathBuf);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.fetching.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.1);
            }
        }
        let record_key = key.to_string_lossy().into_owned();
        let _done = Done(self, key);
        // In sync mode an identical local copy (same size and mtime, which we
        // set from the remote on download) is left alone. A different one is
        // replaced only if it is still exactly as a fetch left it; otherwise
        // it was edited here (or never downloaded) and is kept.
        let replace = overwrite;
        let overwrite = overwrite || sync;
        // Downloads get whole-second mtimes: non-zero nanoseconds mean the
        // file was written here since.
        let pre = leaf.stat_ns(fname)?;
        let replaced_file = matches!(pre, Some((Kind::File, ..)));
        match pre {
            Some((Kind::File, size, mtime, 0)) if sync && size == entry.size && mtime == entry.mtime => {
                let _ = self.db().record_download(&record_key, size, mtime);
                return Ok(Fetched::Unchanged);
            }
            Some((Kind::File, size, mtime, ns))
                if sync && !replace && !(ns == 0 && self.db().download_record(&record_key)? == Some((size, mtime))) =>
            {
                if self.db().download_record(&record_key)?.is_some() {
                    return Ok(Fetched::Kept("changed here since it was downloaded; kept your version (use overwrite to replace it)".into()));
                }
                // Older versions kept no record, so a copy they downloaded
                // cannot be told from a file of the user's: keep it.
                return Ok(Fetched::Kept(
                    "exists here and agentdove has no record of downloading this copy; kept it (use overwrite to replace it)".into(),
                ));
            }
            Some((Kind::File, ..)) if !overwrite => {
                bail!("already exists here (use sync to refresh it, or overwrite to replace it)")
            }
            Some((Kind::File, ..)) | None => {}
            Some(_) => bail!("destination exists and is not a regular file"),
        }
        // `<name>.agentdove-partial` (resumable across versions), or a short
        // name derived from it when that would exceed the 255-byte limit.
        let (partial, marker) = if fname.len() + ".agentdove-partial.json".len() <= 255 {
            (format!("{fname}.agentdove-partial"), format!("{fname}.agentdove-partial.json"))
        } else {
            let tag = &blake3::hash(fname.as_bytes()).to_hex()[..16];
            (format!(".agentdove-{tag}.partial"), format!(".agentdove-{tag}.partial.json"))
        };
        let want_v = json!({"size": entry.size, "mtime": entry.mtime, "share": share, "path": rpath, "peer": id.to_string()});
        let want = want_v.to_string();
        for attempt in 0..2 {
            // Resume only from a partial file we created ourselves (matching
            // marker, a single link, not a symlink); otherwise start fresh.
            // Compared as JSON: versions differ in key order.
            let mut resumed = None;
            let marker_ok = || {
                leaf.read_small(&marker, 4096)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_some_and(|v| v == want_v)
            };
            if attempt == 0 && marker_ok() {
                if let Ok(f) = leaf.open_file(&partial, libc::O_WRONLY | libc::O_APPEND, 0) {
                    let m = f.metadata()?;
                    if m.nlink() == 1 && m.len() <= entry.size {
                        resumed = Some((f, m.len()));
                    }
                }
            }
            let (f, offset) = match resumed {
                Some(x) => x,
                None => {
                    match leaf.kind(&partial)? {
                        Some((Kind::Dir, _)) => bail!("refusing to replace directory {partial}"),
                        Some(_) => leaf.remove(&partial)?,
                        None => {}
                    }
                    leaf.write_small(&marker, want.as_bytes())?;
                    let f = leaf.open_file(
                        &partial,
                        libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL,
                        0o644,
                    )?;
                    (f, 0)
                }
            };
            let req = Req::Read {
                share: share.into(),
                path: rpath.into(),
                offset,
                len: None,
            };
            if let (Ok(dir), true) = (leaf.real_path(), offset < entry.size) {
                let need = entry.size - offset;
                if free_space(&dir).is_some_and(|free| free < need.saturating_add(16 * 1024 * 1024)) {
                    drop(f);
                    if offset == 0 {
                        let _ = leaf.remove(&partial);
                        let _ = leaf.remove(&marker);
                    }
                    bail!("not enough free disk space here for {need} more bytes");
                }
            }
            let (_s, mut r, resp) = match self.start(id, &req, true).await {
                Ok(x) => x,
                Err(e) => {
                    drop(f);
                    if offset == 0 {
                        let _ = leaf.remove(&partial);
                        let _ = leaf.remove(&marker);
                    }
                    return Err(e);
                }
            };
            let Resp::Data { len, size, mtime } = resp else {
                drop(f);
                if offset == 0 {
                    let _ = leaf.remove(&partial);
                    let _ = leaf.remove(&marker);
                }
                return Err(self.remote_err(name, resp));
            };
            if (size != entry.size || mtime != entry.mtime) && offset > 0 && attempt == 0 {
                drop(f);
                let _ = leaf.remove(&partial);
                let _ = leaf.remove(&marker);
                continue; // file changed remotely: restart from scratch
            }
            if offset + len != size || size > max {
                drop(f);
                let _ = leaf.remove(&marker);
                if offset == 0 {
                    let _ = leaf.remove(&partial);
                }
                bail!("{name} sent an inconsistent or oversized file");
            }
            let mut f = tokio::fs::File::from_std(f);
            let copied = copy_idle(&mut (&mut r).take(len), &mut f, IDLE_TIMEOUT).await;
            let n = match copied {
                Ok(n) => n,
                Err(e) => {
                    drop(f);
                    // A full disk: don't leave the disk full of a partial file.
                    if e.downcast_ref::<std::io::Error>().and_then(|e| e.raw_os_error()) == Some(libc::ENOSPC) {
                        let _ = leaf.remove(&partial);
                        let _ = leaf.remove(&marker);
                        bail!("your disk is full");
                    }
                    return Err(e);
                }
            };
            f.sync_all().await?;
            let f = f.into_std().await;
            if n != len {
                drop(f);
                bail!("transfer interrupted after {} of {size} bytes; run fetch again to resume", offset + n);
            }
            let mtime = std::time::UNIX_EPOCH + Duration::from_secs(entry.mtime.max(0) as u64);
            let _ = f.set_modified(mtime);
            // A replaced file keeps its permissions (a private file stays private).
            if let Ok(Some(mode)) = leaf.file_mode(fname) {
                let _ = f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode));
            }
            drop(f);
            match leaf.kind(fname)? {
                Some((Kind::File, _)) if !overwrite => bail!("already exists (pass overwrite to replace it)"),
                Some((Kind::File, _)) | None => {}
                Some(_) => bail!("destination exists and is not a regular file"),
            }
            // Edited here while we were downloading: keep the edit.
            if sync && !replace && leaf.stat_ns(fname)? != pre {
                let _ = leaf.remove(&partial);
                let _ = leaf.remove(&marker);
                return Ok(Fetched::Kept("changed here during the download; kept your version (use overwrite to replace it)".into()));
            }
            if let Err(e) = leaf.rename(&partial, fname) {
                // Kept: fetching again finishes at once (once the file can be replaced).
                bail!("could not replace {fname}: {e} (is it locked?)");
            }
            let _ = leaf.remove(&marker);
            if let Ok(Some((Kind::File, size, mtime))) = leaf.stat(fname) {
                if let Err(e) = self.db().record_download(&record_key, size, mtime) {
                    return Ok(Fetched::Unrecorded(size, clean_text(&format!("{e:#}"), 200), replaced_file));
                }
            }
            return Ok(Fetched::Bytes(size, replaced_file));
        }
        bail!("file kept changing on {name} while downloading")
    }

    fn received_dir(&self, peer: &str, id: &str) -> PathBuf {
        self.paths
            .home
            .join("received")
            .join(&peer[..peer.len().min(16)])
            .join(id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn serve_send_file(
        &self,
        peer: &str,
        id: &str,
        name: &str,
        len: u64,
        note: &str,
        reply_to: Option<String>,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        // A retry of a file we already have (our answer got lost) is
        // acknowledged before any capacity check: refusing it would leave
        // the sender retrying a file that already arrived.
        if valid_msg_id(id) && self.db().has_message("in", peer, id)? {
            write_frame(send, &Resp::Written { size: len }).await?;
            return Ok(());
        }
        let checked: PResult<String> = (|| {
            if !valid_msg_id(id) {
                return Err(PErr::new("bad_request", "invalid message id"));
            }
            if reply_to.as_ref().is_some_and(|r| !valid_msg_id(r)) {
                return Err(PErr::new("bad_request", "invalid reply_to"));
            }
            let comps = local_write_rel(name).map_err(|_| PErr::new("invalid_path", "unsafe file name"))?;
            if comps.len() != 1 {
                return Err(PErr::new("invalid_path", "a file name must not contain '/'"));
            }
            if len > MAX_ATTACHMENT_BYTES {
                return Err(PErr::new(
                    "too_large",
                    "files sent to an inbox are limited to 100 MiB; for bigger files the owner shares a folder and the peer fetches them",
                ));
            }
            if note.len() > MAX_MESSAGE_BYTES {
                return Err(PErr::new("too_large", format!("the note is longer than {MAX_MESSAGE_BYTES} bytes")));
            }
            if self.db().unread_from(peer)? >= MAX_UNREAD_PER_PEER {
                return Err(PErr::new("rate_limited", "the recipient's inbox is full"));
            }
            if has_room(&self.paths.home, len) == Some(false) {
                return Err(PErr::new("no_space", "the recipient's disk is too full"));
            }
            // Reserve last, so every early return above leaves nothing reserved.
            let used = dir_size(&self.paths.home.join("received").join(&peer[..peer.len().min(16)]));
            let mut receiving = self.receiving.lock().unwrap_or_else(|p| p.into_inner());
            let inflight = receiving.entry(peer.to_string()).or_insert(0);
            if used + *inflight + len > MAX_RECEIVED_PER_PEER {
                return Err(PErr::new("rate_limited", "the recipient has too many unsaved files from you"));
            }
            *inflight += len; // released by the guard below once the upload finishes
            Ok(comps[0].clone())
        })();
        let fname = match checked {
            Ok(f) => f,
            Err(e) => {
                if e.code == "rate_limited" || e.code == "no_space" {
                    self.capacity_notice(peer, len, &e.code);
                }
                self.db().audit(peer, "send_file", None, Some(name), false, Some(&e.code));
                write_frame(send, &e.into_resp()).await?;
                return Ok(());
            }
        };
        struct Release<'a>(&'a Node, String, u64);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut r = self.0.receiving.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(v) = r.get_mut(&self.1) {
                    *v = v.saturating_sub(self.2);
                }
            }
        }
        let _release = Release(self, peer.to_string(), len);
        if self.db().has_message("in", peer, id)? {
            // Retry of a file we already have.
            write_frame(send, &Resp::Written { size: len }).await?;
            return Ok(());
        }
        write_frame(send, &Resp::Ready).await?;
        let dir = self.received_dir(peer, id);
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(".incoming");
        let target = dir.join(&fname);
        let result: Result<()> = async {
            let mut f = tokio::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)
                .await?;
            let deadline = Duration::from_secs(120 + len / (32 * 1024));
            let n = tokio::time::timeout(deadline, copy_idle(&mut (&mut *recv).take(len), &mut f, IDLE_TIMEOUT))
                .await
                .map_err(|_| anyhow!("upload too slow"))??;
            if n != len {
                bail!("connection ended after {n} of {len} bytes");
            }
            let mut extra = [0u8; 1];
            let more = tokio::time::timeout(Duration::from_secs(30), recv.read(&mut extra))
                .await
                .map_err(|_| anyhow!("timed out waiting for end of upload"))?
                .map_err(|_| anyhow!("the connection was lost during the transfer"))?;
            if matches!(more, Some(n) if n > 0) {
                bail!("peer sent more data than announced");
            }
            f.sync_all().await?;
            Ok(())
        }
        .await;
        if let Err(e) = result {
            let _ = std::fs::remove_dir_all(&dir);
            self.db().audit(peer, "send_file", None, Some(&fname), false, Some(&format!("{e:#}")));
            let err = if is_enospc(&e) {
                PErr::new("no_space", "the recipient's disk ran out of space")
            } else {
                PErr::new("incomplete", "upload was incomplete")
            };
            write_frame(send, &err.into_resp()).await?;
            return Ok(());
        }
        std::fs::rename(&tmp, &target)?;
        let mut data = json!({"file": fname, "size": len});
        if let Some(r) = reply_to {
            data["reply_to"] = json!(r);
        }
        let inserted = self.db().add_message(&MessageRow {
            id: id.to_string(),
            direction: "in".into(),
            peer: peer.into(),
            kind: "file".into(),
            body: note.to_string(),
            data: Some(data),
            created_at: now(),
            read: false,
            delivered: true,
        })?;
        if !inserted {
            let _ = std::fs::remove_dir_all(&dir);
        }
        self.db().audit(peer, "send_file", None, Some(&fname), true, Some(&format!("{len} bytes")));
        self.inbox_notify.notify_waiters();
        self.notify_human(peer, "file", &fname);
        write_frame(send, &Resp::Written { size: len }).await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn serve_search(
        &self,
        peer: &str,
        share: String,
        path: String,
        query: String,
        regex: bool,
        case_sensitive: bool,
        max_results: usize,
    ) -> PResult<Resp> {
        let sh = self.check_access(peer, &share, Mode::Read)?;
        if query.is_empty() || query.len() > 1000 {
            return Err(PErr::new("bad_request", "query must be 1-1000 characters"));
        }
        let pattern = if regex { query.clone() } else { regex::escape(&query) };
        let re = regex::RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .size_limit(1 << 20)
            .dfa_size_limit(1 << 20)
            .build()
            .map_err(|_| PErr::new("bad_request", "invalid regular expression"))?;
        let max = max_results.clamp(1, MAX_SEARCH_RESULTS);
        let audit_q: String = query.chars().take(100).collect();
        let res = tokio::task::spawn_blocking(move || search_share(&sh, &path, &re, max))
            .await
            .map_err(|e| PErr::from(anyhow!(e)))?;
        let ok = res.is_ok();
        self.db().audit(peer, "search", Some(&share), None, ok, Some(&audit_q));
        let (matches, truncated, files_scanned, incomplete, not_searched) = res?;
        Ok(Resp::Matches { matches, truncated, files_scanned, incomplete, not_searched })
    }

    fn outbox_dir(&self, msg_id: &str) -> PathBuf {
        self.paths.home.join("outbox").join(msg_id)
    }

    /// Uploads one file (two-phase). Offline/transport failures are
    /// `Retry`; a refusal by the peer is `Refused`.
    #[allow(clippy::too_many_arguments)]
    async fn push_file(
        &self,
        id: EndpointId,
        peer_name: &str,
        msg_id: &str,
        file: std::fs::File,
        name: &str,
        note: &str,
        reply_to: Option<String>,
    ) -> std::result::Result<u64, PushErr> {
        let len = file.metadata().map_err(|e| PushErr::Refused(e.into()))?.len();
        let req = Req::SendFile {
            id: msg_id.to_string(),
            name: name.to_string(),
            len,
            note: note.to_string(),
            reply_to,
        };
        let (mut s, mut r, resp) = self.start(id, &req, false).await.map_err(PushErr::Retry)?;
        match resp {
            Resp::Ready => {}
            Resp::Written { .. } => return Ok(len),
            Resp::Err { ref code, .. } if code == "rate_limited" || code == "no_space" || code == "busy" => {
                let _ = s.finish();
                return Err(PushErr::Retry(self.remote_err(peer_name, resp)));
            }
            other => {
                let _ = s.finish();
                return Err(PushErr::Refused(self.remote_err(peer_name, other)));
            }
        }
        let f = tokio::fs::File::from_std(file);
        let n = match tokio::io::copy(&mut f.take(len), &mut s).await {
            Ok(n) => n,
            Err(e) => {
                // The recipient may have stopped the upload and said why.
                if let Some(resp @ Resp::Err { .. }) = answer_after_failure(&mut r).await {
                    return Err(PushErr::Retry(self.remote_err(peer_name, resp)));
                }
                return Err(PushErr::Retry(net_err(peer_name, &anyhow!(e))));
            }
        };
        if n != len {
            return Err(PushErr::Refused(anyhow!("the file changed size while sending")));
        }
        s.finish().map_err(|e| PushErr::Retry(net_err(peer_name, &anyhow!(e))))?;
        let resp: Resp = tokio::time::timeout(Duration::from_secs(300), read_frame(&mut r))
            .await
            .map_err(|_| PushErr::Retry(anyhow!("timed out waiting for {peer_name} to confirm")))?
            .map_err(|e| PushErr::Retry(net_err(peer_name, &e)))?;
        match resp {
            Resp::Written { size } => Ok(size),
            // Passing trouble on the recipient's side (disk filled up, the
            // transfer broke): send again later.
            Resp::Err { ref code, .. } if matches!(code.as_str(), "rate_limited" | "no_space" | "busy" | "incomplete") => {
                Err(PushErr::Retry(self.remote_err(peer_name, resp)))
            }
            other => Err(PushErr::Refused(self.remote_err(peer_name, other))),
        }
    }

    /// Pushes a local file into a peer's inbox. If the peer is offline the
    /// file is copied into the outbox and delivered automatically later.
    pub async fn send_file(
        &self,
        who: &str,
        mut file: std::fs::File,
        name: &str,
        note: &str,
        reply_to: Option<String>,
    ) -> Result<Value> {
        use std::io::Seek;
        use std::os::unix::fs::OpenOptionsExt;
        let (id, peer_name) = self.resolve_peer(who)?;
        let comps = local_write_rel(name).map_err(|_| anyhow!("unsafe or protected file name"))?;
        if comps.len() != 1 {
            bail!("file name must not contain '/'");
        }
        let len = file.metadata()?.len();
        if len > MAX_ATTACHMENT_BYTES {
            bail!("files sent to an inbox are limited to 100 MiB; for a bigger file, ask your user to put it in a folder they share with the peer (`agentdove share <folder>`), so the peer can fetch it");
        }
        if note.len() > MAX_MESSAGE_BYTES {
            bail!("note is too long");
        }
        let msg_id = new_id();
        let row = |delivered: bool, size: u64| MessageRow {
            id: msg_id.clone(),
            direction: "out".into(),
            peer: id.to_string(),
            kind: "file".into(),
            body: note.to_string(),
            data: Some(match &reply_to {
                Some(r) => json!({"file": comps[0], "size": size, "reply_to": r}),
                None => json!({"file": comps[0], "size": size}),
            }),
            created_at: now(),
            read: true,
            delivered,
        };
        let attempt = file.try_clone()?;
        // Queue behind older undelivered messages to this peer (order).
        let behind = self.db().has_pending_out(&id.to_string())?;
        let pushed = if behind {
            Err(PushErr::Retry(anyhow!("queued behind earlier messages")))
        } else {
            self.push_file(id, &peer_name, &msg_id, attempt, &comps[0], note, reply_to.clone())
                .await
        };
        match pushed {
            Ok(size) => {
                self.db().add_message(&row(true, size))?;
                Ok(json!({"status": "delivered", "to": peer_name, "id": msg_id, "file": comps[0], "bytes": size}))
            }
            Err(PushErr::Refused(e)) => Err(e),
            Err(PushErr::Retry(e)) => {
                // Check and reserve together, so parallel sends cannot all
                // pass the limit before any of them has written its copy.
                {
                    let mut r = self.outbox_reserved.lock().unwrap_or_else(|p| p.into_inner());
                    if dir_size(&self.paths.home.join("outbox")) + *r + len > MAX_OUTBOX_BYTES {
                        bail!("{peer_name} is not reachable and the outbox is full ({e:#})");
                    }
                    *r += len;
                }
                struct Unreserve<'a>(&'a Node, u64);
                impl Drop for Unreserve<'_> {
                    fn drop(&mut self) {
                        let mut r = self.0.outbox_reserved.lock().unwrap_or_else(|p| p.into_inner());
                        *r = r.saturating_sub(self.1);
                    }
                }
                let unreserve = Unreserve(self, len);
                let dir = self.outbox_dir(&msg_id);
                std::fs::create_dir_all(&dir)?;
                file.seek(std::io::SeekFrom::Start(0))?;
                let mut out = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(dir.join(&comps[0]))?;
                let copied = std::io::copy(&mut file, &mut out)?;
                if copied != len {
                    let _ = std::fs::remove_dir_all(&dir);
                    bail!("the file changed size while queueing it");
                }
                self.db().add_message(&row(false, len))?;
                // The copy is on disk now and counted by dir_size.
                drop(unreserve);
                self.outbox_kick.notify_one();
                if behind {
                    // Interrupted while waiting (Ctrl-C): withdraw the queued file.
                    struct Withdraw<'a>(&'a Node, String, String, bool);
                    impl Drop for Withdraw<'_> {
                        fn drop(&mut self) {
                            if !self.3 && self.0.db().is_pending_out(&self.1, &self.2).unwrap_or(false) {
                                let _ = self.0.db().mark_failed(&self.1, &self.2, "cancelled by the sender");
                                // Stop the upload if the outbox already started it.
                                let key = format!("{}/{}", self.1, self.2);
                                if let Some(stop) = self.0.delivering.lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
                                    stop.notify_one();
                                }
                                let _ = std::fs::remove_dir_all(self.0.outbox_dir(&self.2));
                            }
                        }
                    }
                    let mut withdraw = Withdraw(self, id.to_string(), msg_id.clone(), false);
                    let waited = self.wait_delivered(&id.to_string(), &msg_id).await;
                    withdraw.3 = true;
                    match waited {
                        Some(Ok(())) => {
                            return Ok(json!({"status": "delivered", "to": peer_name, "id": msg_id, "file": comps[0], "bytes": len}))
                        }
                        Some(Err(reason)) => bail!("{peer_name} did not accept it: {reason}"),
                        None => {}
                    }
                }
                let why = format!("{e:#}");
                let note = if behind {
                    format!("queued behind earlier messages to {peer_name}; it is sent automatically, in order")
                } else if why.contains("(rate_limited)") || why.contains("(no_space)") || why.contains("(busy)") {
                    format!("{peer_name} cannot take it right now ({}); it is retried automatically for up to 7 days",
                        clean_text(&why, 200).replace('\n', " "))
                } else {
                    format!("{peer_name} is not reachable right now; the file will be delivered automatically when they come online")
                };
                Ok(json!({"status": "queued", "to": peer_name, "id": msg_id, "file": comps[0], "bytes": len, "note": note}))
            }
        }
    }

    /// Tells the owner (at most hourly per peer) that a peer's file is waiting
    /// because the inbox or disk is full; otherwise nobody would know.
    fn capacity_notice(&self, peer: &str, len: u64, code: &str) {
        {
            let mut last = self.capacity_notices.lock().unwrap_or_else(|p| p.into_inner());
            let t = last.entry(peer.to_string()).or_insert(0);
            if now() - *t < 3600 {
                return;
            }
            *t = now();
        }
        let cli = crate::setup::cli();
        let why = if code == "no_space" {
            "this disk is nearly full".to_string()
        } else {
            format!(
                "your inbox already holds too many unsaved files (or unread messages) from them; \
                 save the files you need (`{cli} inbox`, then `{cli} save <id>`) to make room"
            )
        };
        self.local_notice(
            peer,
            format!(
                "{} is trying to send you a file ({} bytes), but {why}. It is delivered automatically once it fits.",
                self.peer_label(peer),
                len
            ),
            None,
        );
    }

    /// Waits briefly for the outbox to deliver a queued message (usually it
    /// was only behind another send in flight). Some(Ok) delivered,
    /// Some(Err) given up on, None still queued.
    async fn wait_delivered(&self, peer: &str, id: &str) -> Option<std::result::Result<(), String>> {
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if !self.db().is_pending_out(peer, id).unwrap_or(true) {
                return Some(match self.db().failure(peer, id).ok().flatten() {
                    Some(reason) => Err(reason),
                    None => Ok(()),
                });
            }
        }
        None
    }

    /// Delivers a queued file from the outbox.
    async fn deliver_file(&self, m: &MessageRow) -> std::result::Result<(), PushErr> {
        let id: EndpointId = m.peer.parse().map_err(|e| PushErr::Refused(anyhow!("invalid peer id: {e}")))?;
        let name = m
            .data
            .as_ref()
            .and_then(|d| d["file"].as_str())
            .unwrap_or("")
            .to_string();
        let reply_to = m.data.as_ref().and_then(|d| d["reply_to"].as_str()).map(String::from);
        let path = self.outbox_dir(&m.id).join(&name);
        let file = std::fs::File::open(&path).map_err(|_| PushErr::Refused(anyhow!("queued file is missing")))?;
        let peer_name = self.peer_label(&m.peer);
        self.push_file(id, &peer_name, &m.id, file, &name, &m.body, reply_to)
            .await
            .map(|_| ())
    }

    fn drop_outbox(&self, m: &MessageRow) {
        if m.kind == "file" {
            let _ = std::fs::remove_dir_all(self.outbox_dir(&m.id));
        }
    }

    /// Copies a received file out of the private inbox store.
    pub fn save_received(&self, msg_id: &str, target: &FetchTarget, overwrite: bool) -> Result<Value> {
        // Ids are chosen by senders: refuse if two peers used the same one.
        if self.db().incoming_id_count(msg_id)? > 1 {
            bail!("message id {msg_id:?} is ambiguous (used by more than one peer)");
        }
        let m = self
            .db()
            .incoming_message(msg_id)?
            .filter(|m| m.kind == "file")
            .ok_or_else(|| anyhow!("no received file with id {msg_id:?} (see inbox)"))?;
        let fname = m.data.as_ref().and_then(|d| d["file"].as_str()).unwrap_or("").to_string();
        let comps = local_write_rel(&fname).map_err(|_| anyhow!("the received file has an unsafe name"))?;
        let src_path = self.received_dir(&m.peer, &m.id).join(&comps[0]);
        let mut src = std::fs::File::open(&src_path).map_err(|_| match m.data.as_ref().and_then(|d| d["saved_to"].as_str()) {
            Some(to) => anyhow!("already saved to {}", clean_text(to, 500)),
            None => anyhow!("the received file is no longer available"),
        })?;
        let root = Dir::open(&target.root, target.follow_root)
            .with_context(|| format!("opening {}", target.root.display()))?;
        let (leaf, name, shown) = file_target(&root, target, &comps[0])?;
        match leaf.kind(&name)? {
            Some((Kind::File, _)) if !overwrite => {
                bail!("{shown} already exists (choose another destination, or pass overwrite to replace it)")
            }
            Some((Kind::File, _)) | None => {}
            Some(_) => bail!("{shown} exists and is not a regular file"),
        }
        let tmp = format!(".agentdove-tmp-{}", new_id());
        // Recorded so a crash cannot leave it behind for good.
        let tmp_key = leaf.real_path().ok().map(|d| d.join(&tmp).to_string_lossy().into_owned());
        if let Some(k) = &tmp_key {
            let _ = self.db().add_temp(k);
        }
        struct Forget<'a>(&'a Node, Option<String>);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                if let Some(k) = &self.1 {
                    self.0.db().remove_temp(k);
                }
            }
        }
        let _forget = Forget(self, tmp_key);
        let mut out = leaf.open_file(&tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o644)?;
        let n = std::io::copy(&mut src, &mut out);
        let n = match n {
            Ok(n) => n,
            Err(e) => {
                let _ = leaf.remove(&tmp);
                return Err(e.into());
            }
        };
        // A replaced file keeps its permissions (a private file stays private).
        if let Ok(Some(mode)) = leaf.file_mode(&name) {
            let _ = out.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode));
        }
        drop(out);
        drop(src);
        if let Err(e) = leaf.rename(&tmp, &name) {
            let _ = leaf.remove(&tmp);
            bail!("could not replace {shown}: {e} (is it locked?)");
        }
        self.db().mark_read(&m.peer, &m.id)?;
        // Saving moves the file out of the inbox, which frees the sender's quota.
        self.db().mark_saved(&m.peer, &m.id, &shown)?;
        let _ = std::fs::remove_dir_all(self.received_dir(&m.peer, &m.id));
        Ok(json!({"saved": shown, "bytes": n, "from": self.peer_label(&m.peer)}))
    }

    pub async fn search(
        &self,
        who: &str,
        share: &str,
        path: &str,
        query: &str,
        regex: bool,
        case_sensitive: bool,
        max_results: usize,
    ) -> Result<Value> {
        let (id, name) = self.resolve_peer(who)?;
        let req = Req::Search {
            share: share.into(),
            path: path.into(),
            query: query.into(),
            regex,
            case_sensitive,
            max_results,
        };
        match self.rpc(id, &req).await? {
            Resp::Matches { matches, truncated, files_scanned, incomplete, not_searched } => {
                let not_searched: Vec<String> = not_searched.iter().take(20).map(|n| clean_text(n, 300)).collect();
                Ok(json!({
                    "peer": name, "share": share, "query": query, "matches": matches,
                    "truncated": truncated, "files_scanned": files_scanned, "incomplete": incomplete,
                    "not_searched": not_searched,
                }))
            }
            other => Err(self.remote_err(&name, other)),
        }
    }

    pub async fn remote_write(
        &self,
        who: &str,
        share: &str,
        path: &str,
        source: WriteSource,
    ) -> Result<Value> {
        let (id, name) = self.resolve_peer(who)?;
        let len = match &source {
            WriteSource::Bytes(b) => b.len() as u64,
            WriteSource::File(f) => f.metadata()?.len(),
        };
        if len > MAX_WRITE_BYTES {
            bail!("file is too large to upload ({len} bytes)");
        }
        let req = Req::Write {
            share: share.into(),
            path: path.into(),
            len,
        };
        let (mut s, mut r, resp) = self.start(id, &req, false).await?;
        if !matches!(resp, Resp::Ready) {
            let _ = s.finish();
            return Err(self.remote_err(&name, resp));
        }
        let sent: std::io::Result<u64> = match source {
            WriteSource::Bytes(b) => s.write_all(&b).await.map(|_| len).map_err(|e| e.into()),
            WriteSource::File(f) => {
                let f = tokio::fs::File::from_std(f);
                tokio::io::copy(&mut f.take(len), &mut s).await
            }
        };
        match sent {
            Ok(n) if n != len => bail!("the file changed size while uploading"),
            Ok(_) => {}
            Err(e) => {
                // The owner may have stopped the upload and said why (e.g.
                // its disk filled up): show that, not a network error.
                if let Some(resp @ Resp::Err { .. }) = answer_after_failure(&mut r).await {
                    return Err(self.remote_err(&name, resp));
                }
                return Err(net_err(&name, &anyhow!(e)));
            }
        }
        s.finish().map_err(|e| net_err(&name, &anyhow!(e)))?;
        let resp: Resp = tokio::time::timeout(Duration::from_secs(300), read_frame(&mut r))
            .await
            .map_err(|_| anyhow!("timed out waiting for {name} to confirm the write"))?
            .map_err(|e| net_err(&name, &e))?;
        match resp {
            Resp::Written { size } => Ok(json!({"peer": name, "share": share, "path": path, "bytes": size})),
            other => Err(self.remote_err(&name, other)),
        }
    }

    pub async fn request_access(
        &self,
        who: &str,
        share: &str,
        mode: Mode,
        reason: &str,
    ) -> Result<Value> {
        let (id, name) = self.resolve_peer(who)?;
        let id_s = id.to_string();
        if reason.trim().is_empty() {
            bail!("a reason is required so the owner can decide");
        }
        let reason = clean_text(reason, MAX_REASON_BYTES).replace(['\n', '\t'], " ");
        let local_id = new_id();
        let req = Req::RequestAccess {
            id: local_id.clone(),
            share: share.into(),
            mode,
            reason: reason.clone(),
        };
        let resp = self.rpc(id, &req).await?;
        let db = self.db();
        let row = |status: &str, remote: Option<String>| RequestRow {
            id: local_id.clone(),
            direction: "out".into(),
            peer: id_s.clone(),
            share: share.into(),
            mode,
            reason: reason.clone(),
            status: status.into(),
            remote_id: remote,
            created_at: now(),
            decided_at: None,
        };
        match resp {
            Resp::Pending { request_id } => {
                if let Some(existing) = db.out_request_by_remote(&id_s, &request_id)? {
                    return Ok(json!({"status": "pending", "request_id": existing.id, "peer": name,
                        "note": "an identical request is already waiting for the owner"}));
                }
                db.add_request(&row("pending", None))?;
                // A record in the conversation (already read: it is our own action).
                let _ = db.add_message(&MessageRow {
                    id: new_id(),
                    direction: "in".into(),
                    peer: id_s.clone(),
                    kind: "notice".into(),
                    body: format!("You asked {name} for {mode} access to '{share}' (request {local_id}); waiting for their decision."),
                    data: Some(json!({"type": "access_requested", "request_id": local_id, "share": share, "mode": mode})),
                    created_at: now(),
                    read: true,
                    delivered: true,
                });
                Ok(json!({"status": "pending", "request_id": local_id, "peer": name,
                    "note": "the owner must approve; you will get an inbox event when they decide"}))
            }
            Resp::AlreadyGranted { grant } => {
                db.set_held(&id_s, share, grant.mode, grant.expires_at)?;
                self.mirror_kick.notify_one();
                Ok(json!({"status": "already_granted", "peer": name,
                          "grant": {"share": share, "mode": grant.mode, "expires_at": grant.expires_at}}))
            }
            other => {
                drop(db);
                Err(self.remote_err(&name, other))
            }
        }
    }

    /// Queues a message for delivery by the outbox loop.
    pub fn queue_message(&self, peer: &str, kind: &str, body: String, data: Option<Value>) -> String {
        let id = new_id();
        let _ = self.db().add_message(&MessageRow {
            id: id.clone(),
            direction: "out".into(),
            peer: peer.into(),
            kind: kind.into(),
            body,
            data,
            created_at: now(),
            read: true,
            delivered: false,
        });
        self.outbox_kick.notify_one();
        id
    }

    pub async fn send_text(&self, who: &str, text: &str, reply_to: Option<String>, wants_share: bool) -> Result<Value> {
        let (id, name) = self.resolve_peer(who)?;
        if reply_to.as_ref().is_some_and(|r| !valid_msg_id(r)) {
            bail!("invalid reply_to id (use the id shown in the inbox)");
        }
        if text.trim().is_empty() {
            bail!("message is empty");
        }
        if text.len() > MAX_MESSAGE_BYTES {
            bail!("message is too long (max {MAX_MESSAGE_BYTES} bytes)");
        }
        let mut data = serde_json::Map::new();
        data.extend(reply_to.map(|r| ("reply_to".to_string(), json!(r))));
        data.extend(wants_share.then(|| ("wants_share".to_string(), json!(true))));
        let data = (!data.is_empty()).then_some(Value::Object(data));
        let m = MessageRow {
            id: new_id(),
            direction: "out".into(),
            peer: id.to_string(),
            kind: "text".into(),
            body: text.into(),
            data,
            created_at: now(),
            read: true,
            delivered: false,
        };
        self.send_row(m, &name).await
    }

    /// Sends a stored outgoing message now (or queues it), as send_text does.
    async fn send_row(&self, m: MessageRow, name: &str) -> Result<Value> {
        let msg_id = m.id.clone();
        // Older messages to this peer still waiting: queue behind them, so
        // messages to one peer always arrive in order.
        let behind = self.db().has_pending_out(&m.peer)?;
        self.db().add_message(&m)?;
        if behind {
            self.outbox_kick.notify_one();
            match self.wait_delivered(&m.peer, &msg_id).await {
                Some(Ok(())) => return Ok(json!({"status": "delivered", "to": name, "id": msg_id})),
                Some(Err(reason)) => bail!("{name} did not accept it: {reason}"),
                None => {}
            }
            return Ok(json!({"status": "queued", "to": name, "id": msg_id,
                "note": format!("queued behind earlier messages to {name} that are not delivered yet; it is sent automatically, in order")}));
        }
        match tokio::time::timeout(Duration::from_secs(25), self.deliver(&m)).await {
            Ok(Ok(())) => {
                self.db().mark_delivered(&m.peer, &msg_id)?;
                Ok(json!({"status": "delivered", "to": name, "id": msg_id}))
            }
            Ok(Err(e)) if is_permanent(&e) => {
                self.db().mark_failed(&m.peer, &msg_id, &clean_text(&format!("{e:#}"), 300))?;
                Err(e)
            }
            Ok(Err(e)) if is_capacity(&e) => Ok(json!({"status": "queued", "to": name, "id": msg_id,
                "note": format!("{name} cannot take it right now ({}); it is retried automatically for up to 7 days",
                    clean_text(&format!("{e:#}"), 200).replace('\n', " "))})),
            Ok(Err(e)) => Ok(json!({"status": "queued", "to": name, "id": msg_id,
                "note": format!("{name} is not reachable right now ({}); it will be delivered automatically when they come online",
                    clean_text(&format!("{e:#}"), 200).replace('\n', " "))})),
            Err(_) => Ok(json!({"status": "queued", "to": name, "id": msg_id,
                "note": format!("{name} is not reachable right now; it will be delivered automatically when they come online")})),
        }
    }

    async fn deliver(&self, m: &MessageRow) -> Result<()> {
        if m.kind == "file" {
            return match self.deliver_file(m).await {
                Ok(()) => Ok(()),
                Err(PushErr::Retry(e)) => Err(e),
                // Mark refusals as permanent so the loop stops retrying.
                Err(PushErr::Refused(e)) => Err(e.context("(bad_request)")),
            };
        }
        let id: EndpointId = m.peer.parse()?;
        let req = Req::Message {
            id: m.id.clone(),
            kind: m.kind.clone(),
            body: m.body.clone(),
            data: m.data.clone(),
            sent_at: m.created_at,
        };
        let name = self.peer_label(&m.peer);
        match self.rpc(id, &req).await? {
            Resp::Ok => Ok(()),
            other => Err(self.remote_err(&name, other)),
        }
    }

    pub async fn outbox_loop(self: Arc<Self>) {
        // Peers whose queue is being flushed right now. Each peer gets its own
        // task so a slow upload to one peer never delays messages to another,
        // while messages to the same peer stay in order.
        let busy: Arc<Mutex<HashSet<String>>> = Arc::default();
        let mut last_housekeeping = std::time::Instant::now();
        self.task_housekeeping();
        loop {
            tokio::select! {
                _ = self.outbox_kick.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(20)) => {}
                _ = self.shutdown.notified() => return,
            }
            let pending = match self.db().undelivered() {
                Ok(p) => p,
                Err(e) => {
                    warn!("outbox: {e:#}");
                    continue;
                }
            };
            self.gc_outbox(&pending);
            if last_housekeeping.elapsed() > Duration::from_secs(3600) {
                last_housekeeping = std::time::Instant::now();
                if let Err(e) = self.db().housekeeping() {
                    warn!("housekeeping: {e:#}");
                }
                self.task_housekeeping();
            }
            self.gc_received();
            let mut queues: Vec<(String, Vec<MessageRow>)> = Vec::new();
            for m in pending {
                match queues.iter_mut().find(|(p, _)| *p == m.peer) {
                    Some((_, q)) => q.push(m),
                    None => queues.push((m.peer.clone(), vec![m])),
                }
            }
            for (peer, queue) in queues {
                if !busy.lock().unwrap_or_else(|p| p.into_inner()).insert(peer.clone()) {
                    continue;
                }
                struct Done(Arc<Mutex<HashSet<String>>>, String);
                impl Drop for Done {
                    fn drop(&mut self) {
                        self.0.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.1);
                    }
                }
                let done = Done(busy.clone(), peer);
                let node = self.clone();
                tokio::spawn(async move {
                    let _done = done;
                    if node.flush_peer(queue).await {
                        // Pick up anything queued while we were busy.
                        node.outbox_kick.notify_one();
                    }
                });
            }
        }
    }

    /// Delivers one peer's queued messages in order. Returns true if the
    /// whole queue went out (false if the peer is unreachable).
    async fn flush_peer(&self, queue: Vec<MessageRow>) -> bool {
        let mut sent = false;
        // A file the recipient cannot take yet (inbox or disk full) holds back
        // later files, but not text messages: those would otherwise wait until
        // the recipient happens to make room.
        let mut file_blocked = false;
        for m in queue {
            if !self.db().is_pending_out(&m.peer, &m.id).unwrap_or(false) {
                continue;
            }
            if file_blocked && m.kind == "file" {
                continue;
            }
            if now() - m.created_at > MESSAGE_TTL_SECS {
                let _ = self.db().mark_failed(&m.peer, &m.id, "not delivered within 7 days");
                self.drop_outbox(&m);
                if m.kind == "room" && self.room_relay_expired(&m) {
                    continue;
                }
                if m.kind == "task" && self.task_send_failed(&m, "", true).await {
                    continue;
                }
                self.local_notice(&m.peer, format!(
                    "A {} you sent to {} could not be delivered within 7 days and was dropped (id {}).",
                    if m.kind == "file" { "file" } else { "message" },
                    self.peer_label(&m.peer), m.id), None);
                continue;
            }
            // Files may take a while to upload; text messages are small.
            let limit = if m.kind == "file" { Duration::from_secs(3600) } else { Duration::from_secs(30) };
            let key = format!("{}/{}", m.peer, m.id);
            let stop = Arc::new(tokio::sync::Notify::new());
            self.delivering.lock().unwrap_or_else(|p| p.into_inner()).insert(key.clone(), stop.clone());
            let result = tokio::select! {
                r = tokio::time::timeout(limit, self.deliver(&m)) => Some(r),
                _ = stop.notified() => None,
            };
            self.delivering.lock().unwrap_or_else(|p| p.into_inner()).remove(&key);
            // Withdrawn by the sender while uploading (already marked).
            let Some(result) = result else { continue };
            match result {
                Ok(Ok(())) => {
                    let _ = self.db().mark_delivered(&m.peer, &m.id);
                    self.drop_outbox(&m);
                    sent = true;
                }
                Ok(Err(e)) if is_permanent(&e) => {
                    warn!("dropping message {} to {}: {e:#}", m.id, m.peer);
                    let reason = clean_text(&format!("{e:#}"), 300);
                    let _ = self.db().mark_failed(&m.peer, &m.id, &reason);
                    self.drop_outbox(&m);
                    if m.kind == "room" && self.room_relay_failed(&m, &reason) {
                        continue;
                    }
                    if m.kind == "task" && self.task_send_failed(&m, &reason, false).await {
                        continue;
                    }
                    self.local_notice(&m.peer, format!(
                        "{} did not accept the {} you queued for them (id {}): {reason}",
                        self.peer_label(&m.peer),
                        if m.kind == "file" { "file" } else { "message" },
                        m.id), None);
                }
                Ok(Err(e)) if m.kind == "file" && is_capacity(&e) => {
                    debug!("outbox: {} cannot take file {} yet: {e:#}", m.peer, m.id);
                    file_blocked = true;
                }
                Ok(Err(e)) => {
                    debug!("outbox: {} unreachable: {e:#}", m.peer);
                    return false;
                }
                Err(_) => return false,
            }
        }
        sent
    }

    /// Removes received files whose message is gone (expired after 30 days,
    /// contact removed), so they stop counting against the sender's quota.
    fn gc_received(&self) {
        let Ok(peers) = std::fs::read_dir(self.paths.home.join("received")) else {
            return;
        };
        for p in peers.flatten() {
            let Ok(msgs) = std::fs::read_dir(p.path()) else { continue };
            let mut empty = true;
            for m in msgs.flatten() {
                let id = m.file_name().to_string_lossy().into_owned();
                let prefix = p.file_name().to_string_lossy().into_owned();
                let known = self.db().has_incoming_file(&prefix, &id).unwrap_or(true);
                // An upload in progress only touches `.incoming`, not its folder,
                // so the newer of the two says whether it is still alive.
                let age = |p: &Path| {
                    std::fs::symlink_metadata(p).and_then(|md| md.modified()).ok().and_then(|t| t.elapsed().ok())
                };
                let old = [m.path(), m.path().join(".incoming")]
                    .iter()
                    .filter_map(|p| age(p))
                    .min()
                    .is_some_and(|a| a > Duration::from_secs(600));
                if !known && old {
                    let _ = std::fs::remove_dir_all(m.path());
                } else {
                    empty = false;
                }
            }
            if empty {
                let _ = std::fs::remove_dir(p.path());
            }
        }
    }

    /// Removes queued files whose message is gone (contact removed, crash
    /// between copying and recording). Young folders are left alone because
    /// `send_file` copies the file before recording the message.
    fn gc_outbox(&self, pending: &[MessageRow]) {
        let Ok(entries) = std::fs::read_dir(self.paths.home.join("outbox")) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if pending.iter().any(|m| m.kind == "file" && m.id == name) {
                continue;
            }
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(600));
            if old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }

    /// The home relay we are actually connected to (not merely selected).
    pub fn connected_relay(&self) -> Option<iroh::RelayUrl> {
        use iroh::Watcher;
        self.endpoint
            .home_relay_status()
            .get()
            .into_iter()
            .find(|s| s.is_connected())
            .map(|s| s.url().clone())
    }

    /// Our address for peers. Only advertises a relay we are connected to:
    /// a selected-but-unreachable relay would send peers to the wrong place.
    pub fn addr_now(&self) -> EndpointAddr {
        let addr = self.endpoint.addr();
        let ips = addr.ip_addrs().copied().map(iroh::TransportAddr::Ip);
        match self.connected_relay() {
            Some(url) => EndpointAddr::from_parts(addr.id, ips.chain([iroh::TransportAddr::Relay(url)])),
            None => EndpointAddr::from_parts(addr.id, ips),
        }
    }

    /// Like `addr_now`, but first waits a while for a relay connection (for
    /// invites, which must work from other networks).
    pub async fn current_addr(&self) -> EndpointAddr {
        if self.connected_relay().is_none() {
            // The relay guard may be moving us to a relay that works.
            let _ = tokio::time::timeout(Duration::from_secs(30), self.endpoint.online()).await;
        }
        self.addr_now()
    }

    /// Keeps the home relay usable. iroh picks the home relay by UDP latency,
    /// but some networks (filtering firewalls, TLS-inspecting proxies) block a
    /// relay's HTTPS connection while its UDP probes still succeed. The node
    /// would then be unreachable from other networks and its invites would
    /// point at a relay it is not on. When the home relay keeps failing we
    /// drop it from the relay map so iroh picks another one. Dropped relays
    /// come back when none of the others work either (the network may have
    /// changed) or after a few hours.
    pub async fn relay_guard(self: Arc<Self>, relays: usize) {
        use iroh::Watcher;
        use std::time::Instant;
        const FAILED_GRACE: Duration = Duration::from_secs(4);
        const PENDING_GRACE: Duration = Duration::from_secs(20);
        const RETRY_DROPPED: Duration = Duration::from_secs(4 * 3600);
        let mut dropped: Vec<(iroh::RelayUrl, Arc<iroh::RelayConfig>)> = Vec::new();
        let mut dropped_at = Instant::now();
        let mut down: Option<(iroh::RelayUrl, Instant)> = None;
        // Grows while nothing works (e.g. offline) so we do not churn.
        let mut backoff = 1u32;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = self.shutdown.notified() => return,
            }
            let status = self.endpoint.home_relay_status().get();
            if status.iter().any(|s| s.is_connected()) {
                down = None;
                backoff = 1;
                if !dropped.is_empty() && dropped_at.elapsed() > RETRY_DROPPED {
                    debug!("retrying {} dropped relay(s)", dropped.len());
                    for (url, cfg) in dropped.drain(..) {
                        self.endpoint.insert_relay(url, cfg).await;
                    }
                }
                continue;
            }
            let Some(home) = status.first() else {
                down = None;
                continue;
            };
            let url = home.url().clone();
            let since = match &down {
                Some((u, t)) if *u == url => *t,
                _ => {
                    down = Some((url, Instant::now()));
                    continue;
                }
            };
            let grace = if home.last_error().is_some() { FAILED_GRACE } else { PENDING_GRACE };
            if since.elapsed() < grace * backoff {
                continue;
            }
            down = None;
            if relays.saturating_sub(dropped.len()) > 1 {
                if let Some(cfg) = self.endpoint.remove_relay(&url).await {
                    warn!(
                        "relay {url} is not reachable from this network ({}); switching to another relay",
                        home.last_error().map(|e| e.to_string()).unwrap_or_else(|| "timed out".into())
                    );
                    dropped.push((url, cfg));
                    dropped_at = Instant::now();
                }
            } else if !dropped.is_empty() {
                debug!("no relay reachable; trying all relays again");
                for (url, cfg) in dropped.drain(..) {
                    self.endpoint.insert_relay(url, cfg).await;
                }
                backoff = (backoff * 2).min(30);
            }
        }
    }

    pub async fn create_invite(
        &self,
        share: Option<String>,
        mode: Option<Mode>,
        ttl_secs: i64,
        label: Option<String>,
        uses: u32,
        grant_secs: Option<i64>,
    ) -> Result<Value> {
        if !(1..=100).contains(&uses) {
            bail!("an invite can be used between 1 and 100 times");
        }
        if let Some(g) = grant_secs {
            if share.is_none() {
                bail!("--access-for needs a share");
            }
            check_grant_secs(g)?;
        }
        let mode = match (&share, mode) {
            (Some(s), m) => {
                if self.db().share(s)?.is_none() {
                    bail!("no share named '{s}' (create it with `{} share <folder>`)", crate::setup::cli());
                }
                Some(m.unwrap_or(Mode::Read))
            }
            (None, Some(_)) => bail!("--mode needs --share"),
            (None, None) => None,
        };
        if uses > 1 && label.is_some() {
            bail!("--for names a single peer; it cannot be combined with --uses");
        }
        if let Some(l) = &label {
            if !crate::config::valid_peer_name(l) {
                bail!("invalid peer name {l:?}: {}", crate::config::name_rule(l));
            }
        }
        if !(60..=30 * 86400).contains(&ttl_secs) {
            bail!("invite lifetime must be between 1 minute and 30 days");
        }
        let token = random_token();
        let expires_at = now() + ttl_secs;
        {
            let db = self.db();
            db.purge_invites()?;
            db.add_invite(&token, share.as_deref(), mode, expires_at, label.as_deref(), uses, grant_secs)?;
        }
        let addr = self.current_addr().await;
        let code = encode_invite(&addr, &token)?;
        Ok(json!({"id": &crate::store::token_hash(&token)[..10], "code": code, "share": share, "mode": mode, "expires_at": expires_at,
                  "uses": uses, "access_seconds": grant_secs,
                  "reachable_via_relay": addr.relay_urls().next().is_some()}))
    }

    /// Whether `code` can be joined with that name, as far as this machine
    /// can tell.
    pub fn check_join(&self, code: &str, as_name: Option<&str>) -> Result<()> {
        let id = decode_invite(code)?.0.id;
        if id == self.id() {
            bail!("this is your own invite code");
        }
        if let Some(n) = as_name {
            if !crate::config::valid_peer_name(n) {
                bail!("invalid peer name {n:?}: {}", crate::config::name_rule(n));
            }
            if let Some(c) = self.db().contact_by_name(n)? {
                if c.id != id.to_string() {
                    bail!("you already have a different peer named '{n}'");
                }
            }
        }
        Ok(())
    }

    pub async fn join(&self, code: &str, as_name: Option<String>) -> Result<Value> {
        self.check_join(code, as_name.as_deref())?;
        let (inviter, token) = decode_invite(code)?;
        let id = inviter.id;
        // Invites are single use, so never retry; use a dedicated connection.
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(inviter.clone(), ALPN))
            .await
            .map_err(|_| {
                if self.connected_relay().is_none() {
                    // Our side is the problem: do not send the user to check the other machine.
                    anyhow!(
                        "this machine is not connected to a relay, so it cannot reach the inviter outside your local network (behind a proxy? set HTTPS_PROXY; see `{} doctor`)",
                        crate::setup::cli()
                    )
                } else {
                    anyhow!("timed out connecting to the inviter (is their agentdove running?)")
                }
            })?
            .map_err(|e| net_err("the inviter", &anyhow!(e)))?;
        let resp: Result<Resp> = async {
            let (mut s, mut r) = conn.open_bi().await?;
            write_frame(
                &mut s,
                &Req::RedeemInvite {
                    token: token.clone(),
                    name: self.name.clone(),
                    addr: Some(self.addr_now()),
                },
            )
            .await?;
            s.finish()?;
            tokio::time::timeout(HEADER_TIMEOUT, read_frame(&mut r))
                .await
                .map_err(|_| anyhow!("timed out waiting for the inviter"))?
        }
        .await;
        conn.close(0u32.into(), b"joined");
        let resp = resp.map_err(|e| net_err("the inviter", &e))?;
        let (remote_name, grant) = match resp {
            Resp::Invited { name, grant } => (
                crate::config::sanitize_name(&clean_text(&name, 64)),
                grant.filter(|g| crate::config::valid_name(&g.share)),
            ),
            other => return Err(self.remote_err("inviter", other)),
        };
        let addr_json = serde_json::to_string(&inviter)?;
        let contact = {
            let db = self.db();
            let hint = as_name.clone().unwrap_or_else(|| remote_name.clone());
            let mut c = db.add_contact(&id.to_string(), &hint, Some(&addr_json))?;
            if let Some(n) = as_name {
                if c.name != n {
                    db.rename_contact(&c.id, &n)?;
                    c.name = n;
                }
            }
            if let Some(g) = &grant {
                db.set_held(&c.id, &g.share, g.mode, g.expires_at)?;
            }
            c
        };
        info!("paired with {} ({})", contact.name, id);
        if grant.is_some() {
            self.mirror_kick.notify_one();
        }
        Ok(json!({"peer": contact.name, "id": id.to_string(), "their_name": remote_name, "grant": grant}))
    }
}

/// Replaces a network-layer error with fixed text. QUIC close frames carry a
/// free-form reason chosen by the remote side; it must never reach a user's
/// terminal or an agent, so only the category is kept.
fn net_err(peer: &str, e: &anyhow::Error) -> anyhow::Error {
    if e.downcast_ref::<serde_json::Error>().is_some() {
        return anyhow!("{peer} sent an invalid response");
    }
    let s = format!("{e:#}").to_ascii_lowercase();
    if s.contains("oversized frame") {
        anyhow!("{peer} sent an invalid response")
    } else if s.contains("closed by peer") || s.contains("aborted by peer") || s.contains("closed by remote") {
        anyhow!("the connection was closed by {peer}")
    } else if s.contains("timed out") || s.contains("timeout") {
        anyhow!("the connection to {peer} timed out (is its agentdove daemon running?)")
    } else if s.contains("reset") {
        anyhow!("the connection to {peer} was reset")
    } else {
        anyhow!("the connection to {peer} failed")
    }
}

/// Resolves where a single file goes: into `target` if it is an existing
/// directory (or empty), otherwise at `target` itself.
fn file_target(root: &Dir, target: &FetchTarget, default_name: &str) -> Result<(Dir, String, String)> {
    let shown = target.display();
    let into_dir = target.rel.is_empty() || root.walk(&target.rel, false).is_ok();
    if into_dir {
        let comps = local_write_rel(default_name)?;
        if comps.len() != 1 {
            bail!("unsafe file name");
        }
        let dir = root.walk(&target.rel, false)?;
        Ok((dir, comps[0].clone(), format!("{}/{}", shown.trim_end_matches('/'), comps[0])))
    } else {
        let (fname, parents) = target.rel.split_last().expect("non-empty");
        Ok((root.walk(parents, true)?, fname.clone(), shown))
    }
}

/// Message ids (and reply_to references) are short plain tokens.
pub fn valid_msg_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether an error was caused by a full disk.
fn is_enospc(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.downcast_ref::<std::io::Error>().and_then(|e| e.raw_os_error()) == Some(libc::ENOSPC))
}

/// After an upload broke off, the answer the other side sent first, if any.
async fn answer_after_failure(r: &mut RecvStream) -> Option<Resp> {
    tokio::time::timeout(Duration::from_secs(5), read_frame::<_, Resp>(r)).await.ok()?.ok()
}

/// The warning for a download whose record could not be saved.
fn unrecorded(why: &str) -> String {
    format!(
        "downloaded, but agentdove could not record the download ({why}); until a later sync records it, a sync keeps this copy instead of updating it (run the sync again)"
    )
}

fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    total
}

/// Owner-side search: file names and text lines, within strict budgets.
/// Searches a share: (matches, truncated, files scanned, incomplete, what
/// could not be searched). Files too large or unreadable, and folders that
/// could not be listed, make the result incomplete and are named.
#[allow(clippy::type_complexity)]
fn search_share(sh: &Share, path: &str, re: &regex::Regex, max: usize) -> PResult<(Vec<Match>, bool, u64, bool, Vec<String>)> {
    use std::os::unix::fs::OpenOptionsExt;
    const MAX_FILE: u64 = 16 * 1024 * 1024;
    const MAX_TOTAL: u64 = 256 * 1024 * 1024;
    const MAX_NOTED: usize = 20;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let listing = sh.list(path, true, 200_000)?;
    let mut out = Vec::new();
    let mut scanned = 0u64;
    let mut bytes = 0u64;
    // `incomplete`: not every file was searched; `truncated`: more matches
    // than returned (older clients only read this one, so it covers both).
    let mut incomplete = listing.truncated;
    let mut truncated = false;
    let mut not_searched: Vec<String> = Vec::new();
    let mut note = |what: String, incomplete: &mut bool| {
        *incomplete = true;
        if not_searched.len() < MAX_NOTED {
            not_searched.push(what);
        }
    };
    // Links to folders are searched under their real name; anything else
    // the listing left out was not searched.
    for k in listing.skipped.iter().filter(|k| !k.reason.starts_with("a link to the folder")) {
        note(format!("{}: {}", k.path, k.reason), &mut incomplete);
    }
    let clip = |t: &str| -> String { t.trim().chars().take(300).collect() };
    'files: for e in &listing.entries {
        if out.len() >= max {
            truncated = true;
            break;
        }
        if std::time::Instant::now() > deadline || bytes > MAX_TOTAL {
            incomplete = true;
            break;
        }
        if re.is_match(&e.path) {
            out.push(Match { path: e.path.clone(), line: 0, text: clip(&e.path) });
        }
        if e.kind != "file" {
            continue;
        }
        if e.size > MAX_FILE {
            note(format!("{}: larger than 16 MiB (read it with read_file instead)", e.path), &mut incomplete);
            continue;
        }
        let Ok(r) = sh.resolve_file(&e.path) else { continue };
        let Ok(f) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&r.abs)
        else {
            note(format!("{}: could not be read on the owner's machine", e.path), &mut incomplete);
            continue;
        };
        let mut buf = Vec::new();
        use std::io::Read;
        if f.take(MAX_FILE).read_to_end(&mut buf).is_err() {
            note(format!("{}: could not be read on the owner's machine", e.path), &mut incomplete);
            continue;
        }
        scanned += 1;
        bytes += buf.len() as u64;
        if buf[..buf.len().min(8192)].contains(&0) {
            continue; // binary
        }
        let text = String::from_utf8_lossy(&buf);
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                out.push(Match { path: e.path.clone(), line: i as u64 + 1, text: clip(line) });
                if out.len() >= max {
                    truncated = true;
                    break 'files;
                }
            }
        }
    }
    Ok((out, truncated || incomplete, scanned, incomplete, not_searched))
}

/// Copies until EOF, aborting if no data arrives for `idle`. Read-side
/// (network) errors are reported with fixed text.
/// Whether names on this volume are compared case-insensitively.
/// A local file name as the disk identifies it (for download locks and
/// records): macOS compares names after Unicode normalization, and ignores
/// case on case-insensitive volumes; elsewhere names are exact.
fn local_name_key(dir: &Path, name: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        use unicode_normalization::UnicodeNormalization;
        let nfc: String = name.nfc().collect();
        if case_insensitive(dir) { crate::sandbox::fold(&nfc) } else { nfc }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        name.to_string()
    }
}

fn case_insensitive(dir: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: valid C string; pathconf only reads it.
            return unsafe { libc::pathconf(c.as_ptr(), libc::_PC_CASE_SENSITIVE) } == 0;
        }
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        false
    }
}

/// Regular files below `dir` (relative paths, no symlinks followed, our own
/// temporary files left out), up to `limit`.
fn local_files(dir: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((d, prefix)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if out.len() >= limit {
                return out;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(".agentdove-") || name.ends_with(".agentdove-partial") || name.ends_with(".agentdove-partial.json") {
                continue;
            }
            let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push((e.path(), rel)),
                Ok(t) if t.is_file() => out.push(rel),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

async fn copy_idle<R, W>(r: &mut R, w: &mut W, idle: Duration) -> Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = tokio::time::timeout(idle, r.read(&mut buf))
            .await
            .map_err(|_| anyhow!("transfer stalled"))?
            .map_err(|_| anyhow!("the connection was lost during the transfer"))?;
        if n == 0 {
            return Ok(total);
        }
        w.write_all(&buf[..n]).await?;
        total += n as u64;
    }
}

/// Local, fixed descriptions for protocol error codes, so text chosen by a
/// remote peer never reaches the user's terminal or agent as an error message.
fn describe_code(code: &str) -> (&'static str, &'static str) {
    match code {
        "not_found" => ("not_found", "no such share or file (or you have no access to it)"),
        "forbidden" => ("forbidden", "no access, or read-only access, to this share; ask the owner with request_access"),
        "invalid_path" => ("invalid_path", "invalid or unsafe path"),
        "forbidden_path" => ("forbidden_path", "that path is protected and cannot be written"),
        "not_a_file" => ("not_a_file", "that path is a directory"),
        "read_only" => ("read_only", "the file is read-only on the owner's machine"),
        "permission_denied" => ("permission_denied", "the owner's file permissions do not allow this (on their machine)"),
        "rate_limited" => ("rate_limited", "rate limited; try again later"),
        "too_many_open_tasks" => (
            "too_many_open_tasks",
            "20 of your tasks are open there (awaiting a decision or being worked on); wait until some are finished or declined",
        ),
        "too_many_tasks_today" => ("too_many_tasks_today", "you sent 50 task requests there today; try again tomorrow"),
        "too_large" => ("too_large", "too large"),
        "incomplete" => ("incomplete", "the transfer was incomplete"),
        "busy" => ("busy", "the peer is busy; try again"),
        "not_paired" => ("not_paired", "the peer does not know you (never paired, or you were removed)"),
        "invalid_invite" => ("invalid_invite", "invite code is invalid, expired or already used"),
        "share_unavailable" => ("share_unavailable", "the shared folder is currently unavailable on the peer (moved, replaced, or on a disconnected drive)"),
        "no_space" => ("no_space", "the peer's disk is too full"),
        "revoked" => ("revoked", "access was revoked during the transfer"),
        "expired" => ("expired", "your access to this share has ended; ask the owner again with request_access"),
        "bad_request" => ("bad_request", "the peer rejected the request as malformed"),
        "not_member" => ("not_member", "you are not (or no longer) in that room"),
        "internal" => ("internal", "the peer hit an internal error"),
        "io_error" => ("io_error", "the peer hit a file system error"),
        _ => ("unknown", "the peer refused the request"),
    }
}

/// The recipient is reachable but has no room right now (inbox quota, disk).
fn is_capacity(e: &anyhow::Error) -> bool {
    let s = format!("{e:#}");
    s.contains("(rate_limited)") || s.contains("(no_space)")
}

fn is_permanent(e: &anyhow::Error) -> bool {
    let s = format!("{e:#}");
    ["(not_paired)", "(bad_request)", "(too_large)", "(not_member)", "(too_many_open_tasks)", "(too_many_tasks_today)"]
        .iter()
        .any(|c| s.contains(c))
}

fn expiry_text(expires_at: Option<i64>) -> String {
    match expires_at {
        Some(t) => format!(
            " until {}",
            crate::store::rfc3339(t)
        ),
        None => String::new(),
    }
}

fn op_name(req: &Req) -> &'static str {
    match req {
        Req::Hello { .. } => "hello",
        Req::RedeemInvite { .. } => "join",
        Req::Message { .. } => "message",
        Req::RequestAccess { .. } => "request_access",
        Req::ListShares => "list_shares",
        Req::List { .. } => "list",
        Req::Stamp { .. } => "stamp",
        Req::Stat { .. } => "stat",
        Req::Read { .. } => "read",
        Req::Write { .. } => "write",
        Req::SendFile { .. } => "send_file",
        Req::Search { .. } => "search",
    }
}

/// Applies a structured event from `peer`. Events can only affect our cached
/// view of that same peer's shares, so a malicious peer cannot forge grants
/// on anyone else's behalf.
fn apply_event(db: &Store, peer: &str, d: &Value) {
    let s = |k: &str| d.get(k).and_then(|v| v.as_str()).map(|v| v.to_string());
    if s("type").as_deref() == Some("peer_removed") {
        for h in db.held().unwrap_or_default().into_iter().filter(|h| h.peer == peer) {
            let _ = db.remove_held(peer, &h.share);
        }
        let _ = db.cancel_pending_out(peer);
        let _ = db.close_rooms_of_hub(peer);
        return;
    }
    let share = match s("share") {
        Some(sh) if crate::config::valid_name(&sh) => sh,
        _ => return,
    };
    let mode = s("mode").and_then(|m| Mode::parse(&m).ok());
    let expires_at = d.get("expires_at").and_then(|v| v.as_i64());
    match s("type").as_deref() {
        Some("access_decision") => {
            let approved = s("decision").as_deref() == Some("approved");
            if let Some(rid) = s("request_id") {
                if let Ok(Some(r)) = db.out_request_by_remote(peer, &rid) {
                    let _ = db.set_request_status(&r.id, if approved { "approved" } else { "denied" });
                }
            }
            if approved {
                if let Some(m) = mode {
                    let _ = db.set_held(peer, &share, m, expires_at);
                }
            }
        }
        Some("grant_issued") => {
            if let Some(m) = mode {
                let _ = db.set_held(peer, &share, m, expires_at);
            }
        }
        Some("grant_revoked") => {
            let _ = db.remove_held(peer, &share);
        }
        _ => {}
    }
}

pub mod consent;
pub mod mirror;
pub mod responder;
mod rooms;
pub mod suggest;
pub mod tasks;
pub use rooms::{MAX_MEMBERS, room_label};

/// iroh protocol handler.
#[derive(Debug, Clone)]
pub struct Handler(pub Arc<Node>);

impl ProtocolHandler for Handler {
    async fn accept(&self, conn: Connection) -> std::result::Result<(), AcceptError> {
        let node = self.0.clone();
        let peer = conn.remote_id();
        let is_contact = matches!(node.db().contact_by_id(&peer.to_string()), Ok(Some(_)));
        if !is_contact {
            // Strangers get exactly one stream, which may only redeem an invite.
            let Ok(_slot) = node.stranger_conns.clone().try_acquire_owned() else {
                conn.close(1u32.into(), b"busy");
                return Ok(());
            };
            if let Ok(Ok((send, recv))) =
                tokio::time::timeout(Duration::from_secs(15), conn.accept_bi()).await
            {
                if let Err(e) = node.clone().serve_stream(peer, send, recv).await {
                    debug!("stranger stream from {peer}: {e:#}");
                }
                let _ = tokio::time::timeout(Duration::from_secs(10), conn.closed()).await;
            }
            conn.close(0u32.into(), b"done");
            return Ok(());
        }
        node.register_conn(peer, &conn);
        let sem = node.peer_semaphore(peer);
        loop {
            let (mut send, recv) = match conn.accept_bi().await {
                Ok(s) => s,
                Err(_) => break,
            };
            let Ok(permit) = sem.clone().try_acquire_owned() else {
                tokio::spawn(async move {
                    let _ = write_frame(
                        &mut send,
                        &PErr::new("busy", "too many concurrent requests").into_resp(),
                    )
                    .await;
                    let _ = send.finish();
                });
                continue;
            };
            let node = node.clone();
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(e) = node.serve_stream(peer, send, recv).await {
                    debug!("stream from {peer}: {e:#}");
                }
            });
        }
        Ok(())
    }
}

pub fn prune_backups(paths: &Paths, max_age_secs: i64) {
    let Ok(shares) = std::fs::read_dir(paths.backups()) else {
        return;
    };
    for share in shares.flatten() {
        let Ok(versions) = std::fs::read_dir(share.path()) else {
            continue;
        };
        for v in versions.flatten() {
            let ts = v
                .file_name()
                .to_string_lossy()
                .split('-')
                .next()
                .and_then(|t| t.parse::<i64>().ok());
            if matches!(ts, Some(t) if now() - t > max_age_secs) {
                let _ = std::fs::remove_dir_all(v.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_respects_sandbox_and_budgets() {
        let base = std::env::temp_dir().join(format!("agentdove-search-{}", new_id()));
        let root = base.join("share");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/notes.md"), "intro\nThe Launch date is Oct 14\nend").unwrap();
        std::fs::write(root.join(".env"), "SECRET=launch-key").unwrap();
        std::fs::write(root.join("blob.bin"), b"launch\0\0binary").unwrap();
        std::fs::write(base.join("outside.txt"), "launch outside").unwrap();
        std::os::unix::fs::symlink(base.join("outside.txt"), root.join("link.txt")).unwrap();
        let sh = Share::open("s", &root, &[]).unwrap();
        let re = |p: &str, ci: bool| regex::RegexBuilder::new(p).case_insensitive(ci).build().unwrap();

        let (m, truncated, _, incomplete, _) = search_share(&sh, "", &re("launch", true), 100).unwrap();
        assert!(!truncated && !incomplete);
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!((m[0].path.as_str(), m[0].line), ("docs/notes.md", 2));
        let (m, ..) = search_share(&sh, "", &re("launch", false), 100).unwrap();
        assert!(m.is_empty(), "case-sensitive");
        let (m, ..) = search_share(&sh, "", &re("notes", true), 100).unwrap();
        assert_eq!(m[0].line, 0, "file-name match");
        let (m, ..) = search_share(&sh, "", &re(r"Oct \d+", true), 100).unwrap();
        assert_eq!(m.len(), 1);
        assert!(search_share(&sh, "../", &re("x", true), 10).is_err());
        // Pathological patterns stay linear-time in the regex crate.
        std::fs::write(root.join("docs/aaa.txt"), "a".repeat(100_000)).unwrap();
        let t = std::time::Instant::now();
        let _ = search_share(&sh, "", &re("(a+)+$b", true), 10).unwrap();
        assert!(t.elapsed() < Duration::from_secs(2));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn invite_roundtrip_and_tamper() {
        let id = iroh::SecretKey::generate().public();
        let token = random_token();
        let relay: iroh::RelayUrl = "https://euc1-1.relay.n0.iroh.link./".parse().unwrap();
        let addr = EndpointAddr::from_parts(id, [iroh::TransportAddr::Relay(relay.clone())]);
        let code = encode_invite(&addr, &token).unwrap();
        assert!(code.len() < 100, "code too long: {} chars", code.len());
        let (back, t) = decode_invite(&format!(" {code}\n")).unwrap();
        assert_eq!(back.id, id);
        assert_eq!(t, token);
        assert_eq!(back.relay_urls().next(), Some(&relay));

        let custom: iroh::RelayUrl = "https://relay.example.com:8443/".parse().unwrap();
        let addr = EndpointAddr::from_parts(id, [iroh::TransportAddr::Relay(custom.clone())]);
        let (back, _) = decode_invite(&encode_invite(&addr, &token).unwrap()).unwrap();
        assert_eq!(back.relay_urls().next(), Some(&custom));

        let direct = EndpointAddr::from_parts(
            id,
            [iroh::TransportAddr::Ip("10.0.0.5:4000".parse().unwrap()), iroh::TransportAddr::Ip("[::1]:5".parse().unwrap())],
        );
        let (back, _) = decode_invite(&encode_invite(&direct, &token).unwrap()).unwrap();
        assert_eq!(back.ip_addrs().count(), 2);

        assert!(decode_invite(&code[..code.len() - 3]).is_err());
        assert!(decode_invite("al1abc").is_err());
        assert!(decode_invite(&format!("{code}AA")).is_err());
    }
}
