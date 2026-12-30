//! Confines every remote file operation to a share's root directory.
//!
//! Guarantees (for remote peers):
//! * only relative paths without `..` are accepted;
//! * symlinks are resolved and must stay inside the share root;
//! * secret-looking files (keys, .env, .git, ...) are invisible and unwritable,
//!   matched case-insensitively and on every path prefix;
//! * only regular files and directories are exposed;
//! * writes never follow a symlink at the target and never create symlinks.

use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::proto::{Entry, Skip};

/// Deepest path (in components) a peer may name.
pub const MAX_DEPTH: usize = 64;
/// Most left-out entries one listing reports.
const MAX_SKIPS: usize = 200;

/// A listing, and the entries it had to leave out (so a download can say
/// what it is missing instead of silently omitting it).
pub struct Listing {
    pub entries: Vec<Entry>,
    pub truncated: bool,
    pub skipped: Vec<Skip>,
}

/// Why an entry could not be read (fixed text: OS messages may name paths).
fn unreadable(e: &std::io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => "could not be read on the owner's machine (permission denied)",
        Some(libc::ENAMETOOLONG) => "could not be read: the path is too long",
        _ => "could not be read on the owner's machine",
    }
}

/// A file name made safe to show: control and bidi characters escaped.
pub fn shown_name(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_control() || crate::proto::is_bidi_control(c) {
            s.extend(c.escape_unicode());
        } else {
            s.push(c);
        }
    }
    s
}

pub const DEFAULT_EXCLUDES: &[&str] = &[
    "**/.git",
    "**/.ssh",
    "**/.gnupg",
    "**/.aws",
    "**/.azure",
    "**/.kube",
    "**/.docker",
    "**/.config/gcloud",
    "**/.agentdove",
    "**/.env*",
    "**/*.env",
    "**/*.tfstate",
    "**/*.tfstate.*",
    "**/credentials.json",
    "**/.htpasswd",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/*.jks",
    "**/*.keystore",
    "**/id_rsa*",
    "**/id_dsa*",
    "**/id_ecdsa*",
    "**/id_ed25519*",
    "**/.npmrc",
    "**/.pypirc",
    "**/.netrc",
    "**/.git-credentials",
    "**/*.kdbx",
    "**/*.agentdove-partial",
    "**/.agentdove-*",
    "**/*.agentdove-tmp*",
];

/// Additional names that must never be *written* by a peer (into a share) or
/// by a download (into a local directory): files that tools execute or load
/// automatically when a folder is opened or a shell starts.
pub const DANGEROUS_WRITES: &[&str] = &[
    "**/.vscode",
    "**/.idea",
    "**/.claude",
    "**/.cursor",
    "**/.codex",
    "**/.copilot",
    "**/.mcp.json",
    "**/.envrc",
    "**/.gitmodules",
    "**/.bashrc",
    "**/.bash_profile",
    "**/.bash_login",
    "**/.profile",
    "**/.zshrc",
    "**/.zshenv",
    "**/.zprofile",
    "**/.zlogin",
    "**/.config/fish",
    // Agent instruction / memory / skill / hook files that agents load as
    // trusted guidance or execute (e.g. Copilot CLI .github/hooks, Codex
    // AGENTS.override.md, .agents/skills). Whole directories are covered so
    // new agent features do not reopen the gap.
    "**/CLAUDE*.md",
    "**/AGENT*.md",
    "**/GEMINI*.md",
    "**/.gemini",
    "**/.github",
    "**/.agents",
    "**/.agent",
    "**/.cursorrules",
    "**/.windsurfrules",
    "**/.windsurf",
    "**/.clinerules",
    "**/.roo",
    "**/.continue",
    // Hook runners that execute repository files on commit.
    "**/.husky",
    "**/.pre-commit-config.yaml",
    // Without a HEAD (or a commondir/gitdir pointer) git never treats a
    // directory as a repository, so planted git config cannot run commands.
    "**/HEAD",
    "**/commondir",
    "**/gitdir",
];

