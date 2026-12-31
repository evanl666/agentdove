//! Wire protocol spoken between agentdove nodes over iroh (QUIC + TLS 1.3,
//! peers authenticated by their Ed25519 public keys).
//!
//! Every request uses its own bidirectional stream:
//!   client -> server: frame(Req)
//!   server -> client: frame(Resp)            (most requests)
//!   server -> client: frame(Resp::Data) + raw bytes   (Read)
//! Writes are two-phase so the owner can refuse before any data is sent:
//!   client -> server: frame(Req::Write)
//!   server -> client: frame(Resp::Ready | Resp::Err)
//!   client -> server: raw bytes, then FIN
//!   server -> client: frame(Resp::Written | Resp::Err)

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const ALPN: &[u8] = b"agentdove/0";
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub const MAX_REASON_BYTES: usize = 2 * 1024;
pub const MAX_LIST_ENTRIES: usize = 5000;
pub const MAX_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_SEARCH_RESULTS: usize = 500;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Read,
    Write,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Read => "read",
            Mode::Write => "write",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "read" | "r" | "ro" | "read-only" => Ok(Mode::Read),
            "write" | "w" | "rw" | "read-write" => Ok(Mode::Write),
            other => bail!("unknown access mode {other:?} (expected read or write)"),
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Req {
    /// Liveness check; also announces the caller's current address so the
    /// callee can reach it later even without DNS discovery.
    Hello {
        #[serde(default)]
        addr: Option<iroh::EndpointAddr>,
    },
    RedeemInvite {
        token: String,
        name: String,
        #[serde(default)]
        addr: Option<iroh::EndpointAddr>,
    },
    Message {
        id: String,
        kind: String,
        body: String,
        #[serde(default)]
        data: Option<serde_json::Value>,
        sent_at: i64,
    },
    RequestAccess {
        id: String,
        share: String,
        mode: Mode,
        reason: String,
    },
    ListShares,
    List {
        share: String,
        path: String,
        recursive: bool,
        limit: usize,
    },
    Stat {
        share: String,
        path: String,
    },
    Read {
        share: String,
        path: String,
        offset: u64,
        len: Option<u64>,
    },
    Write {
        share: String,
        path: String,
        len: u64,
    },
    /// Pushes a file to the peer's inbox (two-phase like Write).
    SendFile {
        id: String,
        name: String,
        len: u64,
        #[serde(default)]
        note: String,
        #[serde(default)]
        reply_to: Option<String>,
    },
    /// Searches file names and text contents inside a share.
    Search {
        share: String,
        #[serde(default)]
        path: String,
        query: String,
        #[serde(default)]
        regex: bool,
        #[serde(default)]
        case_sensitive: bool,
        max_results: usize,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Match {
    pub path: String,
    /// 0 for a file-name match.
    pub line: u64,
    pub text: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GrantInfo {
    pub share: String,
    pub mode: Mode,
    pub expires_at: Option<i64>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RemoteShare {
    pub name: String,
    /// The caller's current access level, if any.
    pub access: Option<Mode>,
    pub expires_at: Option<i64>,
    pub listed: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub mtime: i64,
}

/// An entry a listing had to leave out, and why.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Skip {
    pub path: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Resp {
    Ok,
    Hello {
        name: String,
        /// agentdove version (0.7+; older peers do not send it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    Invited {
        name: String,
        grant: Option<GrantInfo>,
    },
    Shares {
        shares: Vec<RemoteShare>,
    },
    Entries {
        entries: Vec<Entry>,
        truncated: bool,
        /// Entries left out (unreadable, unsupported names, links). Older
        /// versions neither send nor read it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skipped: Vec<Skip>,
    },
    Stat {
        entry: Entry,
    },
    Data {
        len: u64,
        size: u64,
        mtime: i64,
    },
    Ready,
    Written {
        size: u64,
    },
    Pending {
        request_id: String,
    },
    Matches {
        matches: Vec<Match>,
        /// More results than were returned (or, from older versions, also
        /// not every file searched).
        truncated: bool,
        files_scanned: u64,
        /// Not every file was searched (share too large, time or size limit).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        incomplete: bool,
        /// What could not be searched, and why (at most 20).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        not_searched: Vec<String>,
    },
    AlreadyGranted {
        grant: GrantInfo,
    },
    Err {
        code: String,
        message: String,
    },
}

pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, v: &T) -> Result<()> {
    let buf = serde_json::to_vec(v)?;
    if buf.len() > MAX_FRAME {
        bail!("frame too large ({} bytes)", buf.len());
    }
    w.write_all(&(buf.len() as u32).to_be_bytes()).await?;
    w.write_all(&buf).await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(r: &mut R) -> Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        bail!("peer sent an oversized frame ({len} bytes)");
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

/// Removes control characters (including ANSI escape sequences' ESC byte) from
/// strings that came from a remote peer before they are shown to humans.
pub fn clean_text(s: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_bytes));
    for c in s.chars() {
        let c = if c == '\n' || c == '\t' {
            c
        } else if c.is_control() || is_bidi_control(c) {
            continue;
        } else {
            c
        };
        if out.len() + c.len_utf8() > max_bytes {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

pub fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_strips_escapes_and_truncates() {
        assert_eq!(clean_text("hi\x1b[31mred\x07", 100), "hi[31mred");
        assert_eq!(clean_text("a\u{202E}b", 100), "ab");
        assert_eq!(clean_text("line1\nline2", 100), "line1\nline2");
        assert_eq!(clean_text("abcdef", 3), "abc…");
    }

    #[tokio::test]
    async fn frame_roundtrip_and_limit() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Req::Hello { addr: None }).await.unwrap();
        let req: Req = read_frame(&mut buf.as_slice()).await.unwrap();
        assert!(matches!(req, Req::Hello { addr: None }));

        let mut bad = Vec::new();
        bad.extend_from_slice(&((MAX_FRAME as u32) + 1).to_be_bytes());
        let err = read_frame::<_, Req>(&mut bad.as_slice()).await.unwrap_err();
        assert!(err.to_string().contains("oversized"));
    }
}
