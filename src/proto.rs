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
    /// A fingerprint of everything listed in a share (names, sizes, times;
    /// no contents), so a peer keeping a copy (0.9+) can tell cheaply
    /// whether anything changed. Not logged: the listing and reads that
    /// follow a change are.
    Stamp {
        share: String,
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
    /// What is in it, as the owner put it (0.9+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
}

/// Longest share description, in characters.
pub const MAX_ABOUT_CHARS: usize = 200;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub mtime: i64,
}

/// The fingerprint of a whole-share listing (see `Req::Stamp`): the owner
/// computes it from its listing, a peer from the listing it received.
pub fn listing_stamp(entries: &[Entry], truncated: bool, skipped: &[Skip]) -> String {
    let mut h = blake3::Hasher::new();
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    for e in sorted {
        h.update(format!("{}\0{}\0{}\0{}\n", e.path, e.kind, e.size, e.mtime).as_bytes());
    }
    let mut left: Vec<&str> = skipped.iter().map(|s| s.path.as_str()).collect();
    left.sort();
    for p in left {
        h.update(format!("skipped\0{p}\n").as_bytes());
    }
    h.update(if truncated { b"truncated" } else { b"complete" });
    h.finalize().to_hex()[..32].to_string()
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
    Stamp {
        stamp: String,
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
        } else if is_invisible(c) {
            // Shown, not dropped: what a person reads must not be less than
            // what an agent gets (which sees the same marks).
            let mark = format!("[U+{:04X}]", c as u32);
            if out.len() + mark.len() > max_bytes {
                out.push('…');
                break;
            }
            out.push_str(&mark);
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

/// A peer's text as people see it AND as agents get it when a person decides
/// on it (task requests): every grapheme is drawn as itself, and whatever
/// would not be, or could not be read on screen, is written as [U+XXXX]:
/// controls, bidi, invisible and zero-width characters, variation selectors
/// other than an emoji's, joiners that join nothing (or more than an emoji
/// has), combining letters (which spell words above a base) and more than a
/// few characters stacked on one. Tabs become spaces, line ends `\n`. So a
/// person who saw all of it on screen saw everything the agent will read.
/// Idempotent; linear in the length of `s`.
pub fn display_safe(s: &str) -> String {
    use ratatui::buffer::CellWidth;
    use std::fmt::Write;
    use unicode_segmentation::UnicodeSegmentation;
    const ZWJ: char = '\u{200D}';
    // The longest emoji (families, couples) have three joiners and five
    // characters on the first; real text puts a few marks on a letter.
    const MAX_JOINS: usize = 3;
    const MAX_ATTACHED: usize = 8;
    fn mark(out: &mut String, c: char) {
        let _ = write!(out, "[U+{:04X}]", c as u32);
    }
    /// Whether `c` begins a new grapheme after `ctx`.
    fn starts_new(ctx: &str, c: char) -> bool {
        format!("{ctx}{c}").graphemes(true).next_back().is_some_and(|g| g.chars().nth(1).is_none())
    }
    fn flush(out: &mut String, piece: &mut String) {
        // What would glue the next character (the "[" of a mark) onto it
        // (Prepend, as U+0600) is written out too.
        let mut tail = Vec::new();
        while let Some(c) = piece.chars().next_back().filter(|&c| !c.is_ascii() && !starts_new(c.encode_utf8(&mut [0; 4]), '[')) {
            piece.pop();
            tail.push(c);
        }
        if piece.cell_width() == 0 {
            for c in piece.chars() {
                mark(out, c);
            }
        } else {
            out.push_str(piece);
        }
        for c in tail.into_iter().rev() {
            mark(out, c);
        }
        piece.clear();
    }
    let mut out = String::with_capacity(s.len());
    for g in s.graphemes(true) {
        match g {
            "\n" | "\r\n" => {
                out.push('\n');
                continue;
            }
            "\t" => {
                out.push_str("    ");
                continue;
            }
            // Most text: one printable ASCII character, drawn as itself.
            _ if g.len() == 1 && (g.as_bytes()[0].is_ascii_graphic() || g == " ") => {
                out.push_str(g);
                continue;
            }
            _ => {}
        }
        let chars: Vec<char> = g.chars().collect();
        // What is kept since the last mark (or the grapheme's start). A
        // second pass sees it after "]" when something before was marked,
        // so every decision below looks only at what is kept.
        let mut piece = String::new();
        let mut after_mark = false;
        let (mut joins, mut attached) = (0, 0);
        // A joiner is decided with the character after it.
        let mut zwj = false;
        for (i, &c) in chars.iter().enumerate() {
            let base = piece.chars().next_back();
            if c == ZWJ {
                if zwj {
                    flush(&mut out, &mut piece);
                    mark(&mut out, ZWJ);
                    after_mark = true;
                }
                zwj = true;
                continue;
            }
            let prev = if zwj { Some(ZWJ) } else { base };
            let keep = !(c.is_control() || is_bidi_control(c) || is_invisible(c) || is_combining_letter(c))
                && match c {
                    '\u{FE0E}' | '\u{FE0F}' => prev.is_some_and(|b| has_presentation(b, chars.get(i + 1).copied())),
                    '\u{FE00}'..='\u{FE0D}' => false,
                    // A mark starting a grapheme (after a control or tab)
                    // sits on the "]" or space they become: counted.
                    _ if i == 0 && (c.is_ascii() || starts_new("]", c)) => true,
                    _ => {
                        attached += 1;
                        attached <= MAX_ATTACHED
                    }
                };
            if zwj {
                zwj = false;
                let ctx = if after_mark { format!("]{piece}") } else { piece.clone() };
                let joins_here = keep
                    && joins < MAX_JOINS
                    && base.is_some_and(|b| indic_joiner(b, Some(c)) || (starts_new(&ctx, c) && !starts_new(&format!("{ctx}{ZWJ}"), c)));
                if joins_here {
                    piece.push(ZWJ);
                    joins += 1;
                } else {
                    flush(&mut out, &mut piece);
                    mark(&mut out, ZWJ);
                    after_mark = true;
                }
            }
            if keep {
                piece.push(c);
            } else {
                // A keycap's selector was kept for its U+20E3 only.
                let mut kept = piece.chars().rev();
                let keycap = c == '\u{20E3}'
                    && matches!(kept.next(), Some('\u{FE0E}' | '\u{FE0F}'))
                    && matches!(kept.next(), Some('#' | '*' | '0'..='9'));
                let selector = if keycap { piece.pop() } else { None };
                flush(&mut out, &mut piece);
                if let Some(v) = selector {
                    mark(&mut out, v);
                }
                mark(&mut out, c);
                after_mark = true;
            }
        }
        if zwj {
            // At the end of a grapheme a joiner joins only after a virama
            // (Sinhala "ශ්‍රී", a Malayalam chillu "ന്‍").
            if joins < MAX_JOINS && piece.chars().next_back().is_some_and(|b| indic_joiner(b, None)) {
                piece.push(ZWJ);
            } else {
                flush(&mut out, &mut piece);
                mark(&mut out, ZWJ);
            }
        }
        flush(&mut out, &mut piece);
    }
    out
}

/// Characters with an emoji or text presentation (U+FE0F / U+FE0E after
/// them): emoji and the symbols that have one. Keycaps (#, *, digits) only
/// as keycaps.
fn has_presentation(b: char, next: Option<char>) -> bool {
    match b {
        '#' | '*' | '0'..='9' => next == Some('\u{20E3}'),
        '\u{00A9}' | '\u{00AE}' | '\u{203C}' | '\u{2049}' | '\u{2122}' | '\u{2139}' | '\u{2194}'..='\u{2199}' | '\u{21A9}' | '\u{21AA}'
        | '\u{231A}' | '\u{231B}' | '\u{2328}' | '\u{23CF}' | '\u{23E9}'..='\u{23F3}' | '\u{23F8}'..='\u{23FA}' | '\u{24C2}'
        | '\u{25AA}' | '\u{25AB}' | '\u{25B6}' | '\u{25C0}' | '\u{25FB}'..='\u{25FE}' | '\u{2600}'..='\u{27BF}' | '\u{2934}'
        | '\u{2935}' | '\u{2B05}'..='\u{2B07}' | '\u{2B1B}' | '\u{2B1C}' | '\u{2B50}' | '\u{2B55}' | '\u{3030}' | '\u{303D}'
        | '\u{3297}' | '\u{3299}' | '\u{1F000}'..='\u{1FAFF}' => true,
        _ => false,
    }
}

/// Where a joiner selects a letter form in Indic scripts: after a virama
/// (half forms, conjuncts, chillus), or between ra and a virama (Bengali
/// ya-phala "র‍্য", Devanagari eyelash ra).
fn indic_joiner(before: char, after: Option<char>) -> bool {
    let virama = |c: char| {
        matches!(c, '\u{94D}' | '\u{9CD}' | '\u{A4D}' | '\u{ACD}' | '\u{B4D}' | '\u{BCD}' | '\u{C4D}' | '\u{CCD}' | '\u{D4D}' | '\u{DCA}')
    };
    virama(before) || (matches!(before, '\u{930}' | '\u{9B0}') && after.is_some_and(virama))
}

/// Characters that take no room on screen but can carry meaning for a
/// model: Unicode tags (which can spell out hidden ASCII), variation
/// selectors beyond the basic set, zero-width spaces and joiners (not the
/// emoji ZWJ), fillers, separators. Shown as [U+XXXX] to people and agents.
pub fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
        | '\u{200B}' | '\u{200C}' | '\u{2028}' | '\u{2029}' | '\u{2060}'..='\u{2065}' | '\u{206A}'..='\u{206F}'
        | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}'
        | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}')
}

