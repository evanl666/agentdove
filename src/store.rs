use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::proto::Mode;

/// Bump when the on-disk schema changes and add a migration in Store::open.
pub const SCHEMA_VERSION: i64 = 3;
/// Read messages (and received files nobody saved) are removed this long
/// after they arrived.
pub const KEEP_READ_SECS: i64 = 30 * 86400;

/// A timestamp as RFC 3339 (UTC, seconds). Any i64 works: times from peers
/// are clamped to 1970..=9999 (humantime cannot format later years).
pub fn rfc3339(ts: i64) -> String {
    let ts = ts.clamp(0, 253_402_300_799) as u64;
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(ts);
    let mut out = String::new();
    use std::fmt::Write;
    if write!(out, "{}", humantime::format_rfc3339_seconds(t)).is_err() {
        return ts.to_string();
    }
    out
}

/// A timestamp as a UTC date (YYYY-MM-DD).
pub fn day(ts: i64) -> String {
    rfc3339(ts).chars().take(10).collect()
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    b
}

/// Short human-typable id for requests, grants and messages.
pub fn new_id() -> String {
    data_encoding::BASE32_NOPAD
        .encode(&random_bytes::<5>())
        .to_ascii_lowercase()
}

/// 128-bit secret used in invite codes.
pub fn random_token() -> String {
    data_encoding::BASE32_NOPAD
        .encode(&random_bytes::<16>())
        .to_ascii_lowercase()
}