/// Approximates Unicode case folding (e.g. U+017F `ſ` -> `s`, U+212A Kelvin
/// sign -> `k`), which case-insensitive filesystems such as APFS apply when
/// looking up names. Exclusion globs are matched against both the raw and the
/// folded spelling so lookalikes cannot sneak past them.
/// A file name as a case- and normalization-insensitive disk (APFS) sees it:
/// two names with the same key are the same file there.
pub fn name_key(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    fold(&s.nfc().collect::<String>())
}

pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            // Full case folding maps both to "ss" (APFS resolves `.ẞh` to `.ssh`).
            '\u{DF}' | '\u{1E9E}' => out.push_str("ss"),
            _ => out.extend(c.to_uppercase().flat_map(|u| u.to_lowercase())),
        }
    }
    out
}

fn matches_any(set: &GlobSet, comps: &[String]) -> bool {
    let folded: Vec<String> = comps.iter().map(|c| fold(c)).collect();
    (1..=comps.len()).any(|i| set.is_match(comps[..i].join("/")) || set.is_match(folded[..i].join("/")))
}

#[derive(Debug, Clone)]
pub struct SandboxError {
    pub code: &'static str,
    pub message: String,
}

impl SandboxError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    fn not_found() -> Self {
        Self::new("not_found", "no such file or directory in this share")
    }
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SandboxError {}

impl From<std::io::Error> for SandboxError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::NotFound {
            Self::not_found()
        } else {
            Self::new("io_error", e.to_string())
        }
    }
}

type SResult<T> = Result<T, SandboxError>;

pub fn build_excludes(extra: &[String]) -> anyhow::Result<GlobSet> {
    build_globs(DEFAULT_EXCLUDES.iter().copied().chain(extra.iter().map(|s| s.as_str())))
}

/// Patterns that may never be written: secrets plus auto-executed config.
pub fn build_write_excludes(extra: &[String]) -> anyhow::Result<GlobSet> {
    build_globs(
        DEFAULT_EXCLUDES
            .iter()
            .chain(DANGEROUS_WRITES.iter())
            .copied()
            .chain(extra.iter().map(|s| s.as_str())),
    )
}

fn build_globs<'a>(patterns: impl Iterator<Item = &'a str>) -> anyhow::Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        // gitignore style: `dir/` means that directory (and so everything in it).
        let p = p.trim_end_matches('/');
        // "**", "**/" or "/": the whole share. Excludes are a privacy
        // boundary, so never drop one.
        let pat = if p.is_empty() || p == "**" {
            "**".to_string()
        } else if p.starts_with("**/") || p.starts_with('/') {
            p.trim_start_matches('/').to_string()
        } else {
            format!("**/{p}")
        };
        b.add(
            GlobBuilder::new(&pat)
                .literal_separator(true)
                .case_insensitive(true)
                .build()?,
        );
    }
    Ok(b.build()?)
}

/// Splits a share-relative path into safe components. A leading `/` is treated
/// as the share root. `..`, NUL and backslashes are rejected.
pub fn normalize_rel(rel: &str) -> SResult<Vec<String>> {
    if rel.len() > 4096 {
        return Err(SandboxError::new("invalid_path", "path is too long"));
    }
    // Bidi controls make a name display differently than it is (e.g. "invoice" U+202E "fdp.exe").
    if rel.contains('\\') || rel.chars().any(|c| c.is_control() || crate::proto::is_bidi_control(c)) {
        return Err(SandboxError::new(
            "invalid_path",
            "path contains a forbidden character",
        ));
    }
    let mut out = Vec::new();
    for part in rel.split('/') {
        match part {
            "" | "." => continue,
            ".." => {
                return Err(SandboxError::new(
                    "invalid_path",
                    "'..' is not allowed in share paths",
                ));
            }
            p => out.push(p.to_string()),
        }
    }
    if out.len() > MAX_DEPTH {
        return Err(SandboxError::new("invalid_path", "path is too deep"));
    }
    Ok(out)
}

fn rel_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