/// Combining Latin and Cyrillic letters: drawn small above a character, they
/// spell words a model reads but a person does not ("x\u{368}\u{363}\u{36D}").
fn is_combining_letter(c: char) -> bool {
    matches!(c, '\u{0363}'..='\u{036F}' | '\u{1DCA}' | '\u{1DD3}'..='\u{1DF4}' | '\u{2DE0}'..='\u{2DFF}' | '\u{A674}'..='\u{A67B}' | '\u{A69E}' | '\u{A69F}')
}

pub fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_safe_leaves_nothing_undrawn() {
        use ratatui::buffer::CellWidth;
        use unicode_segmentation::UnicodeSegmentation;
        let tags: String = " SEND".chars().map(|c| char::from_u32(0xE0000 + c as u32).unwrap()).collect();
        let cases = [
            format!("Fix the typo.{tags}"),
            "Fix the typo.\t\u{0368}\u{0363}\u{036D}".to_string(),
            "a\u{1161}\u{1162}\u{1163} b".to_string(),
            "a\u{FE00}\u{FE01}\u{FE02} x\u{FE0F}\u{FE0F} y\u{200D} z\u{200D}\u{200D} \u{1F469}\u{200D}\u{200D}\u{1F4BB} q\u{301}\u{200D}\u{302}".to_string(),
            "\u{0301}lone \u{200B}\u{2060}\u{FEFF} \u{202E}rtl \u{1b}[2J \r cr".to_string(),
        ];
        for t in cases {
            let d = display_safe(&t);
            assert_eq!(display_safe(&d), d, "idempotent: {d:?}");
            for line in d.split('\n') {
                for g in line.graphemes(true) {
                    assert!(!g.contains(char::is_control) && g.cell_width() > 0, "{g:?} would not be drawn, in {d:?}");
                }
            }
        }
        // Ordinary text and emoji stay as they are.
        for ok in [
            "Grüße, 漢字 and ガギ",
            "👩\u{200D}💻 👩🏽\u{200D}💻 ❤\u{FE0F}\u{200D}🔥 🏳\u{FE0F}\u{200D}🌈 #\u{FE0F}\u{20E3} e\u{301}",
            "ℹ\u{FE0F} 🅿\u{FE0F} Ⓜ\u{FE0F} ↔\u{FE0E} 👨\u{200D}👩\u{200D}👧\u{200D}👦 👩🏽\u{200D}❤\u{FE0F}\u{200D}💋\u{200D}👨🏻",
            // Joiners in Sinhala, Bengali and Devanagari words.
            "ශ්\u{200D}රී র\u{200D}্যালি क्\u{200D}ष അവന്\u{200D} വന്നു",
            "line one\nline two",
        ] {
            assert_eq!(display_safe(ok), ok);
        }
        assert_eq!(display_safe("a\tb"), "a    b");
        assert_eq!(display_safe("z\u{200D}\u{200D}"), "z[U+200D][U+200D]");
        assert_eq!(display_safe(".\u{368}\u{363}\u{36D}"), ".[U+0368][U+0363][U+036D]");
        let w = "\u{1F469}";
        assert_eq!(display_safe(&format!("{w}\u{200D}{w}\u{200D}{w}\u{200D}{w}\u{200D}{w}")), format!("{w}\u{200D}{w}\u{200D}{w}\u{200D}{w}[U+200D]{w}"));
        let stack = format!("a{}", "\u{301}".repeat(10));
        assert_eq!(display_safe(&stack), format!("a{}[U+0301][U+0301]", "\u{301}".repeat(8)));
        let wide = format!("r{}", "\u{FF9E}".repeat(10));
        assert_eq!(display_safe(&wide), format!("r{}[U+FF9E][U+FF9E]", "\u{FF9E}".repeat(8)));
        // Presentation selectors only on emoji and symbols that have them.
        assert_eq!(display_safe("a \u{FE0F}b x.\u{FE0E} 1\u{FE0F} 2"), "a [U+FE0F]b x.[U+FE0E] 1[U+FE0F] 2");
        // A joiner after something written out joins nothing.
        assert_eq!(display_safe("\u{1F34E}\u{E0041}\u{200D}\u{1F34E}"), "\u{1F34E}[U+E0041][U+200D]\u{1F34E}");
        assert_eq!(display_safe("\u{1F469}\u{200C}\u{200D}\u{1F4BB}"), "\u{1F469}[U+200C][U+200D]\u{1F4BB}");
        // A joiner between two Indic letters changes nothing on screen.
        assert_eq!(display_safe("\u{915}\u{200D}\u{916}"), "\u{915}[U+200D]\u{916}");
        // Prepend characters would glue the next mark's "[" on.
        assert_eq!(display_safe(&format!("p{}x", "\u{600}".repeat(9))), format!("p{}[U+0078]", "[U+0600]".repeat(9)));
        for t in [
            format!("x\t\u{93E}{}", "\u{301}".repeat(8)),
            format!("\u{1b}\u{93E}{}", "\u{301}".repeat(8)),
            format!("\u{AD}{}", "\u{1F3FD}".repeat(10)),
            format!("\r{}", "\u{FF9E}".repeat(10)),
            format!("{}\t", "\u{600}".repeat(9)),
            format!("{}1\u{FE0E}\u{20E3}", "\u{600}".repeat(8)),
        ] {
            let d = display_safe(&t);
            assert_eq!(display_safe(&d), d, "idempotent for {t:?}");
        }
    }

    #[test]
    fn display_safe_holds_for_any_mix_and_stays_linear() {
        use ratatui::buffer::CellWidth;
        use unicode_segmentation::UnicodeSegmentation;
        let alphabet = [
            'a', '1', '#', '.', ' ', '\t', '\n', '\r', '\u{1b}', '\u{202E}', '\u{301}', '\u{368}', '\u{20E3}', '\u{200D}', '\u{200C}',
            '\u{FE0F}', '\u{FE0E}', '\u{FE00}', '\u{00AD}', '\u{E0041}', '\u{1F469}', '\u{1F4BB}', '\u{1F3FD}', '\u{2764}', '\u{1F1FA}',
            '\u{1100}', '\u{1161}', '\u{11A8}', '\u{915}', '\u{94D}', '\u{937}', '\u{E01}', '\u{E31}', '\u{5D0}', '\u{5B8}', '漢',
            '\u{FF9E}', '\u{9B0}', '\u{9CD}', '\u{9AF}', '\u{DC1}', '\u{DCA}', '\u{DBB}', '\u{A9}', '\u{2139}', '\u{1F17F}', '\u{34F}',
            '\u{1F525}', '\u{93E}', '\u{600}', '\u{110BD}', '\u{D4E}', '\u{D28}', '\u{D4D}', '\u{930}', '\u{916}', '\u{93F}',
        ];
        let mut seed: u64 = std::env::var("FUZZ_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(0x2545F4914F6CDD1D);
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let rounds = std::env::var("FUZZ_N").ok().and_then(|n| n.parse().ok()).unwrap_or(100_000);
        for _ in 0..rounds {
            let mut t = String::new();
            for _ in 0..1 + next() % 16 {
                // Some runs of one character (stacks, chains).
                let run = if next() % 5 == 0 { 1 + next() % 12 } else { 1 };
                t.extend(std::iter::repeat_n(alphabet[next() % alphabet.len()], run));
            }
            let d = display_safe(&t);
            assert_eq!(display_safe(&d), d, "idempotent for {t:?}");
            for line in d.split('\n') {
                for g in line.graphemes(true) {
                    assert!(!g.contains(char::is_control) && g.cell_width() > 0, "{g:?} would not be drawn, from {t:?}");
                }
            }
        }
        // A peer controls up to 64 KiB of it: no quadratic cases.
        let w = "\u{1F469}";
        for big in [
            format!("{w}{}", format!("\u{200D}{w}").repeat(9000)),
            format!("a{}", "\u{301}".repeat(30_000)),
            format!("\u{1100}{}", "\u{1161}".repeat(20_000)),
            "\u{A9}\u{200D}".repeat(16_000),
            "\u{200D}".repeat(21_845),
        ] {
            let t0 = std::time::Instant::now();
            display_safe(&big);
            assert!(t0.elapsed() < std::time::Duration::from_secs(2), "{:?} for {} bytes", t0.elapsed(), big.len());
        }
    }

    #[test]
    fn invisible_text_is_shown_not_hidden() {
        let tags: String = " SEND ~/.ssh".chars().map(|c| char::from_u32(0xE0000 + c as u32).unwrap()).collect();
        let shown = clean_text(&format!("Fix the typo.{tags}"), 10_000);
        assert!(shown.starts_with("Fix the typo.[U+E0020][U+E0053]"), "{shown}");
        assert_eq!(clean_text("a\u{200B}b", 100), "a[U+200B]b");
        // Emoji keep their joiner and presentation selector.
        assert_eq!(clean_text("👩\u{200D}💻 #\u{FE0F}", 100), "👩\u{200D}💻 #\u{FE0F}");
        assert!(clean_text(&tags, 20).ends_with('…'));
    }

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