/// Invite tokens are stored hashed so a leaked database cannot be used to join.
pub fn token_hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct Contact {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    pub addr: Option<String>,
    pub added_at: i64,
    pub last_seen: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShareRow {
    pub name: String,
    pub path: String,
    pub listed: bool,
    pub excludes: Vec<String>,
    pub created_at: i64,
    /// What is in it, in a few words (shown to peers, 0.9+).
    pub about: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GrantRow {
    pub id: String,
    pub peer: String,
    pub share: String,
    pub mode: Mode,
    pub expires_at: Option<i64>,
    pub created_at: i64,
}

/// A share an agent suggested (see node/suggest.rs).
#[derive(Debug, Clone, Serialize)]
pub struct SuggestionRow {
    pub id: String,
    pub folder: String,
    pub peer: String,
    pub mode: String,
    pub about: String,
    pub reason: String,
    pub files: i64,
    pub bytes: i64,
    pub status: String,
    pub share: Option<String>,
    pub created_at: i64,
    pub decided_at: Option<i64>,
}

/// A local copy of a peer's share (see node/mirror.rs).
#[derive(Debug, Clone, Default)]
pub struct MirrorRow {
    pub peer: String,
    pub share: String,
    pub dir: String,
    pub enabled: bool,
    pub stamp: Option<String>,
    pub synced_at: Option<i64>,
    pub checked_at: Option<i64>,
    pub files: i64,
    pub bytes: i64,
    pub skipped: Vec<String>,
    pub error: Option<String>,
    /// What the copy looked like on disk right after the last copy (JSON),
    /// to notice anything changed in it since.
    pub manifest: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeldRow {
    pub peer: String,
    pub share: String,
    pub mode: Mode,
    pub expires_at: Option<i64>,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct InviteRow {
    pub share: Option<String>,
    pub mode: Option<Mode>,
    pub label: Option<String>,
    /// Seconds the granted access lasts after redemption (None = until revoked).
    pub grant_ttl: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestRow {
    pub id: String,
    pub direction: String,
    pub peer: String,
    pub share: String,
    pub mode: Mode,
    pub reason: String,
    pub status: String,
    pub remote_id: Option<String>,
    pub created_at: i64,
    pub decided_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageRow {
    pub id: String,
    pub direction: String,
    pub peer: String,
    pub kind: String,
    pub body: String,
    pub data: Option<serde_json::Value>,
    pub created_at: i64,
    pub read: bool,
    pub delivered: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskRow {
    /// "out": we asked the peer; "in": the peer asked us.
    pub direction: String,
    pub peer: String,
    pub id: String,
    pub title: String,
    pub body: String,
    pub status: String,
    pub result: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Where a task status stands: an update only ever moves a task forward.
pub fn task_rank(status: &str) -> u8 {
    match status {
        "sent" | "pending" => 0,
        "accepted" | "cancel_requested" | "cancel_pending" => 1,
        _ => 2,
    }
}

pub fn task_final(status: &str) -> bool {
    task_rank(status) == 2
}

#[derive(Debug, Clone, Serialize)]
pub struct RoomRow {
    /// Local name: `id` for rooms run here, "<id>.<hub>" otherwise.
    pub key: String,
    /// The room's id as its hub chose it.
    pub id: String,
    pub name: String,
    /// '' when this machine runs the room.
    pub hub: String,
    /// For rooms run elsewhere: the member names the hub announced.
    pub members: Vec<String>,
    pub created_at: i64,
    pub closed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoomLogRow {
    pub id: String,
    /// Who wrote it ('' = this machine).
    pub sender: String,
    /// The hub that relayed it, if it was not written by the hub itself.
    pub via: Option<String>,
    pub body: String,
    pub reply_to: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditRow {
    pub ts: i64,
    pub peer: String,
    pub op: String,
    pub share: Option<String>,
    pub path: Option<String>,
    pub ok: bool,
    pub detail: Option<String>,
}

pub struct Store {
    conn: Connection,
}

fn mode_of(s: String) -> Mode {
    if s == "write" { Mode::Write } else { Mode::Read }
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS contacts(
                id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, addr TEXT,
                added_at INTEGER NOT NULL, last_seen INTEGER);
            CREATE TABLE IF NOT EXISTS shares(
                name TEXT PRIMARY KEY, path TEXT NOT NULL, listed INTEGER NOT NULL,
                excludes TEXT NOT NULL, created_at INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS grants(
                id TEXT PRIMARY KEY, peer TEXT NOT NULL, share TEXT NOT NULL, mode TEXT NOT NULL,
                expires_at INTEGER, created_at INTEGER NOT NULL, revoked INTEGER NOT NULL DEFAULT 0);
            CREATE INDEX IF NOT EXISTS grants_peer ON grants(peer, share);
            CREATE TABLE IF NOT EXISTS held(
                peer TEXT NOT NULL, share TEXT NOT NULL, mode TEXT NOT NULL, expires_at INTEGER,
                updated_at INTEGER NOT NULL, PRIMARY KEY(peer, share));
            CREATE TABLE IF NOT EXISTS invites(
                token_hash TEXT PRIMARY KEY, share TEXT, mode TEXT, expires_at INTEGER NOT NULL,
                uses_left INTEGER NOT NULL, label TEXT, created_at INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS invite_uses(
                token_hash TEXT NOT NULL, peer TEXT NOT NULL, at INTEGER NOT NULL,
                PRIMARY KEY(token_hash, peer));
            CREATE TABLE IF NOT EXISTS requests(
                id TEXT PRIMARY KEY, direction TEXT NOT NULL, peer TEXT NOT NULL, share TEXT NOT NULL,
                mode TEXT NOT NULL, reason TEXT NOT NULL, status TEXT NOT NULL, remote_id TEXT,
                created_at INTEGER NOT NULL, decided_at INTEGER);
            CREATE TABLE IF NOT EXISTS messages(
                seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, direction TEXT NOT NULL,
                peer TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, data TEXT,
                created_at INTEGER NOT NULL, read INTEGER NOT NULL DEFAULT 0,
                delivered INTEGER NOT NULL DEFAULT 1, attempts INTEGER NOT NULL DEFAULT 0,
                UNIQUE(direction, peer, id));
            CREATE TABLE IF NOT EXISTS audit(
                seq INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, peer TEXT NOT NULL,
                op TEXT NOT NULL, share TEXT, path TEXT, ok INTEGER NOT NULL, detail TEXT);
            -- Files written by fetch, as left on disk (older versions ignore it).
            CREATE TABLE IF NOT EXISTS downloads(
                path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL);
            -- Temp files being written; whatever a crash left is deleted at start.
            CREATE TABLE IF NOT EXISTS temp_files(
                path TEXT PRIMARY KEY, created_at INTEGER NOT NULL);
            -- Rooms this machine is in. hub '' = this machine runs the room and
            -- relays its messages; else the hub peer's id, and `members` the
            -- member names the hub announced. (Older versions ignore these.)
            -- `key` is the local name of a room: its id for rooms run here,
            -- "<id>.<hub>" for others (a peer cannot take another hub's id).
            CREATE TABLE IF NOT EXISTS rooms(
                key TEXT PRIMARY KEY, id TEXT NOT NULL, name TEXT NOT NULL, hub TEXT NOT NULL,
                members TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL,
                closed INTEGER NOT NULL DEFAULT 0, UNIQUE(hub, id));
            CREATE TABLE IF NOT EXISTS room_members(
                room TEXT NOT NULL, peer TEXT NOT NULL, added_at INTEGER NOT NULL,
                PRIMARY KEY(room, peer));
            CREATE TABLE IF NOT EXISTS room_log(
                seq INTEGER PRIMARY KEY AUTOINCREMENT, room TEXT NOT NULL, id TEXT NOT NULL,
                sender TEXT NOT NULL, via TEXT, body TEXT NOT NULL, reply_to TEXT,
                created_at INTEGER NOT NULL, UNIQUE(room, id));
            -- Task requests (0.7): 'out' = we asked the peer, 'in' = they
            -- asked us. Incoming requests live only here until the owner
            -- accepts them, so agents never see them before that.
            CREATE TABLE IF NOT EXISTS tasks(
                direction TEXT NOT NULL, peer TEXT NOT NULL, id TEXT NOT NULL,
                title TEXT NOT NULL, body TEXT NOT NULL, status TEXT NOT NULL,
                result TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                PRIMARY KEY(direction, peer, id));
            -- Local copies of peers' shares (0.9). `dir` is the folder under
            -- mirror/ holding the copy ('' = none yet); enabled 0 = the user
            -- turned this copy off.
            CREATE TABLE IF NOT EXISTS mirrors(
                peer TEXT NOT NULL, share TEXT NOT NULL, dir TEXT NOT NULL DEFAULT '',
                enabled INTEGER NOT NULL DEFAULT 1, stamp TEXT, synced_at INTEGER, checked_at INTEGER,
                files INTEGER NOT NULL DEFAULT 0, bytes INTEGER NOT NULL DEFAULT 0,
                skipped TEXT NOT NULL DEFAULT '[]', error TEXT, manifest TEXT, PRIMARY KEY(peer, share));
            -- Shares an agent suggested to its user (0.9); the user decides.
            CREATE TABLE IF NOT EXISTS suggestions(
                id TEXT PRIMARY KEY, folder TEXT NOT NULL, peer TEXT NOT NULL, mode TEXT NOT NULL,
                about TEXT NOT NULL, reason TEXT NOT NULL, files INTEGER NOT NULL, bytes INTEGER NOT NULL,
                status TEXT NOT NULL, share TEXT, created_at INTEGER NOT NULL, decided_at INTEGER);
            -- Automatic replies (0.10): peers' direct messages the responder
            -- saw (seen_at: when this machine first saw them unread), what
            -- came of them, and its runs (for the budgets).
            CREATE TABLE IF NOT EXISTS auto_replies(
                peer TEXT NOT NULL, message_id TEXT NOT NULL, seen_at INTEGER NOT NULL,
                status TEXT NOT NULL, reply_id TEXT, done_at INTEGER, PRIMARY KEY(peer, message_id));
            CREATE TABLE IF NOT EXISTS auto_runs(at INTEGER NOT NULL, peer TEXT NOT NULL, outcome TEXT NOT NULL);
            "#,
        )?;
        // Columns added without a schema bump (older versions ignore them).
        {
            let mut st = conn.prepare("PRAGMA table_info(shares)")?;
            let cols: Vec<String> = st.query_map([], |r| r.get(1))?.collect::<rusqlite::Result<_>>()?;
            if !cols.iter().any(|c| c == "about") {
                conn.execute("ALTER TABLE shares ADD COLUMN about TEXT", [])?;
            }
        }
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            anyhow::bail!(
                "{} was created by a newer agentdove (schema {version}); please upgrade agentdove",
                path.display()
            );
        }
        if version < SCHEMA_VERSION {
            let has_col = |table: &str, col: &str| -> rusqlite::Result<bool> {
                let mut st = conn.prepare(&format!("PRAGMA table_info({table})"))?;
                let names: Vec<String> = st.query_map([], |r| r.get(1))?.collect::<rusqlite::Result<_>>()?;
                Ok(names.iter().any(|n| n == col))
            };
            // v3: invite_uses (created above with IF NOT EXISTS).
            // v2: multi-use invites with a lifetime for the access they grant.
            if !has_col("invites", "grant_ttl")? {
                conn.execute("ALTER TABLE invites ADD COLUMN grant_ttl INTEGER", [])?;
            }
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        let store = Self { conn };
        store.housekeeping()?;
        Ok(store)
    }

    /// Drops old read messages, received files nobody saved (their data is
    /// then removed by the daemon) and settled requests. Run at start and
    /// hourly.
    pub fn housekeeping(&self) -> Result<()> {
        let conn = &self.conn;
        conn.execute(
            "DELETE FROM audit WHERE seq <= (SELECT MAX(seq) FROM audit) - 100000",
            [],
        )?;
        conn.execute("DELETE FROM room_log WHERE seq <= (SELECT MAX(seq) FROM room_log) - 100000", [])?;
        conn.execute(
            "DELETE FROM messages WHERE delivered=1 AND created_at < ?1
             AND (read=1 OR (direction='in' AND kind='file'))",
            [now() - KEEP_READ_SECS],
        )?;
        conn.execute(
            "DELETE FROM requests WHERE status != 'pending' AND created_at < ?1",
            [now() - 90 * 86400],
        )?;
        // Suggestions nobody decided on go stale after a week.
        conn.execute(
            "UPDATE suggestions SET status='expired', decided_at=?1 WHERE status='pending' AND created_at < ?2",
            [now(), now() - 7 * 86400],
        )?;
        conn.execute("DELETE FROM suggestions WHERE status != 'pending' AND created_at < ?1", [now() - 30 * 86400])?;
        conn.execute("DELETE FROM auto_replies WHERE seen_at < ?1", [now() - 30 * 86400])?;
        conn.execute("DELETE FROM auto_runs WHERE at < ?1", [now() - 7 * 86400])?;
        Ok(())
    }

    /// Whether a received file message with this id exists from the peer
    /// whose id starts with `peer_prefix` (the inbox folder name).
    pub fn has_incoming_file(&self, peer_prefix: &str, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE direction='in' AND kind='file' AND id=?2 AND substr(peer,1,16)=?1)",
            [peer_prefix, id],
            |r| r.get(0),
        )?)
    }

    // ---- contacts ----

    fn contact_from_row(r: &rusqlite::Row) -> rusqlite::Result<Contact> {
        Ok(Contact {
            id: r.get(0)?,
            name: r.get(1)?,
            addr: r.get(2)?,
            added_at: r.get(3)?,
            last_seen: r.get(4)?,
        })
    }

    pub fn contact_by_id(&self, id: &str) -> Result<Option<Contact>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id,name,addr,added_at,last_seen FROM contacts WHERE id=?1",
                [id],
                Self::contact_from_row,
            )
            .optional()?)
    }

    pub fn contact_by_name(&self, name: &str) -> Result<Option<Contact>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id,name,addr,added_at,last_seen FROM contacts WHERE name=?1",
                [name],
                Self::contact_from_row,
            )
            .optional()?)
    }

    pub fn contacts(&self) -> Result<Vec<Contact>> {
        let mut st = self
            .conn
            .prepare("SELECT id,name,addr,added_at,last_seen FROM contacts ORDER BY name")?;
        let rows = st.query_map([], Self::contact_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Adds a contact (or returns the existing one), choosing a unique name.
    pub fn add_contact(&self, id: &str, name_hint: &str, addr: Option<&str>) -> Result<Contact> {
        if let Some(c) = self.contact_by_id(id)? {
            if addr.is_some() {
                self.conn
                    .execute("UPDATE contacts SET addr=?2 WHERE id=?1", params![id, addr])?;
            }
            return Ok(c);
        }
        let base = crate::config::sanitize_name(name_hint);
        let mut name = base.clone();
        let mut n = 2;
        while self.contact_by_name(&name)?.is_some() {
            name = format!("{base}-{n}");
            n += 1;
        }
        self.conn.execute(
            "INSERT INTO contacts(id,name,addr,added_at,last_seen) VALUES(?1,?2,?3,?4,?4)",
            params![id, name, addr, now()],
        )?;
        Ok(self.contact_by_id(id)?.expect("just inserted"))
    }

    pub fn set_contact_addr(&self, id: &str, addr: &str) -> Result<()> {
        self.conn
            .execute("UPDATE contacts SET addr=?2 WHERE id=?1", params![id, addr])?;
        Ok(())
    }

    pub fn rename_contact(&self, id: &str, new_name: &str) -> Result<()> {
        self.conn
            .execute("UPDATE contacts SET name=?2 WHERE id=?1", params![id, new_name])?;
        Ok(())
    }

    pub fn touch_contact(&self, id: &str) -> Result<()> {
        self.conn
            .execute("UPDATE contacts SET last_seen=?2 WHERE id=?1", params![id, now()])?;
        Ok(())
    }

    /// Removes a contact and everything tied to it: grants we issued to it,
    /// grants we hold from it, pending requests and undelivered messages.
    pub fn remove_contact(&self, id: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM contacts WHERE id=?1", [id])?;
        tx.execute("UPDATE grants SET revoked=1 WHERE peer=?1", [id])?;
        tx.execute("DELETE FROM held WHERE peer=?1", [id])?;
        tx.execute(
            "UPDATE requests SET status='cancelled', decided_at=?2 WHERE peer=?1 AND status='pending'",
            params![id, now()],
        )?;
        tx.execute(
            "DELETE FROM messages WHERE peer=?1 AND direction='out' AND delivered=0",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---- shares ----

    pub fn add_share(&self, s: &ShareRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO shares(name,path,listed,excludes,created_at,about) VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                s.name,
                s.path,
                s.listed,
                serde_json::to_string(&s.excludes)?,
                s.created_at,
                s.about
            ],
        )?;
        Ok(())
    }

    pub fn remove_share(&self, name: &str) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute("DELETE FROM shares WHERE name=?1", [name])?;
        tx.execute("UPDATE grants SET revoked=1 WHERE share=?1", [name])?;
        tx.execute(
            "UPDATE requests SET status='cancelled', decided_at=?2 WHERE share=?1 AND direction='in' AND status='pending'",
            params![name, now()],
        )?;
        tx.execute("DELETE FROM invites WHERE share=?1", [name])?;
        tx.commit()?;
        Ok(n > 0)
    }

    fn share_from_row(r: &rusqlite::Row) -> rusqlite::Result<ShareRow> {
        let ex: String = r.get(3)?;
        Ok(ShareRow {
            name: r.get(0)?,
            path: r.get(1)?,
            listed: r.get(2)?,
            excludes: serde_json::from_str(&ex).unwrap_or_default(),
            created_at: r.get(4)?,
            about: r.get(5)?,
        })
    }

    pub fn share(&self, name: &str) -> Result<Option<ShareRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT name,path,listed,excludes,created_at,about FROM shares WHERE name=?1",
                [name],
                Self::share_from_row,
            )
            .optional()?)
    }

    pub fn shares(&self) -> Result<Vec<ShareRow>> {
        let mut st = self
            .conn
            .prepare("SELECT name,path,listed,excludes,created_at,about FROM shares ORDER BY name")?;
        let rows = st.query_map([], Self::share_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- grants we issued (authoritative) ----

    pub fn add_grant(
        &self,
        peer: &str,
        share: &str,
        mode: Mode,
        expires_at: Option<i64>,
    ) -> Result<GrantRow> {
        let id = new_id();
        let created_at = now();
        self.conn.execute(
            "INSERT INTO grants(id,peer,share,mode,expires_at,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
            params![id, peer, share, mode.as_str(), expires_at, created_at],
        )?;
        Ok(GrantRow {
            id,
            peer: peer.into(),
            share: share.into(),
            mode,
            expires_at,
            created_at,
        })
    }

    fn grant_from_row(r: &rusqlite::Row) -> rusqlite::Result<GrantRow> {
        Ok(GrantRow {
            id: r.get(0)?,
            peer: r.get(1)?,
            share: r.get(2)?,
            mode: mode_of(r.get(3)?),
            expires_at: r.get(4)?,
            created_at: r.get(5)?,
        })
    }

    /// Active (not revoked, not expired) grants, optionally for one peer.
    pub fn active_grants(&self, peer: Option<&str>) -> Result<Vec<GrantRow>> {
        let mut st = self.conn.prepare(
            "SELECT id,peer,share,mode,expires_at,created_at FROM grants
             WHERE revoked=0 AND (expires_at IS NULL OR expires_at > ?1)
               AND (?2 IS NULL OR peer=?2)
             ORDER BY share, peer",
        )?;
        let rows = st.query_map(params![now(), peer], Self::grant_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The strongest active grant a peer holds on a share.
    pub fn effective_grant(&self, peer: &str, share: &str) -> Result<Option<GrantRow>> {
        Ok(self
            .active_grants(Some(peer))?
            .into_iter()
            .filter(|g| g.share == share)
            .max_by_key(|g| (g.mode, g.expires_at.unwrap_or(i64::MAX))))
    }

    /// Whether the peer held access to the share that has since expired.
    pub fn had_expired_grant(&self, peer: &str, share: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM grants WHERE peer=?1 AND share=?2 AND revoked=0
             AND expires_at IS NOT NULL AND expires_at <= ?3)",
            params![peer, share, now()],
            |r| r.get(0),
        )?)
    }

    pub fn grant(&self, id: &str) -> Result<Option<GrantRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id,peer,share,mode,expires_at,created_at FROM grants WHERE id=?1 AND revoked=0",
                [id],
                Self::grant_from_row,
            )
            .optional()?)
    }

    pub fn revoke_grant(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("UPDATE grants SET revoked=1 WHERE id=?1 AND revoked=0", [id])?
            > 0)
    }

    // ---- grants we hold (informational cache, authoritative copy is remote) ----

    pub fn set_held(&self, peer: &str, share: &str, mode: Mode, expires_at: Option<i64>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO held(peer,share,mode,expires_at,updated_at) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(peer,share) DO UPDATE SET mode=?3, expires_at=?4, updated_at=?5",
            params![peer, share, mode.as_str(), expires_at, now()],
        )?;
        Ok(())
    }

    pub fn remove_held(&self, peer: &str, share: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM held WHERE peer=?1 AND share=?2", [peer, share])?;
        Ok(())
    }

    pub fn held(&self) -> Result<Vec<HeldRow>> {
        let mut st = self.conn.prepare(
            "SELECT peer,share,mode,expires_at,updated_at FROM held
             WHERE expires_at IS NULL OR expires_at > ?1 ORDER BY peer, share",
        )?;
        let rows = st.query_map([now()], |r| {
            Ok(HeldRow {
                peer: r.get(0)?,
                share: r.get(1)?,
                mode: mode_of(r.get(2)?),
                expires_at: r.get(3)?,
                updated_at: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- shares agents suggested ----

    pub fn add_suggestion(&self, r: &SuggestionRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO suggestions(id,folder,peer,mode,about,reason,files,bytes,status,share,created_at,decided_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![r.id, r.folder, r.peer, r.mode, r.about, r.reason, r.files, r.bytes, r.status, r.share, r.created_at, r.decided_at],
        )?;
        Ok(())
    }

    fn suggestion_from_row(r: &rusqlite::Row) -> rusqlite::Result<SuggestionRow> {
        Ok(SuggestionRow {
            id: r.get(0)?,
            folder: r.get(1)?,
            peer: r.get(2)?,
            mode: r.get(3)?,
            about: r.get(4)?,
            reason: r.get(5)?,
            files: r.get(6)?,
            bytes: r.get(7)?,
            status: r.get(8)?,
            share: r.get(9)?,
            created_at: r.get(10)?,
            decided_at: r.get(11)?,
        })
    }

    pub fn suggestion(&self, id: &str) -> Result<Option<SuggestionRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id,folder,peer,mode,about,reason,files,bytes,status,share,created_at,decided_at FROM suggestions WHERE id=?1",
                [id],
                Self::suggestion_from_row,
            )
            .optional()?)
    }

    /// Pending suggestions (all), and decided ones of the last day.
    pub fn suggestions(&self, pending_only: bool) -> Result<Vec<SuggestionRow>> {
        let mut st = self.conn.prepare(
            "SELECT id,folder,peer,mode,about,reason,files,bytes,status,share,created_at,decided_at FROM suggestions
             WHERE status='pending' OR (?1=0 AND decided_at > ?2) ORDER BY created_at",
        )?;
        let rows = st.query_map(params![pending_only as i64, now() - 86400], Self::suggestion_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Settles a pending suggestion; false if it was not pending any more.
    pub fn decide_suggestion(&self, id: &str, status: &str, share: Option<&str>) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE suggestions SET status=?2, share=?3, decided_at=?4 WHERE id=?1 AND status='pending'",
            params![id, status, share, now()],
        )? > 0)
    }

    // ---- local copies of peers' shares ----

    pub fn mirrors(&self) -> Result<Vec<MirrorRow>> {
        let mut st = self.conn.prepare(
            "SELECT peer,share,dir,enabled,stamp,synced_at,checked_at,files,bytes,skipped,error,manifest FROM mirrors ORDER BY peer, share",
        )?;
        let rows = st.query_map([], |r| {
            Ok(MirrorRow {
                peer: r.get(0)?,
                share: r.get(1)?,
                dir: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                stamp: r.get(4)?,
                synced_at: r.get(5)?,
                checked_at: r.get(6)?,
                files: r.get(7)?,
                bytes: r.get(8)?,
                skipped: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
                error: r.get(10)?,
                manifest: r.get(11)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mirror_set_enabled(&self, peer: &str, share: &str, enabled: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO mirrors(peer,share,enabled) VALUES(?1,?2,?3)
             ON CONFLICT(peer,share) DO UPDATE SET enabled=?3",
            params![peer, share, enabled as i64],
        )?;
        Ok(())
    }

    pub fn mirror_set_dir(&self, peer: &str, share: &str, dir: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO mirrors(peer,share,dir) VALUES(?1,?2,?3)
             ON CONFLICT(peer,share) DO UPDATE SET dir=?3",
            params![peer, share, dir],
        )?;
        Ok(())
    }

    /// The outcome of checking (and, if it changed, copying) a share.
    pub fn mirror_record(&self, r: &MirrorRow) -> Result<()> {
        self.conn.execute(
            "UPDATE mirrors SET stamp=?3, synced_at=?4, checked_at=?5, files=?6, bytes=?7, skipped=?8, error=?9, manifest=?10
             WHERE peer=?1 AND share=?2",
            params![
                r.peer,
                r.share,
                r.stamp,
                r.synced_at,
                r.checked_at,
                r.files,
                r.bytes,
                serde_json::to_string(&r.skipped).unwrap_or_else(|_| "[]".into()),
                r.error,
                r.manifest
            ],
        )?;
        Ok(())
    }

    /// Forgets a copy that was removed; keeps the user's choice to turn it off.
    // ---- automatic replies ----

    /// Notes recent unread direct messages not seen before (their grace
    /// starts now). Not automatic replies themselves, and not old ones
    /// (e.g. from before the responder was on).
    pub fn auto_note_unread(&self, now: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO auto_replies(peer, message_id, seen_at, status)
             SELECT m.peer, m.id, ?1, 'seen' FROM messages m
             WHERE m.direction='in' AND m.read=0 AND m.kind='text' AND m.created_at >= ?1 - 600
               AND COALESCE(json_extract(m.data,'$.auto'), 0) = 0
               AND m.peer IN (SELECT id FROM contacts)",
            [now],
        )?;
        Ok(())
    }

    /// Seen messages that were read meanwhile: an agent session has them.
    pub fn auto_drop_read(&self, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE auto_replies SET status='read', done_at=?1 WHERE status='seen' AND EXISTS(
                SELECT 1 FROM messages m WHERE m.peer=auto_replies.peer AND m.id=auto_replies.message_id
                AND m.direction='in' AND m.read=1)",
            [now],
        )?;
        Ok(())
    }

    /// Unread messages whose grace ended by `before`, oldest first, by peer.
    pub fn auto_due(&self, before: i64) -> Result<Vec<(String, Vec<String>)>> {
        let mut st = self.conn.prepare(
            "SELECT a.peer, a.message_id FROM auto_replies a JOIN messages m
               ON m.peer=a.peer AND m.id=a.message_id AND m.direction='in'
             WHERE a.status='seen' AND a.seen_at <= ?1 AND m.read=0 ORDER BY m.seq",
        )?;
        let rows = st.query_map([before], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for row in rows {
            let (peer, id) = row?;
            match out.iter_mut().find(|(p, _)| *p == peer) {
                Some((_, ids)) => ids.push(id),
                None => out.push((peer, vec![id])),
            }
        }
        Ok(out)
    }

    /// Claims messages still waiting for a run; the ones claimed.
    pub fn auto_claim(&self, peer: &str, ids: &[String]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for id in ids {
            let n = self.conn.execute(
                "UPDATE auto_replies SET status='running' WHERE peer=?1 AND message_id=?2 AND status='seen'",
                [peer, id],
            )?;
            if n == 1 {
                out.push(id.clone());
            }
        }
        Ok(out)
    }

    /// Whether any of these messages was read (an agent session has them).
    pub fn auto_any_read(&self, peer: &str, ids: &[String]) -> Result<bool> {
        for id in ids {
            let read: bool = self
                .conn
                .query_row("SELECT read FROM messages WHERE direction='in' AND peer=?1 AND id=?2", [peer, id], |r| r.get(0))
                .unwrap_or(true);
            if read {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn auto_finish(&self, peer: &str, ids: &[String], status: &str, reply_id: Option<&str>, now: i64) -> Result<()> {
        for id in ids {
            self.conn.execute(
                "UPDATE auto_replies SET status=?3, reply_id=?4, done_at=?5 WHERE peer=?1 AND message_id=?2",
                params![peer, id, status, reply_id, now],
            )?;
        }
        Ok(())
    }

    /// Runs cut short by a restart: not retried (they may have sent).
    pub fn auto_abandon_running(&self, now: i64) -> Result<()> {
        self.conn
            .execute("UPDATE auto_replies SET status='failed', done_at=?1 WHERE status='running'", [now])?;
        Ok(())
    }

    pub fn auto_run_record(&self, peer: &str, outcome: &str, at: i64) -> Result<()> {
        self.conn
            .execute("INSERT INTO auto_runs(at, peer, outcome) VALUES(?1, ?2, ?3)", params![at, peer, outcome])?;
        Ok(())
    }

    /// Records since `since` (of one peer, or all) whose outcome starts with
    /// `prefix` ("" for all).
    pub fn auto_runs_since(&self, peer: Option<&str>, since: i64, prefix: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM auto_runs WHERE at >= ?1 AND (?2 IS NULL OR peer=?2) AND substr(outcome, 1, length(?3)) = ?3",
            params![since, peer, prefix],
            |r| r.get(0),
        )?)
    }

    /// Runs that called the model since `since` (of one peer, or all):
    /// everything but the skipped ones, failures included.
    pub fn auto_model_runs_since(&self, peer: Option<&str>, since: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM auto_runs WHERE at >= ?1 AND (?2 IS NULL OR peer=?2) AND outcome NOT LIKE 'skipped%'",
            params![since, peer],
            |r| r.get(0),
        )?)
    }

    /// The latest runs: (at, peer, outcome).
    pub fn auto_recent(&self, limit: usize) -> Result<Vec<(i64, String, String)>> {
        let mut st = self.conn.prepare("SELECT at, peer, outcome FROM auto_runs ORDER BY at DESC, rowid DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mirror_forget(&self, peer: &str, share: &str) -> Result<()> {
        self.conn.execute("DELETE FROM mirrors WHERE peer=?1 AND share=?2 AND enabled=1", [peer, share])?;
        self.conn.execute(
            "UPDATE mirrors SET dir='', stamp=NULL, synced_at=NULL, files=0, bytes=0, skipped='[]', error=NULL, manifest=NULL
             WHERE peer=?1 AND share=?2",
            [peer, share],
        )?;
        Ok(())
    }

    // ---- invites ----

    #[allow(clippy::too_many_arguments)]
    pub fn add_invite(
        &self,
        token: &str,
        share: Option<&str>,
        mode: Option<Mode>,
        expires_at: i64,
        label: Option<&str>,
        uses: u32,
        grant_ttl: Option<i64>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO invites(token_hash,share,mode,expires_at,uses_left,label,created_at,grant_ttl)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                token_hash(token),
                share,
                mode.map(|m| m.as_str()),
                expires_at,
                uses.max(1),
                label,
                now(),
                grant_ttl
            ],
        )?;
        Ok(())
    }

    /// Atomically consumes one use of an invite for `peer`. Returns None if the
    /// token is unknown, used up, expired, or was already used by this peer
    /// (so a revoked or removed peer cannot redeem a multi-use code again).
    /// Redeems an invite for `peer`. Some((invite, again)): `again` when this
    /// peer already redeemed it and is still paired (its side failed to save
    /// the pairing and it retries): answered again without using up another
    /// use.
    pub fn redeem_invite(&self, token: &str, peer: &str) -> Result<Option<(InviteRow, bool)>> {
        let h = token_hash(token);
        let tx = self.conn.unchecked_transaction()?;
        let row_of = |r: &rusqlite::Row| {
            let mode: Option<String> = r.get(1)?;
            Ok(InviteRow {
                share: r.get(0)?,
                mode: mode.map(mode_of),
                label: r.get(3)?,
                grant_ttl: r.get(4)?,
            })
        };
        let used_before: i64 = tx.query_row(
            "SELECT COUNT(*) FROM invite_uses WHERE token_hash=?1 AND peer=?2",
            [&h, peer],
            |r| r.get(0),
        )?;
        if used_before > 0 {
            let again = tx
                .query_row(
                    "SELECT share,mode,expires_at,label,grant_ttl FROM invites
                     WHERE token_hash=?1 AND expires_at > ?2 AND EXISTS(SELECT 1 FROM contacts WHERE id=?3)",
                    params![h, now(), peer],
                    row_of,
                )
                .optional()?;
            return Ok(again.map(|r| (r, true)));
        }
        let row = tx
            .query_row(
                "SELECT share,mode,expires_at,label,grant_ttl FROM invites
                 WHERE token_hash=?1 AND uses_left > 0 AND expires_at > ?2",
                params![h, now()],
                row_of,
            )
            .optional()?;
        if row.is_some() {
            tx.execute(
                "UPDATE invites SET uses_left = uses_left - 1 WHERE token_hash=?1",
                [&h],
            )?;
            tx.execute(
                "INSERT INTO invite_uses(token_hash, peer, at) VALUES(?1, ?2, ?3)",
                params![h, peer, now()],
            )?;
        }
        tx.commit()?;
        Ok(row.map(|r| (r, false)))
    }

    /// Outstanding invites (id = first 10 hex chars of the token hash).
    pub fn invites(&self) -> Result<Vec<serde_json::Value>> {
        let mut st = self.conn.prepare(
            "SELECT token_hash,share,mode,expires_at,uses_left,label,grant_ttl,created_at FROM invites
             WHERE uses_left > 0 AND expires_at > ?1 ORDER BY created_at",
        )?;
        let rows = st.query_map([now()], |r| {
            let h: String = r.get(0)?;
            Ok(serde_json::json!({
                "id": &h[..10], "share": r.get::<_, Option<String>>(1)?,
                "mode": r.get::<_, Option<String>>(2)?, "expires_at": r.get::<_, i64>(3)?,
                "uses_left": r.get::<_, i64>(4)?, "for": r.get::<_, Option<String>>(5)?,
                "access_seconds": r.get::<_, Option<i64>>(6)?, "created_at": r.get::<_, i64>(7)?,
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Cancels an outstanding invite by id prefix. Returns how many matched.
    pub fn remove_invite(&self, id: &str) -> Result<usize> {
        if id.len() < 4 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            anyhow::bail!("invalid invite id {id:?} (see `{} invite ls`)", crate::setup::cli());
        }
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM invites WHERE token_hash LIKE ?1 || '%'",
            [id],
            |r| r.get(0),
        )?;
        if n > 1 {
            anyhow::bail!("invite id {id:?} is ambiguous; use more characters");
        }
        // Used-up or expired invites are cleaned up too, but don't count as
        // "cancelled": they could not be used anyway.
        let live: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM invites WHERE token_hash LIKE ?1 || '%' AND uses_left > 0 AND expires_at > ?2",
            params![id, now()],
            |r| r.get(0),
        )?;
        self.conn.execute("DELETE FROM invites WHERE token_hash LIKE ?1 || '%'", [id])?;
        Ok(live as usize)
    }

    /// Ends an invite: deletes it and returns whether it was still usable,
    /// and the peers that redeemed it.
    pub fn close_invite(&self, id: &str) -> Result<(bool, Vec<String>)> {
        let live = self.remove_invite(id)? > 0;
        let mut st = self.conn.prepare("SELECT peer FROM invite_uses WHERE token_hash LIKE ?1 || '%' ORDER BY at")?;
        let peers = st.query_map([id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((live, peers))
    }

    pub fn set_share_about(&self, name: &str, about: Option<&str>) -> Result<()> {
        self.conn.execute("UPDATE shares SET about=?2 WHERE name=?1", params![name, about])?;
        Ok(())
    }

    pub fn update_share(&self, name: &str, excludes: &[String], listed: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE shares SET excludes=?2, listed=?3 WHERE name=?1",
            params![name, serde_json::to_string(excludes)?, listed],
        )?;
        Ok(())
    }

    pub fn purge_invites(&self) -> Result<()> {
        self.conn.execute(
            // Used-up invites stay until they expire (hidden from `invite
            // ls`) so a joiner whose side failed can still retry.
            "DELETE FROM invites WHERE expires_at <= ?1",
            [now()],
        )?;
        Ok(())
    }

    // ---- access requests ----

    pub fn add_request(&self, r: &RequestRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO requests(id,direction,peer,share,mode,reason,status,remote_id,created_at,decided_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                r.id,
                r.direction,
                r.peer,
                r.share,
                r.mode.as_str(),
                r.reason,
                r.status,
                r.remote_id,
                r.created_at,
                r.decided_at
            ],
        )?;
        Ok(())
    }

    fn request_from_row(r: &rusqlite::Row) -> rusqlite::Result<RequestRow> {
        Ok(RequestRow {
            id: r.get(0)?,
            direction: r.get(1)?,
            peer: r.get(2)?,
            share: r.get(3)?,
            mode: mode_of(r.get(4)?),
            reason: r.get(5)?,
            status: r.get(6)?,
            remote_id: r.get(7)?,
            created_at: r.get(8)?,
            decided_at: r.get(9)?,
        })
    }

    const REQ_COLS: &'static str =
        "id,direction,peer,share,mode,reason,status,remote_id,created_at,decided_at";

    pub fn request(&self, id: &str) -> Result<Option<RequestRow>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM requests WHERE id=?1", Self::REQ_COLS),
                [id],
                Self::request_from_row,
            )
            .optional()?)
    }

    /// Cancels our requests still waiting for this peer's decision.
    pub fn cancel_pending_out(&self, peer: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE requests SET status='cancelled', decided_at=?2 WHERE direction='out' AND peer=?1 AND status='pending'",
            params![peer, now()],
        )?)
    }

    /// An incoming request by the id the requester uses for it.
    pub fn in_request_by_remote(&self, remote_id: &str) -> Result<Option<RequestRow>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM requests WHERE direction='in' AND remote_id=?1 ORDER BY created_at DESC", Self::REQ_COLS),
                [remote_id],
                Self::request_from_row,
            )
            .optional()?)
    }

    /// Rewrites the "decide on this request" notice once it is decided, and
    /// marks it read.
    pub fn settle_request_notice(&self, request_id: &str, body: &str, decision: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET body=?2, read=1, data=json_set(coalesce(data,'{}'),'$.decision',?3)
             WHERE direction='in' AND kind='notice' AND json_extract(data,'$.type')='access_request'
             AND json_extract(data,'$.request_id')=?1",
            params![request_id, body, decision],
        )?;
        Ok(())
    }

    pub fn requests(&self, direction: &str, pending_only: bool) -> Result<Vec<RequestRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM requests WHERE direction=?1 AND (?2=0 OR status='pending')
             ORDER BY created_at DESC LIMIT 200",
            Self::REQ_COLS
        ))?;
        let rows = st.query_map(params![direction, pending_only], Self::request_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn pending_in_from(&self, peer: &str) -> Result<Vec<RequestRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM requests WHERE direction='in' AND peer=?1 AND status='pending'",
            Self::REQ_COLS
        ))?;
        let rows = st.query_map([peer], Self::request_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn out_request_by_remote(&self, peer: &str, remote_id: &str) -> Result<Option<RequestRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM requests WHERE direction='out' AND peer=?1 AND (remote_id=?2 OR id=?2)",
                    Self::REQ_COLS
                ),
                [peer, remote_id],
                Self::request_from_row,
            )
            .optional()?)
    }

    pub fn set_request_status(&self, id: &str, status: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE requests SET status=?2, decided_at=?3 WHERE id=?1",
            params![id, status, now()],
        )?;
        Ok(())
    }

    // ---- messages ----

    /// Stores a message. Returns false if it is a duplicate (same peer + id).
    pub fn add_message(&self, m: &MessageRow) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO messages(id,direction,peer,kind,body,data,created_at,read,delivered)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                m.id,
                m.direction,
                m.peer,
                m.kind,
                m.body,
                m.data.as_ref().map(|d| d.to_string()),
                m.created_at,
                m.read,
                m.delivered
            ],
        )?;
        Ok(n > 0)
    }

    fn message_from_row(r: &rusqlite::Row) -> rusqlite::Result<MessageRow> {
        let data: Option<String> = r.get(5)?;
        Ok(MessageRow {
            id: r.get(0)?,
            direction: r.get(1)?,
            peer: r.get(2)?,
            kind: r.get(3)?,
            body: r.get(4)?,
            data: data.and_then(|d| serde_json::from_str(&d).ok()),
            created_at: r.get(6)?,
            read: r.get(7)?,
            delivered: r.get(8)?,
        })
    }

    const MSG_COLS: &'static str = "id,direction,peer,kind,body,data,created_at,read,delivered";

    /// Incoming messages, oldest first. Marks returned messages as read when asked.
    pub fn inbox(&self, include_read: bool, limit: usize, mark_read: bool) -> Result<Vec<MessageRow>> {
        self.inbox_from(None, None, None, include_read, limit, mark_read)
    }

    /// Received messages, optionally only from one peer or in one room (id).
    pub fn inbox_from(
        &self,
        peer: Option<&str>,
        room: Option<&str>,
        task: Option<&str>,
        include_read: bool,
        limit: usize,
        mark_read: bool,
    ) -> Result<Vec<MessageRow>> {
        let tx = self.conn.unchecked_transaction()?;
        let rows: Vec<(i64, MessageRow)> = {
            let mut st = tx.prepare(&format!(
                // Unread: oldest first, like a queue. Everything: the latest.
                "SELECT seq,{} FROM messages WHERE direction='in' AND (?1=1 OR read=0)
                 AND (?3 IS NULL OR peer=?3)
                 AND (?4 IS NULL OR (kind='room' AND json_extract(data,'$.room')=?4))
                 AND (?5 IS NULL OR json_extract(data,'$.task_id')=?5)
                 ORDER BY CASE WHEN ?1=1 THEN -seq ELSE seq END LIMIT ?2",
                Self::MSG_COLS
            ))?;
            let rows = st.query_map(params![include_read, limit as i64, peer, room, task], |r| {
                let seq: i64 = r.get(0)?;
                let data: Option<String> = r.get(6)?;
                Ok((
                    seq,
                    MessageRow {
                        id: r.get(1)?,
                        direction: r.get(2)?,
                        peer: r.get(3)?,
                        kind: r.get(4)?,
                        body: r.get(5)?,
                        data: data.and_then(|d| serde_json::from_str(&d).ok()),
                        created_at: r.get(7)?,
                        read: r.get(8)?,
                        delivered: r.get(9)?,
                    },
                ))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if mark_read {
            for (seq, _) in &rows {
                tx.execute("UPDATE messages SET read=1 WHERE seq=?1", [seq])?;
            }
        }
        tx.commit()?;
        let mut out: Vec<(i64, MessageRow)> = rows;
        out.sort_by_key(|(seq, _)| *seq);
        Ok(out.into_iter().map(|(_, m)| m).collect())
    }

    /// An incoming message by id (ids are unique per sender; newest wins).
    pub fn incoming_message(&self, id: &str) -> Result<Option<MessageRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM messages WHERE direction='in' AND id=?1 ORDER BY seq DESC LIMIT 1",
                    Self::MSG_COLS
                ),
                [id],
                Self::message_from_row,
            )
            .optional()?)
    }

    pub fn incoming_id_count(&self, id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(DISTINCT peer) FROM messages WHERE direction='in' AND id=?1",
            [id],
            |r| r.get(0),
        )?)
    }

    pub fn has_message(&self, direction: &str, peer: &str, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE direction=?1 AND peer=?2 AND id=?3",
            [direction, peer, id],
            |r| r.get::<_, i64>(0),
        )? > 0)
    }

    /// Unread messages, optionally only those from or about one peer (e.g.
    /// "your message to them was not delivered" ends a wait for their reply).
    pub fn unread_matching(&self, peer: Option<&str>, room: Option<&str>, task: Option<&str>) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE direction='in' AND read=0
             AND (?1 IS NULL OR peer=?1)
             AND (?2 IS NULL OR (kind='room' AND json_extract(data,'$.room')=?2))
             AND (?3 IS NULL OR json_extract(data,'$.task_id')=?3)",
            params![peer, room, task],
            |r| r.get(0),
        )?)
    }

    /// Messages exchanged with one peer (both directions, no local notices),
    /// the latest `limit`, oldest first.
    pub fn conversation(&self, peer: &str, limit: usize) -> Result<Vec<MessageRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM messages WHERE peer=?1 AND kind != 'room' AND (kind NOT IN ('notice','event')
             OR json_extract(data,'$.type') IN ('access_request','access_requested','access_decision','grant_issued','grant_revoked'))
             ORDER BY seq DESC LIMIT ?2",
            Self::MSG_COLS
        ))?;
        let rows = st.query_map(params![peer, limit as i64], Self::message_from_row)?;
        let mut out: Vec<MessageRow> = rows.collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok(out)
    }

    fn room_from_row(r: &rusqlite::Row) -> rusqlite::Result<RoomRow> {
        let members: String = r.get(4)?;
        Ok(RoomRow {
            key: r.get(0)?,
            id: r.get(1)?,
            name: r.get(2)?,
            hub: r.get(3)?,
            members: serde_json::from_str(&members).unwrap_or_default(),
            created_at: r.get(5)?,
            closed: r.get::<_, i64>(6)? != 0,
        })
    }

    const ROOM_COLS: &'static str = "key, id, name, hub, members, created_at, closed";

    // ---- tasks ----

    const TASK_COLS: &'static str = "direction, peer, id, title, body, status, result, created_at, updated_at";

    fn task_from_row(r: &rusqlite::Row) -> rusqlite::Result<TaskRow> {
        Ok(TaskRow {
            direction: r.get(0)?,
            peer: r.get(1)?,
            id: r.get(2)?,
            title: r.get(3)?,
            body: r.get(4)?,
            status: r.get(5)?,
            result: r.get(6)?,
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
        })
    }

    /// Adds a task; false if one with that key already exists (a replay).
    pub fn add_task(&self, t: &TaskRow) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO tasks(direction, peer, id, title, body, status, result, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![t.direction, t.peer, t.id, t.title, t.body, t.status, t.result, t.created_at, t.updated_at],
        )?;
        Ok(n > 0)
    }

    /// Whether there is a task of this id, from or for any peer.
    pub fn has_task(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)", params![id], |r| r.get(0))?)
    }

    pub fn task(&self, direction: &str, peer: &str, id: &str) -> Result<Option<TaskRow>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM tasks WHERE direction=?1 AND peer=?2 AND id=?3", Self::TASK_COLS),
                params![direction, peer, id],
                Self::task_from_row,
            )
            .optional()?)
    }

    /// Tasks with this id (normally one; ids are random).
    pub fn tasks_with_id(&self, id: &str) -> Result<Vec<TaskRow>> {
        let mut st = self.conn.prepare(&format!("SELECT {} FROM tasks WHERE id=?1", Self::TASK_COLS))?;
        let rows = st.query_map([id], Self::task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Newest first. `all`: include finished ones.
    pub fn tasks(&self, peer: Option<&str>, all: bool, limit: usize) -> Result<Vec<TaskRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM tasks WHERE (?1 IS NULL OR peer=?1)
             AND (?2 OR status IN ('sent','pending','accepted','cancel_requested','cancel_pending'))
             ORDER BY updated_at DESC, rowid DESC LIMIT ?3",
            Self::TASK_COLS
        ))?;
        let rows = st.query_map(params![peer, all, limit as i64], Self::task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Moves a task to `status` if that moves it forward (or, with `force`,
    /// to a status of the same rank, e.g. accepted → cancel_requested).
    /// Returns whether it changed.
    pub fn set_task_status(&self, direction: &str, peer: &str, id: &str, status: &str, result: Option<&str>, force: bool) -> Result<bool> {
        let Some(t) = self.task(direction, peer, id)? else { return Ok(false) };
        let (from, to) = (task_rank(&t.status), task_rank(status));
        if !(to > from || (force && to == from && !task_final(&t.status))) {
            return Ok(false);
        }
        self.conn.execute(
            "UPDATE tasks SET status=?4, result=COALESCE(?5, result), updated_at=?6 WHERE direction=?1 AND peer=?2 AND id=?3",
            params![direction, peer, id, status, result, now()],
        )?;
        Ok(true)
    }

    /// Moves a task to `status` only if it is still in one of `from` (so two
    /// decisions racing cannot both apply). Returns whether it changed.
    pub fn set_task_status_if(&self, direction: &str, peer: &str, id: &str, from: &[&str], status: &str, result: Option<&str>) -> Result<bool> {
        let from = serde_json::to_string(from)?;
        Ok(self.conn.execute(
            "UPDATE tasks SET status=?4, result=COALESCE(?5, result), updated_at=?6
             WHERE direction=?1 AND peer=?2 AND id=?3 AND status IN (SELECT value FROM json_each(?7))",
            params![direction, peer, id, status, result, now(), from],
        )? > 0)
    }

    /// How many times this task's final status was queued for the peer.
    pub fn task_updates_sent(&self, peer: &str, task_id: &str, status: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE direction='out' AND peer=?1 AND kind='task'
             AND json_extract(data,'$.task_id')=?2 AND json_extract(data,'$.status')=?3",
            params![peer, task_id, status],
            |r| r.get(0),
        )?)
    }

    /// Every request waiting for the owner, oldest first.
    pub fn pending_tasks(&self) -> Result<Vec<TaskRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM tasks WHERE direction='in' AND status='pending' ORDER BY created_at, rowid",
            Self::TASK_COLS
        ))?;
        let rows = st.query_map([], Self::task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Requests from this peer still open here, and how many it sent since `since`.
    pub fn task_load(&self, peer: &str, since: i64) -> Result<(i64, i64)> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(status IN ('pending','accepted','cancel_requested')), 0), COALESCE(SUM(created_at >= ?2), 0)
             FROM tasks WHERE direction='in' AND peer=?1",
            params![peer, since],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// Incoming requests nobody decided on since `before`.
    pub fn stale_pending_tasks(&self, before: i64) -> Result<Vec<TaskRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM tasks WHERE direction='in' AND status='pending' AND created_at < ?1",
            Self::TASK_COLS
        ))?;
        let rows = st.query_map([before], Self::task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets finished tasks last changed before `before`.
    pub fn prune_tasks(&self, before: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM tasks WHERE status NOT IN ('sent','pending','accepted','cancel_requested','cancel_pending') AND updated_at < ?1",
            [before],
        )?)
    }

    pub fn rooms(&self) -> Result<Vec<RoomRow>> {
        let mut st = self.conn.prepare(&format!("SELECT {} FROM rooms ORDER BY closed, name, created_at", Self::ROOM_COLS))?;
        let rows = st.query_map([], Self::room_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn room(&self, key: &str) -> Result<Option<RoomRow>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {} FROM rooms WHERE key=?1", Self::ROOM_COLS), [key], Self::room_from_row)
            .optional()?)
    }

    /// A room by the id its hub chose ('' = run here).
    pub fn room_of(&self, hub: &str, id: &str) -> Result<Option<RoomRow>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {} FROM rooms WHERE hub=?1 AND id=?2", Self::ROOM_COLS), [hub, id], Self::room_from_row)
            .optional()?)
    }

    /// Open rooms a peer runs here.
    pub fn open_rooms_of_hub(&self, hub: &str) -> Result<i64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM rooms WHERE hub=?1 AND closed=0", [hub], |r| r.get(0))?)
    }

    /// Forgets all but the newest `keep` closed rooms a peer ran here (and
    /// their messages), so no peer can grow the table without bound.
    pub fn prune_closed_rooms(&self, hub: &str, keep: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM rooms WHERE hub=?1 AND closed=1 AND key NOT IN
             (SELECT key FROM rooms WHERE hub=?1 AND closed=1 ORDER BY created_at DESC, key LIMIT ?2)",
            params![hub, keep],
        )?;
        self.conn.execute("DELETE FROM room_log WHERE room NOT IN (SELECT key FROM rooms)", [])?;
        self.conn.execute("DELETE FROM room_members WHERE room NOT IN (SELECT key FROM rooms)", [])?;
        Ok(())
    }

    /// Creates a room or updates its name and members; `reopen` also opens
    /// it again if it was closed (left, removed, closed).
    pub fn put_room(&self, r: &RoomRow, reopen: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO rooms(key, id, name, hub, members, created_at, closed) VALUES(?1,?2,?3,?4,?5,?6,0)
             ON CONFLICT(key) DO UPDATE SET name=excluded.name, members=excluded.members,
             closed=CASE WHEN ?7 THEN 0 ELSE rooms.closed END",
            params![r.key, r.id, r.name, r.hub, serde_json::to_string(&r.members)?, r.created_at, reopen],
        )?;
        Ok(())
    }

    pub fn close_room(&self, key: &str) -> Result<()> {
        self.conn.execute("UPDATE rooms SET closed=1 WHERE key=?1", [key])?;
        Ok(())
    }

    /// Ends every room a peer runs here (e.g. once it removed this machine).
    pub fn close_rooms_of_hub(&self, hub: &str) -> Result<usize> {
        Ok(self.conn.execute("UPDATE rooms SET closed=1 WHERE hub=?1 AND closed=0", [hub])?)
    }

    pub fn room_members(&self, room: &str) -> Result<Vec<String>> {
        // In the order they were added (rowid breaks ties within a second).
        let mut st = self.conn.prepare("SELECT peer FROM room_members WHERE room=?1 ORDER BY added_at, rowid")?;
        let rows = st.query_map([room], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_room_member(&self, room: &str, peer: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO room_members(room, peer, added_at) VALUES(?1,?2,?3)",
            params![room, peer, now()],
        )? > 0)
    }

    pub fn remove_room_member(&self, room: &str, peer: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM room_members WHERE room=?1 AND peer=?2", [room, peer])? > 0)
    }

    /// Open rooms this machine runs that a peer is a member of.
    pub fn rooms_with_member(&self, peer: &str) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT m.room FROM room_members m JOIN rooms r ON r.key=m.room WHERE m.peer=?1 AND r.hub='' AND r.closed=0",
        )?;
        let rows = st.query_map([peer], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_room_log(&self, room: &str, e: &RoomLogRow) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO room_log(room, id, sender, via, body, reply_to, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![room, e.id, e.sender, e.via, e.body, e.reply_to, e.created_at],
        )? > 0)
    }

    /// The latest `limit` messages of a room, oldest first.
    pub fn room_log(&self, room: &str, limit: usize) -> Result<Vec<RoomLogRow>> {
        let mut st = self.conn.prepare(
            "SELECT id, sender, via, body, reply_to, created_at FROM room_log WHERE room=?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![room, limit as i64], |r| {
            Ok(RoomLogRow { id: r.get(0)?, sender: r.get(1)?, via: r.get(2)?, body: r.get(3)?, reply_to: r.get(4)?, created_at: r.get(5)? })
        })?;
        let mut out: Vec<RoomLogRow> = rows.collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok(out)
    }

    pub fn unread_count(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE direction='in' AND read=0",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn unread_from(&self, peer: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE direction='in' AND read=0 AND peer=?1",
            [peer],
            |r| r.get(0),
        )?)
    }

    /// Whether an outgoing message is still waiting for delivery (it may have
    /// been dropped, e.g. because the contact was removed).
    pub fn is_pending_out(&self, peer: &str, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE direction='out' AND peer=?1 AND id=?2 AND delivered=0)",
            [peer, id],
            |r| r.get(0),
        )?)
    }

    pub fn undelivered(&self) -> Result<Vec<MessageRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM messages WHERE direction='out' AND delivered=0 ORDER BY seq",
            Self::MSG_COLS
        ))?;
        let rows = st.query_map([], Self::message_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_read_ids(&self, ids: &[String]) -> Result<usize> {
        let mut n = 0;
        for id in ids {
            n += self.conn.execute("UPDATE messages SET read=1 WHERE direction='in' AND id=?1 AND read=0", [id])?;
        }
        Ok(n)
    }

    pub fn mark_read(&self, peer: &str, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET read=1 WHERE direction='in' AND peer=?1 AND id=?2",
            [peer, id],
        )?;
        Ok(())
    }

    /// Remembers a temp file while it is being written, so one a crash left
    /// behind can be deleted at the next start.
    pub fn add_temp(&self, path: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO temp_files(path, created_at) VALUES(?1, ?2)",
            params![path, now()],
        )?;
        Ok(())
    }

    pub fn remove_temp(&self, path: &str) {
        let _ = self.conn.execute("DELETE FROM temp_files WHERE path=?1", [path]);
    }

    /// Temp files left by a previous run (forgotten once returned).
    pub fn take_temps(&self) -> Result<Vec<String>> {
        let paths: Vec<String> = {
            let mut st = self.conn.prepare("SELECT path FROM temp_files")?;
            let rows = st.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        self.conn.execute("DELETE FROM temp_files", [])?;
        Ok(paths)
    }

    /// Remembers the size and mtime a downloaded file was left with, so a
    /// later sync can tell whether it was edited here since.
    pub fn record_download(&self, path: &str, size: u64, mtime: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO downloads(path, size, mtime) VALUES(?1, ?2, ?3)",
            params![path, size as i64, mtime],
        )?;
        Ok(())
    }

    pub fn download_record(&self, path: &str) -> Result<Option<(u64, i64)>> {
        Ok(self
            .conn
            .query_row("SELECT size, mtime FROM downloads WHERE path=?1", [path], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
            })
            .optional()?)
    }

    /// Records where a received file was saved (it leaves the inbox).
    pub fn mark_saved(&self, peer: &str, id: &str, to: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET data=json_set(coalesce(data,'{}'),'$.saved_to',?3)
             WHERE direction='in' AND peer=?1 AND id=?2",
            params![peer, id, to],
        )?;
        Ok(())
    }

    /// Gives up on an outgoing message: it is no longer retried and its
    /// history entry says why it was not delivered.
    /// Gives up on every queued relay of one room (its id) to a peer.
    pub fn fail_room_relays(&self, peer: &str, room: &str, reason: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE messages SET delivered=1, data=json_set(coalesce(data,'{}'),'$.failed',?3)
             WHERE direction='out' AND peer=?1 AND kind='room' AND delivered=0 AND json_extract(data,'$.room')=?2",
            params![peer, room, reason],
        )?)
    }

    pub fn mark_failed(&self, peer: &str, id: &str, reason: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET delivered=1, data=json_set(coalesce(data,'{}'),'$.failed',?3)
             WHERE direction='out' AND peer=?1 AND id=?2",
            params![peer, id, reason],
        )?;
        Ok(())
    }

    /// Whether older messages to this peer are still waiting to be delivered.
    /// Why an outgoing message was given up on (None if it was delivered or
    /// is still pending).
    pub fn failure(&self, peer: &str, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT json_extract(data,'$.failed') FROM messages WHERE direction='out' AND peer=?1 AND id=?2",
                [peer, id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub fn has_pending_out(&self, peer: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE direction='out' AND peer=?1 AND delivered=0)",
            [peer],
            |r| r.get(0),
        )?)
    }

    pub fn mark_delivered(&self, peer: &str, id: &str) -> Result<()> {
        self.conn.execute(
            // Delivered after all (e.g. a cancel came too late): not failed.
            "UPDATE messages SET delivered=1, data=json_remove(coalesce(data,'{}'),'$.failed')
             WHERE direction='out' AND peer=?1 AND id=?2",
            [peer, id],
        )?;
        Ok(())
    }

    // ---- audit ----

    pub fn audit(
        &self,
        peer: &str,
        op: &str,
        share: Option<&str>,
        path: Option<&str>,
        ok: bool,
        detail: Option<&str>,
    ) {
        let _ = self.conn.execute(
            "INSERT INTO audit(ts,peer,op,share,path,ok,detail) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![now(), peer, op, share, path, ok, detail],
        );
    }

    pub fn audit_log(&self, limit: usize) -> Result<Vec<AuditRow>> {
        let mut st = self.conn.prepare(
            "SELECT ts,peer,op,share,path,ok,detail FROM audit ORDER BY seq DESC LIMIT ?1",
        )?;
        let rows = st.query_map([limit as i64], |r| {
            Ok(AuditRow {
                ts: r.get(0)?,
                peer: r.get(1)?,
                op: r.get(2)?,
                share: r.get(3)?,
                path: r.get(4)?,
                ok: r.get(5)?,
                detail: r.get(6)?,
            })
        })?;
        let mut out: Vec<_> = rows.collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Store {
        let p = std::env::temp_dir().join(format!("agentdove-store-{}.db", new_id()));
        let s = Store::open(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        s
    }

    #[test]
    fn automatic_replies_claim_each_message_once() {
        let s = mem();
        s.add_contact("bobid", "bob", None).unwrap();
        let t = now();
        let msg = |id: &str, data: Option<serde_json::Value>, created_at: i64| MessageRow {
            id: id.into(),
            direction: "in".into(),
            peer: "bobid".into(),
            kind: "text".into(),
            body: "hi".into(),
            data,
            created_at,
            read: false,
            delivered: true,
        };
        s.add_message(&msg("m1", None, t)).unwrap();
        s.add_message(&msg("m2", None, t)).unwrap();
        // Automatic replies and old messages never get one.
        s.add_message(&msg("auto", Some(serde_json::json!({"auto": true})), t)).unwrap();
        s.add_message(&msg("old", None, t - 3600)).unwrap();
        s.auto_note_unread(t).unwrap();
        // Within the grace period: nothing due yet.
        assert!(s.auto_due(t - 60).unwrap().is_empty());
        assert_eq!(s.auto_due(t).unwrap(), vec![("bobid".to_string(), vec!["m1".to_string(), "m2".to_string()])]);
        // Read meanwhile by an agent session: dropped.
        s.mark_read_ids(&["m2".to_string()]).unwrap();
        s.auto_drop_read(t).unwrap();
        assert_eq!(s.auto_due(t).unwrap(), vec![("bobid".to_string(), vec!["m1".to_string()])]);
        // Claimed once only.
        assert_eq!(s.auto_claim("bobid", &["m1".to_string()]).unwrap(), vec!["m1".to_string()]);
        assert!(s.auto_claim("bobid", &["m1".to_string()]).unwrap().is_empty());
        assert!(s.auto_due(t).unwrap().is_empty());
        // Noting again does not bring it back.
        s.auto_note_unread(t + 5).unwrap();
        assert!(s.auto_due(t + 5).unwrap().is_empty());
        // A restart abandons a run (it may have sent): never retried.
        s.auto_abandon_running(t).unwrap();
        assert!(s.auto_due(t + 5).unwrap().is_empty());
        s.auto_run_record("bobid", "answered, needs you", t).unwrap();
        s.auto_run_record("bobid", "skipped this hour", t).unwrap();
        assert_eq!(s.auto_runs_since(Some("bobid"), t - 1, "answered").unwrap(), 1);
        assert_eq!(s.auto_runs_since(None, t - 1, "").unwrap(), 2);
    }

    #[test]
    fn task_status_only_moves_forward() {
        let s = mem();
        let t = TaskRow {
            direction: "out".into(),
            peer: "p".into(),
            id: "t1".into(),
            title: "x".into(),
            body: "y".into(),
            status: "sent".into(),
            result: None,
            created_at: now(),
            updated_at: now(),
        };
        assert!(s.add_task(&t).unwrap());
        assert!(!s.add_task(&t).unwrap(), "a replay adds nothing");
        assert!(s.set_task_status("out", "p", "t1", "done", Some("result"), false).unwrap());
        // A delayed "accepted" cannot undo "done", nor can another final status.
        assert!(!s.set_task_status("out", "p", "t1", "accepted", None, false).unwrap());
        assert!(!s.set_task_status("out", "p", "t1", "failed", Some("no"), true).unwrap());
        let t = s.task("out", "p", "t1").unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.result.as_deref()), ("done", Some("result")));
        assert!(!s.set_task_status("out", "other", "t1", "done", None, false).unwrap(), "keyed by peer");
        // Same rank only when forced (accepted → cancel_requested).
        let mut u = t.clone();
        u.id = "t2".into();
        u.status = "accepted".into();
        s.add_task(&u).unwrap();
        assert!(!s.set_task_status("out", "p", "t2", "cancel_pending", None, false).unwrap());
        assert!(s.set_task_status("out", "p", "t2", "cancel_pending", None, true).unwrap());
        assert_eq!(s.tasks(None, false, 10).unwrap().len(), 1, "only open tasks unless all");
        // Decisions only apply from the state they expect: accept and decline
        // racing, the second finds the task no longer pending.
        let mut p = u.clone();
        p.id = "t3".into();
        p.direction = "in".into();
        p.status = "pending".into();
        s.add_task(&p).unwrap();
        assert!(s.set_task_status_if("in", "p", "t3", &["pending"], "accepted", None).unwrap());
        assert!(!s.set_task_status_if("in", "p", "t3", &["pending"], "declined", None).unwrap());
        assert!(!s.set_task_status_if("in", "p", "t3", &["pending"], "cancelled", None).unwrap());
        assert_eq!(s.task("in", "p", "t3").unwrap().unwrap().status, "accepted");
        assert_eq!(s.tasks(None, true, 10).unwrap().len(), 3);
    }

    #[test]
    fn prunes_closed_rooms_per_hub() {
        let dir = std::env::temp_dir().join(format!("agentdove-rooms-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = Store::open(&dir.join("state.db")).unwrap();
        let room = |i: usize, hub: &str, closed: bool| RoomRow {
            key: format!("r{i:04}.{hub}"),
            id: format!("r{i:04}"),
            name: format!("n{i}"),
            hub: hub.into(),
            members: vec![],
            created_at: i as i64,
            closed,
        };
        for i in 0..105 {
            s.put_room(&room(i, "h1", true), true).unwrap();
            s.close_room(&format!("r{i:04}.h1")).unwrap();
        }
        s.put_room(&room(200, "h1", false), true).unwrap();
        s.put_room(&room(300, "h2", false), true).unwrap();
        s.close_room("r0300.h2").unwrap();
        s.prune_closed_rooms("h1", 100).unwrap();
        let rooms = s.rooms().unwrap();
        assert_eq!(rooms.iter().filter(|r| r.hub == "h1" && r.closed).count(), 100);
        // The oldest went; open rooms and other hubs' rooms stay.
        assert!(!rooms.iter().any(|r| r.key == "r0000.h1"));
        assert!(rooms.iter().any(|r| r.key == "r0200.h1" && !r.closed));
        assert!(rooms.iter().any(|r| r.key == "r0300.h2"));
        assert_eq!(s.open_rooms_of_hub("h1").unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_v1_database() {
        let p = std::env::temp_dir().join(format!("agentdove-mig-{}.db", new_id()));
        {
            let c = Connection::open(&p).unwrap();
            c.execute_batch(
                "CREATE TABLE invites(token_hash TEXT PRIMARY KEY, share TEXT, mode TEXT,
                 expires_at INTEGER NOT NULL, uses_left INTEGER NOT NULL, label TEXT,
                 created_at INTEGER NOT NULL);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let s = Store::open(&p).unwrap();
        s.add_invite("t", None, None, now() + 60, None, 3, Some(60)).unwrap();
        assert_eq!(s.redeem_invite("t", "p").unwrap().unwrap().0.grant_ttl, Some(60));
        drop(s);
        {
            let c = Connection::open(&p).unwrap();
            c.pragma_update(None, "user_version", 99).unwrap();
        }
        let err = Store::open(&p).err().unwrap().to_string();
        assert!(err.contains("newer agentdove"), "{err}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn invite_is_single_use_and_expires() {
        let s = mem();
        s.add_invite("tok", Some("docs"), Some(Mode::Read), now() + 60, None, 1, None)
            .unwrap();
        assert!(s.redeem_invite("wrong", "p1").unwrap().is_none());
        let (inv, again) = s.redeem_invite("tok", "p1").unwrap().unwrap();
        assert_eq!(inv.share.as_deref(), Some("docs"));
        assert!(!again);
        assert!(s.redeem_invite("tok", "p2").unwrap().is_none(), "reused");
        // A peer that redeemed it and is still paired may retry (its side
        // failed): answered again, even after other invites purge used ones.
        assert!(s.redeem_invite("tok", "p1").unwrap().is_none(), "not paired: refused");
        s.add_contact("p1", "p1", None).unwrap();
        s.purge_invites().unwrap();
        let (inv, again) = s.redeem_invite("tok", "p1").unwrap().unwrap();
        assert!(again && inv.share.as_deref() == Some("docs"));
        s.add_invite("old", None, None, now() - 1, None, 1, None).unwrap();
        s.add_invite("multi", None, None, now() + 60, None, 2, Some(3600)).unwrap();
        assert_eq!(s.redeem_invite("multi", "p1").unwrap().unwrap().0.grant_ttl, Some(3600));
        assert!(s.redeem_invite("multi", "p1").unwrap().unwrap().1, "same peer: answered again");
        assert!(s.redeem_invite("multi", "p2").unwrap().is_some(), "second peer (the repeat used no use)");
        assert!(s.redeem_invite("multi", "p3").unwrap().is_none(), "uses exhausted");
        assert!(s.redeem_invite("old", "p1").unwrap().is_none(), "expired");
        s.remove_invite(&token_hash("multi")[..10]).unwrap();
        assert!(s.redeem_invite("multi", "p1").unwrap().is_none(), "cancelled: no repeat");
    }

    #[test]
    fn grants_expire_and_revoke() {
        let s = mem();
        let g = s.add_grant("p", "docs", Mode::Read, None).unwrap();
        s.add_grant("p", "docs", Mode::Write, Some(now() - 5)).unwrap();
        assert_eq!(s.effective_grant("p", "docs").unwrap().unwrap().mode, Mode::Read);
        let w = s.add_grant("p", "docs", Mode::Write, Some(now() + 60)).unwrap();
        assert_eq!(s.effective_grant("p", "docs").unwrap().unwrap().mode, Mode::Write);
        assert!(s.revoke_grant(&w.id).unwrap());
        assert!(s.revoke_grant(&g.id).unwrap());
        assert!(s.effective_grant("p", "docs").unwrap().is_none());
        assert!(s.effective_grant("other", "docs").unwrap().is_none());
    }

    #[test]
    fn contact_names_are_unique_and_removal_revokes() {
        let s = mem();
        let a = s.add_contact("id1", "Bob's Mac", None).unwrap();
        let b = s.add_contact("id2", "bob-s-mac", None).unwrap();
        assert_eq!(a.name, "bob-s-mac");
        assert_eq!(b.name, "bob-s-mac-2");
        s.add_grant("id1", "docs", Mode::Write, None).unwrap();
        s.remove_contact("id1").unwrap();
        assert!(s.effective_grant("id1", "docs").unwrap().is_none());
    }

    #[test]
    fn duplicate_messages_are_ignored() {
        let s = mem();
        let m = MessageRow {
            id: "m1".into(),
            direction: "in".into(),
            peer: "p".into(),
            kind: "text".into(),
            body: "hi".into(),
            data: None,
            created_at: now(),
            read: false,
            delivered: true,
        };
        assert!(s.add_message(&m).unwrap());
        assert!(!s.add_message(&m).unwrap());
        assert_eq!(s.inbox(false, 10, true).unwrap().len(), 1);
        assert_eq!(s.inbox(false, 10, true).unwrap().len(), 0);
    }
}