fn mtime(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub struct Resolved {
    pub abs: PathBuf,
    pub rel: String,
    pub meta: fs::Metadata,
}

impl Resolved {
    pub fn entry(&self) -> Entry {
        Entry {
            path: self.rel.clone(),
            kind: if self.meta.is_dir() { "dir" } else { "file" }.into(),
            size: if self.meta.is_dir() { 0 } else { self.meta.len() },
            mtime: mtime(&self.meta),
        }
    }
}

pub struct Share {
    pub name: String,
    pub root: PathBuf,
    excludes: GlobSet,
    write_excludes: GlobSet,
    /// Canonical directories that must never be exposed (agentdove's own state).
    forbidden: Vec<PathBuf>,
}

impl Share {
    /// Hides `dir` (e.g. the agentdove home with the node's secret key) even if
    /// it lies inside the share.
    pub fn forbid(mut self, dir: &Path) -> Self {
        if let Ok(c) = fs::canonicalize(dir) {
            self.forbidden.push(c);
        }
        self
    }

    fn is_forbidden(&self, p: &Path) -> bool {
        self.forbidden.iter().any(|f| p.starts_with(f))
    }

    pub fn open(name: &str, path: &Path, extra_excludes: &[String]) -> SResult<Self> {
        let root = fs::canonicalize(path).map_err(|_| {
            SandboxError::new("share_unavailable", "the shared directory is not available")
        })?;
        if !root.is_dir() {
            return Err(SandboxError::new(
                "share_unavailable",
                "the shared path is not a directory",
            ));
        }
        let excludes = build_excludes(extra_excludes)
            .map_err(|e| SandboxError::new("config_error", e.to_string()))?;
        let write_excludes = build_write_excludes(extra_excludes)
            .map_err(|e| SandboxError::new("config_error", e.to_string()))?;
        Ok(Self {
            name: name.to_string(),
            root,
            excludes,
            write_excludes,
            forbidden: Vec::new(),
        })
    }

    pub fn is_excluded(&self, comps: &[String]) -> bool {
        matches_any(&self.excludes, comps)
    }

    fn is_write_excluded(&self, comps: &[String]) -> bool {
        matches_any(&self.write_excludes, comps)
    }

    /// Canonical path inside the root, or None if it escapes.
    fn inside(&self, canon: &Path) -> Option<Vec<String>> {
        if self.is_forbidden(canon) {
            return None;
        }
        canon
            .strip_prefix(&self.root)
            .ok()
            .map(rel_components)
    }

    pub fn resolve_existing(&self, rel: &str) -> SResult<Resolved> {
        let comps = normalize_rel(rel)?;
        if self.is_excluded(&comps) {
            return Err(SandboxError::not_found());
        }
        let joined = comps.iter().fold(self.root.clone(), |p, c| p.join(c));
        let canon = fs::canonicalize(&joined).map_err(|_| SandboxError::not_found())?;
        let real = self.inside(&canon).ok_or_else(SandboxError::not_found)?;
        if self.is_excluded(&real) {
            return Err(SandboxError::not_found());
        }
        let meta = fs::metadata(&canon)?;
        if !meta.is_dir() && !meta.is_file() {
            return Err(SandboxError::not_found());
        }
        Ok(Resolved {
            abs: canon,
            rel: comps.join("/"),
            meta,
        })
    }

    pub fn resolve_file(&self, rel: &str) -> SResult<Resolved> {
        let r = self.resolve_existing(rel)?;
        if !r.meta.is_file() {
            return Err(SandboxError::new("not_a_file", "path is a directory"));
        }
        Ok(r)
    }

    pub fn list(&self, rel: &str, recursive: bool, limit: usize) -> SResult<Listing> {
        let start = self.resolve_existing(rel)?;
        if start.meta.is_file() {
            return Ok(Listing { entries: vec![start.entry()], truncated: false, skipped: Vec::new() });
        }
        let mut entries = Vec::new();
        let mut truncated = false;
        let mut skipped = Vec::new();
        // Entries that exist but cannot be listed are reported (never
        // excluded or forbidden ones: those stay invisible), so a download
        // can say what it is missing.
        let mut skip = |path: String, reason: &str| {
            if skipped.len() < MAX_SKIPS {
                skipped.push(Skip { path, reason: reason.to_string() });
            } else if skipped.len() == MAX_SKIPS {
                skipped.push(Skip { path: "…".into(), reason: "more entries were left out".into() });
            }
        };
        let mut stack = vec![(start.abs.clone(), start.rel.clone())];
        'outer: while let Some((dir, drel)) = stack.pop() {
            let shown_dir = if drel.is_empty() { ".".to_string() } else { drel.clone() };
            let mut items: Vec<_> = match fs::read_dir(&dir) {
                Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
                Err(e) => {
                    skip(shown_dir, unreadable(&e));
                    continue;
                }
            };
            items.sort_by_key(|e| e.file_name());
            for de in items {
                let join = |name: &str| if drel.is_empty() { name.to_string() } else { format!("{drel}/{name}") };
                let raw = de.file_name();
                let name = match raw.to_str() {
                    Some(n) if !n.contains('\\') && !n.chars().any(|c| c.is_control() || crate::proto::is_bidi_control(c)) => {
                        n.to_string()
                    }
                    _ => {
                        let lossy = raw.to_string_lossy();
                        let comps: Vec<String> = join(&lossy).split('/').map(|s| s.to_string()).collect();
                        if !self.is_excluded(&comps) && !self.is_forbidden(&de.path()) {
                            skip(join(&shown_name(&lossy)), "unsupported file name (control or bidi characters, a backslash or invalid UTF-8)");
                        }
                        continue;
                    }
                };
                let crel = join(&name);
                let comps: Vec<String> = crel.split('/').map(|s| s.to_string()).collect();
                if self.is_excluded(&comps) || self.is_forbidden(&de.path()) {
                    continue;
                }
                let Ok(ft) = de.file_type() else {
                    skip(crel, "could not be read");
                    continue;
                };
                let (meta, follow) = if ft.is_symlink() {
                    // Links that lead outside the share, to hidden files or
                    // nowhere stay invisible, like what they point to.
                    let Ok(canon) = fs::canonicalize(de.path()) else {
                        continue;
                    };
                    let real = match self.inside(&canon) {
                        Some(real) if !self.is_excluded(&real) => real,
                        _ => continue,
                    };
                    match fs::metadata(&canon) {
                        Ok(m) => {
                            if recursive && m.is_dir() {
                                let target = if real.is_empty() { ".".to_string() } else { real.join("/") };
                                skip(crel.clone(), &format!("a link to the folder '{target}' in this share (not followed; fetch that folder instead)"));
                            }
                            (m, false)
                        }
                        Err(e) => {
                            skip(crel, unreadable(&e));
                            continue;
                        }
                    }
                } else {
                    match de.metadata() {
                        Ok(m) => (m, true),
                        Err(e) => {
                            skip(crel, unreadable(&e));
                            continue;
                        }
                    }
                };
                if !meta.is_dir() && !meta.is_file() {
                    skip(crel, "not a regular file or folder");
                    continue;
                }
                entries.push(Entry {
                    path: crel.clone(),
                    kind: if meta.is_dir() { "dir" } else { "file" }.into(),
                    size: if meta.is_dir() { 0 } else { meta.len() },
                    mtime: mtime(&meta),
                });
                if entries.len() >= limit {
                    truncated = true;
                    break 'outer;
                }
                if recursive && follow && meta.is_dir() {
                    if comps.len() >= MAX_DEPTH {
                        skip(crel, "contents not listed: nested more than 64 folders deep");
                    } else {
                        stack.push((de.path(), crel));
                    }
                }
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        skipped.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Listing { entries, truncated, skipped })
    }

    /// Validates a write target, creating missing parent directories inside
    /// the share. Returns the absolute target path (with on-disk parent names).
    pub fn prepare_write(&self, rel: &str) -> SResult<PathBuf> {
        let forbidden_path = || {
            SandboxError::new(
                "forbidden_path",
                "this path matches a protected pattern and cannot be written",
            )
        };
        let comps = normalize_rel(rel)?;
        let Some((last, parents)) = comps.split_last() else {
            return Err(SandboxError::new("invalid_path", "a file path is required"));
        };
        if self.is_write_excluded(&comps) {
            return Err(forbidden_path());
        }
        let mut cur = self.root.clone();
        for c in parents {
            let next = cur.join(c);
            match fs::symlink_metadata(&next) {
                Ok(m) if m.file_type().is_symlink() => {
                    let canon = fs::canonicalize(&next)
                        .map_err(|_| SandboxError::new("invalid_path", "broken symlink in path"))?;
                    match self.inside(&canon) {
                        Some(real) if !self.is_write_excluded(&real) && canon.is_dir() => cur = canon,
                        _ => {
                            return Err(SandboxError::new(
                                "invalid_path",
                                "path leaves the share through a symlink",
                            ));
                        }
                    }
                }
                Ok(m) if m.is_dir() => {
                    // Never descend into agentdove's own state (or other
                    // forbidden places), not even to create directories.
                    if fs::canonicalize(&next).map_or(true, |c| self.is_forbidden(&c)) {
                        return Err(SandboxError::new("invalid_path", "invalid or unsafe path"));
                    }
                    cur = next
                }
                Ok(_) => {
                    return Err(SandboxError::new(
                        "invalid_path",
                        "a parent path component is not a directory",
                    ));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&next)?;
                    cur = next;
                }
                Err(e) => return Err(e.into()),
            }
        }
        // Re-check using the names the filesystem actually resolved to: on
        // case/Unicode-insensitive filesystems a lookalike spelling can open an
        // existing protected directory.
        let real_parent = fs::canonicalize(&cur)?;
        let parent_comps = self
            .inside(&real_parent)
            .ok_or_else(|| SandboxError::new("invalid_path", "path leaves the share"))?;
        let mut all = parent_comps.clone();
        all.push(last.clone());
        if self.is_write_excluded(&all) {
            return Err(forbidden_path());
        }
        let target = real_parent.join(last);
        match fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_symlink() => Err(SandboxError::new(
                "invalid_path",
                "refusing to write through a symlink",
            )),
            Ok(m) if m.is_dir() => Err(SandboxError::new("not_a_file", "that path is a directory; add the file name")),
            Ok(m) if !m.is_file() => Err(SandboxError::new(
                "invalid_path",
                "path is not a regular file",
            )),
            Ok(m) => {
                use std::os::unix::fs::PermissionsExt;
                if m.permissions().mode() & 0o200 == 0 {
                    return Err(SandboxError::new("read_only", "the file is read-only on the owner's machine"));
                }
                // Existing file: check the on-disk spelling of its name too.
                let real = fs::canonicalize(&target)?;
                match self.inside(&real) {
                    Some(rc) if !self.is_write_excluded(&rc) => Ok(target),
                    _ => Err(forbidden_path()),
                }
            }
            Err(_) => Ok(target),
        }
    }
}

/// Validates a peer-supplied relative path for writing into a local directory
/// (downloads): safe components only, no secrets, no auto-executed config.
pub fn local_write_rel(rel: &str) -> anyhow::Result<Vec<String>> {
    // Error messages deliberately do not echo the (peer-controlled) path.
    let comps = normalize_rel(rel).map_err(|e| anyhow::anyhow!("unsafe path: {}", e.message))?;
    if comps.is_empty() {
        anyhow::bail!("empty path");
    }
    if is_protected_local(&comps)? {
        anyhow::bail!("refusing to write a protected path (secrets, git internals, agent or editor config)");
    }
    Ok(comps)
}

/// True if writing these components locally would touch a protected name.
pub fn is_protected_local(comps: &[String]) -> anyhow::Result<bool> {
    let set = build_write_excludes(&[])?;
    Ok(matches_any(&set, comps))
}

/// Directories in a listing that look like a git repository (bare layout:
/// HEAD + config + objects/refs). Writing their `config`/`hooks` locally would
/// let the sender run commands when someone runs git there.
pub fn bare_repo_dirs(paths: &[String]) -> std::collections::HashSet<String> {
    use std::collections::{HashMap, HashSet};
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    for p in paths {
        // Fold directory names too: on case-insensitive filesystems `app/`
        // and `APP/` are the same directory.
        let comps: Vec<String> = p.split('/').map(fold).collect();
        for i in 0..comps.len() {
            let dir = comps[..i].join("/");
            seen.entry(dir).or_default().insert(comps[i].clone());
        }
    }
    seen.into_iter()
        .filter(|(_, names)| {
            names.contains("head")
                && names.contains("config")
                && (names.contains("objects") || names.contains("refs"))
        })
        .map(|(d, _)| d)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn exclude_everything_patterns_are_honoured() {
        for p in ["**", "**/", "/"] {
            let g = build_globs([p].into_iter()).unwrap();
            assert!(g.is_match("p.txt") && g.is_match("a/b.txt"), "{p:?} must hide everything");
        }
    }

    #[test]
    fn name_key_matches_names_apfs_treats_as_one() {
        assert_eq!(name_key("Caf\u{e9}.md"), name_key("cafe\u{301}.MD"));
        assert_eq!(name_key("Copy.bin"), name_key("copy.bin"));
        assert_ne!(name_key("a.md"), name_key("b.md"));
    }

    fn setup() -> (tempdir::Dir, Share) {
        let d = tempdir::Dir::new();
        let root = d.path().join("share");
        fs::create_dir_all(root.join("docs/sub")).unwrap();
        fs::write(root.join("docs/a.md"), "hello").unwrap();
        fs::write(root.join("docs/sub/b.md"), "bee").unwrap();
        fs::write(root.join(".env"), "SECRET=1").unwrap();
        fs::write(root.join("docs/.ENV.local"), "SECRET=2").unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/config"), "x").unwrap();
        fs::write(root.join("server.KEY"), "k").unwrap();
        fs::write(d.path().join("outside.txt"), "outside").unwrap();
        symlink(d.path().join("outside.txt"), root.join("escape.txt")).unwrap();
        symlink(d.path(), root.join("escape_dir")).unwrap();
        symlink(root.join(".env"), root.join("innocent.txt")).unwrap();
        symlink(root.join("docs/a.md"), root.join("alias.md")).unwrap();
        let share = Share::open("s", &root, &["*.secret".to_string()]).unwrap();
        (d, share)
    }

    #[test]
    fn rejects_traversal_and_bad_chars() {
        for bad in ["../x", "docs/../../x", "a\\b", "a\0b", "evil\x1b[31m.txt", "a\nb"] {
            assert!(normalize_rel(bad).is_err(), "{bad}");
        }
        assert_eq!(normalize_rel("/docs/./a.md").unwrap(), vec!["docs", "a.md"]);
    }

    #[test]
    fn reads_are_confined() {
        let (_d, s) = setup();
        assert_eq!(s.resolve_file("docs/a.md").unwrap().rel, "docs/a.md");
        assert_eq!(s.resolve_file("alias.md").unwrap().meta.len(), 5);
        for hidden in [
            ".env",
            "docs/.ENV.local",
            ".git/config",
            "server.KEY",
            "escape.txt",
            "escape_dir/outside.txt",
            "innocent.txt",
        ] {
            let e = s.resolve_existing(hidden).err().unwrap_or_else(|| panic!("{hidden} visible"));
            assert_eq!(e.code, "not_found", "{hidden}");
        }
    }

    #[test]
    fn listing_hides_protected_and_escaping_entries() {
        let (_d, s) = setup();
        let l = s.list("", true, 100).unwrap();
        let paths: Vec<_> = l.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(!l.truncated);
        assert_eq!(paths, vec!["alias.md", "docs", "docs/a.md", "docs/sub", "docs/sub/b.md"]);
        // Links that lead outside or to hidden files stay invisible: not
        // even reported as left out.
        assert!(l.skipped.is_empty(), "{:?}", l.skipped);
        let l = s.list("", true, 2).unwrap();
        assert!(l.truncated);
        assert_eq!(l.entries.len(), 2);
    }

    #[test]
    fn listing_reports_what_it_leaves_out() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempdir::Dir::new();
        let root = d.path().join("s");
        fs::create_dir_all(root.join("real/sub")).unwrap();
        fs::write(root.join("real/sub/r.txt"), "r").unwrap();
        symlink(root.join("real"), root.join("linkdir")).unwrap();
        fs::create_dir_all(root.join("locked")).unwrap();
        fs::write(root.join("locked/s.txt"), "s").unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        fs::write(root.join("nl\nname.txt"), "n").unwrap();
        fs::write(root.join("hidden\n.env"), "SECRET").unwrap();
        fs::write(root.join("report\u{202E}fdp.exe"), "b").unwrap();
        let mut deep = root.join("deep");
        for _ in 0..MAX_DEPTH {
            deep = deep.join("d");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f.txt"), "f").unwrap();
        let s = Share::open("s", &root, &[]).unwrap();
        let l = s.list("", true, 1000).unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        let why = |p: &str| l.skipped.iter().find(|k| k.path == p).map(|k| k.reason.clone());
        assert!(why("linkdir").unwrap().contains("'real'"), "{:?}", l.skipped);
        if unsafe { libc::geteuid() } != 0 {
            assert!(why("locked").unwrap().contains("permission denied"), "{:?}", l.skipped);
        }
        assert!(why("nl\\u{a}name.txt").unwrap().contains("unsupported file name"), "{:?}", l.skipped);
        assert!(why("report\\u{202e}fdp.exe").is_some(), "bidi names are reported: {:?}", l.skipped);
        assert!(l.entries.iter().all(|e| !e.path.contains('\u{202E}')), "nothing listed that cannot be read");
        assert!(l.skipped.iter().all(|k| !k.path.contains("env")), "excluded names stay invisible");
        let deepest = l.entries.iter().map(|e| e.path.split('/').count()).max().unwrap();
        assert_eq!(deepest, MAX_DEPTH, "nothing listed that cannot be fetched");
        assert!(l.skipped.iter().any(|k| k.reason.contains("64 folders deep")));
        // A plain (non-recursive) listing does not complain about links.
        assert!(s.list("", false, 1000).unwrap().skipped.iter().all(|k| k.path != "linkdir"));
    }

    #[test]
    fn writes_are_confined() {
        let (d, s) = setup();
        let t = s.prepare_write("new/dir/file.md").unwrap();
        assert!(t.starts_with(&s.root));
        assert!(s.root.join("new/dir").is_dir());
        for (bad, code) in [
            (".env", "forbidden_path"),
            ("x/.git/hooks/pre-commit", "forbidden_path"),
            ("notes.secret", "forbidden_path"),
            ("escape.txt", "invalid_path"),
            ("escape_dir/pwn.txt", "invalid_path"),
            ("docs", "not_a_file"),
            (".envrc", "forbidden_path"),
            ("config/.env-local", "forbidden_path"),
            ("prod.env", "forbidden_path"),
            ("../pwn", "invalid_path"),
            ("", "invalid_path"),
        ] {
            let e = s.prepare_write(bad).err().unwrap_or_else(|| panic!("{bad} writable"));
            assert_eq!(e.code, code, "{bad}");
        }
        assert!(!d.path().join("pwn.txt").exists());
        // A file the owner made read-only is not overwritten.
        use std::os::unix::fs::PermissionsExt;
        fs::write(s.root.join("ro.txt"), "r").unwrap();
        fs::set_permissions(s.root.join("ro.txt"), fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(s.prepare_write("ro.txt").err().map(|e| e.code), Some("read_only"));
    }

    #[test]
    fn directory_excludes_with_trailing_slash() {
        let d = tempdir::Dir::new();
        fs::create_dir_all(d.path().join("proj/private")).unwrap();
        fs::write(d.path().join("proj/private/p.txt"), "salary").unwrap();
        fs::write(d.path().join("proj/public.txt"), "ok").unwrap();
        let s = Share::open("proj", &d.path().join("proj"), &["private/".to_string()]).unwrap();
        assert!(s.is_excluded(&["private".to_string()]));
        assert!(s.is_excluded(&["private".to_string(), "p.txt".to_string()]));
        assert!(!s.is_excluded(&["public.txt".to_string()]));
        for env in [".env", ".envrc", ".env-local", ".env_production", ".env~", "prod.env"] {
            assert!(s.is_excluded(&[env.to_string()]), "{env} visible");
        }
    }

    #[test]
    fn forbidden_dir_is_invisible() {
        let (_d, s) = setup();
        let state = s.root.join("state");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("secret.key"), "k").unwrap();
        fs::write(state.join("state.db"), "db").unwrap();
        let s = s.forbid(&state);
        assert_eq!(s.resolve_existing("state/state.db").err().unwrap().code, "not_found");
        assert_eq!(s.resolve_existing("state").err().unwrap().code, "not_found");
        let l = s.list("", true, 100).unwrap();
        assert!(l.entries.iter().all(|e| !e.path.starts_with("state")));
        assert!(l.skipped.iter().all(|k| !k.path.starts_with("state")));
        assert!(s.prepare_write("state/x").is_err());
    }

    #[test]
    fn unicode_lookalikes_cannot_bypass_patterns() {
        let (_d, s) = setup();
        fs::write(s.root.join("master.key"), "secret").unwrap();
        // U+212A KELVIN SIGN and U+017F LONG S fold to 'k' and 's'.
        for bad in ["master.\u{212A}ey", "x/.\u{17F}\u{17F}h/authorized_keys", "id_r\u{17F}a", ".git/HEAD"] {
            let e = s.prepare_write(bad).err().unwrap_or_else(|| panic!("{bad} writable"));
            assert_eq!(e.code, "forbidden_path", "{bad}");
        }
        assert_eq!(fs::read_to_string(s.root.join("master.key")).unwrap(), "secret");
        assert!(s.is_excluded(&["\u{212A}ube".into()]) == false);
        assert!(s.is_excluded(&[".\u{212A}ube".into()]));
    }

    #[test]
    fn auto_executed_config_is_not_writable() {
        let (_d, s) = setup();
        for bad in [".vscode/tasks.json", "sub/.claude/settings.json", ".envrc", ".zshrc", ".mcp.json", ".gitmodules"] {
            assert_eq!(s.prepare_write(bad).err().unwrap().code, "forbidden_path", "{bad}");
        }
        // ...but reading such files is fine.
        fs::create_dir_all(s.root.join(".vscode")).unwrap();
        fs::write(s.root.join(".vscode/settings.json"), "{}").unwrap();
        assert!(s.resolve_file(".vscode/settings.json").is_ok());
    }

    #[test]
    fn local_download_paths_are_validated() {
        assert_eq!(local_write_rel("a/b.txt").unwrap(), vec!["a", "b.txt"]);
        for bad in [
            "../x", "", ".git/config", "d/.env", ".vscode/tasks.json", "x/.G\u{131}t/config", "a\x1bb",
            "CLAUDE.md", "sub/agents.md", ".github/copilot-instructions.md", ".cursorrules",
            "repo/HEAD", "repo/head", "wt/gitdir", "x/.\u{1E9E}h/config", "x/.\u{DF}h/authorized_keys",
            ".husky/pre-commit", ".github/workflows/ci.yml", ".github/hooks/x.json",
            "sub/AGENTS.override.md", ".agents/skills/x/SKILL.md", ".github/agents/a.md", "CLAUDE.local.md",
        ] {
            assert!(local_write_rel(bad).is_err(), "{bad:?}");
        }
        let dirs = bare_repo_dirs(&[
            "evil/HEAD".into(), "evil/config".into(), "evil/objects/ab".into(),
            "ok/HEAD".into(), "ok/readme".into(),
            "app/HEAD".into(), "APP/config".into(), "App/refs/x".into(),
        ]);
        assert!(dirs.contains("evil") && dirs.contains("app") && !dirs.contains("ok"));
    }

    /// Minimal temp dir helper (avoids an extra dependency).
    mod tempdir {
        pub struct Dir(std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let mut b = [0u8; 8];
                getrandom::fill(&mut b).unwrap();
                let p = std::env::temp_dir().join(format!(
                    "agentdove-test-{}",
                    data_encoding::HEXLOWER.encode(&b)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Self(std::fs::canonicalize(p).unwrap())
            }
            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
