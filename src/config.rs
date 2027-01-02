use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
}

impl Paths {
    pub fn resolve() -> Result<Self> {
        let home = match std::env::var_os("AGENTDOVE_HOME") {
            // MCP configs pass "~/..." literally (no shell to expand it).
            Some(h) if !h.is_empty() => match PathBuf::from(&h).strip_prefix("~") {
                Ok(rest) => dirs::home_dir().context("cannot determine home directory")?.join(rest),
                Err(_) => PathBuf::from(h),
            },
            _ => dirs::home_dir()
                .context("cannot determine home directory")?
                .join(".agentdove"),
        };
        let home = if home.is_absolute() {
            home
        } else {
            std::env::current_dir()?.join(home)
        };
        Ok(Self { home })
    }

    pub fn ensure(&self) -> Result<()> {
        // Unix socket paths are limited to 104 bytes on macOS (108 on Linux).
        let sock = self.socket();
        if sock.as_os_str().len() >= 104 {
            anyhow::bail!(
                "the agentdove home {} is too long: its control socket path must be shorter than 104 bytes; set AGENTDOVE_HOME to a shorter folder",
                self.home.display()
            );
        }
        fs::create_dir_all(&self.home)
            .with_context(|| format!("creating {}", self.home.display()))?;
        fs::set_permissions(&self.home, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    pub fn socket(&self) -> PathBuf {
        self.home.join("agentdove.sock")
    }
    pub fn db(&self) -> PathBuf {
        self.home.join("state.db")
    }
    pub fn key(&self) -> PathBuf {
        self.home.join("secret.key")
    }
    pub fn config(&self) -> PathBuf {
        self.home.join("config.json")
    }
    pub fn log(&self) -> PathBuf {
        self.home.join("daemon.log")
    }
    pub fn lock(&self) -> PathBuf {
        self.home.join("daemon.lock")
    }
    pub fn backups(&self) -> PathBuf {
        self.home.join("backups")
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    pub name: String,
    /// Custom relay servers (e.g. a self-hosted iroh-relay). Empty = n0 defaults.
    /// Overridable with AGENTDOVE_RELAYS (comma separated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<String>,
    /// Set once agentdove has been connected to the local coding agents.
    #[serde(default)]
    pub agents_connected: bool,
    /// HTTP(S) proxy for reaching relays, e.g. "http://proxy.corp:8080", for
    /// networks where that is the only way out. HTTPS_PROXY / ALL_PROXY /
    /// HTTP_PROXY in the environment take precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// false: agent hooks do not show new messages (`setup --no-hooks`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<bool>,
    /// The agents (setup::Agent ids) that agentdove told not to ask before its
    /// everyday tools, when it connected them. One connected by an earlier
    /// version is not here until the user runs `setup`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved: Vec<String>,
    /// true: `setup --ask`, agents ask every time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask: bool,
    /// false: no local copies of peers' shares (`agentdove mirror off`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<bool>,
    /// Automatic replies to peers while no agent session reads (`agentdove
    /// responder on|off`; see node/responder.rs). Not set: on with Claude
    /// Code; with Copilot only once the user agreed (`responder_copilot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder: Option<bool>,
    /// "claude" or "copilot" to always use that one (default: Claude Code if
    /// installed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_agent: Option<String>,
    /// true: the user agreed to replies that use their Copilot requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_copilot: Option<bool>,
    /// The user was asked about that (once).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub responder_offered: bool,
    /// The Claude Code executable for automatic replies (found at setup; the
    /// daemon's PATH at login is minimal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_cmd: Option<String>,
    /// The Copilot CLI executable, likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_copilot_cmd: Option<String>,
    /// COPILOT_HOME, when it is not ~/.copilot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_copilot_home: Option<String>,
    /// The model for automatic replies (default: a small one, haiku).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_model: Option<String>,
    /// Automatic replies a day at most (default 20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_daily: Option<u32>,
    /// The user disconnected agentdove from their agents (`setup --remove`,
    /// `uninstall`): a plugin starting agentdove must not connect them again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disconnected: bool,
}

/// The proxy to reach relays through and where it was configured, plus
/// warnings about proxies that were skipped (only HTTP(S) CONNECT proxies
/// work; e.g. a SOCKS ALL_PROXY is ignored rather than breaking the daemon).
pub fn proxy(cfg: &Config) -> (Option<(url::Url, String)>, Vec<String>) {
    let mut warnings = Vec::new();
    let candidates = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()).map(|v| (v, k.to_string())))
        .chain(cfg.proxy.clone().map(|p| (p, "config.json".to_string())));
    for (raw, source) in candidates {
        let raw = raw.trim();
        let parsed = url::Url::parse(raw)
            .ok()
            .filter(|u| u.has_host())
            .or_else(|| url::Url::parse(&format!("http://{raw}")).ok().filter(|u| u.has_host()));
        match parsed {
            Some(u) if matches!(u.scheme(), "http" | "https") => return (Some((u, source)), warnings),
            // Never echo the value: it may carry a password.
            Some(u) => warnings.push(format!(
                "ignoring the {}:// proxy from {source}: agentdove needs an HTTP(S) proxy such as http://proxy:8080 (SOCKS is not supported)",
                u.scheme()
            )),
            None => warnings.push(format!(
                "ignoring the proxy from {source}: not a URL like http://proxy:8080"
            )),
        }
    }
    (None, warnings)
}

impl Config {
    pub fn relay_urls(&self) -> Result<Vec<iroh::RelayUrl>> {
        let list: Vec<String> = match std::env::var("AGENTDOVE_RELAYS") {
            Ok(v) if !v.trim().is_empty() => v.split(',').map(|s| s.trim().to_string()).collect(),
            _ => self.relays.clone(),
        };
        list.iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().with_context(|| format!("invalid relay URL {s:?}")))
            .collect()
    }
}

/// An on/off environment variable: unset, empty, 0, false, no and off mean off.
pub fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "false" | "no" | "off"))
}

pub fn load_config(paths: &Paths) -> Result<Config> {
    let p = paths.config();
    if p.exists() {
        let cfg: Config = serde_json::from_slice(&fs::read(&p)?)
            .with_context(|| format!("parsing {}", p.display()))?;
        return Ok(cfg);
    }
    let cfg = Config {
        name: default_name(),
        ..Default::default()
    };
    // Never over one another process made meanwhile (a hook and an MCP server
    // start together on a first session).
    paths.ensure()?;
    let tmp = p.with_extension(format!("new-{}-{}", std::process::id(), crate::store::new_id()));
    write_private(&tmp, &serde_json::to_vec_pretty(&cfg)?)?;
    let made = fs::hard_link(&tmp, &p);
    let _ = fs::remove_file(&tmp);
    match made {
        Ok(()) => Ok(cfg),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            serde_json::from_slice(&fs::read(&p)?).with_context(|| format!("parsing {}", p.display()))
        }
        // A file system without hard links.
        Err(_) => save_config(paths, &cfg).map(|_| cfg),
    }
}

/// Changes the configuration: reads it, lets `f` change it, and saves it if
/// `f` says so, all under a lock. The daemon, agents' MCP servers and the
/// command line write it, sometimes at the same moment (a first start).
pub fn update_config<T>(paths: &Paths, f: impl FnOnce(&mut Config) -> Result<(bool, T)>) -> Result<T> {
    use std::os::fd::AsRawFd;
    paths.ensure()?;
    let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(paths.home.join("config.lock"))?;
    // SAFETY: a plain syscall on an open descriptor; released when `lock` closes.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error()).context("locking the configuration");
    }
    let mut cfg = load_config(paths)?;
    let (changed, out) = f(&mut cfg)?;
    if changed {
        save_config(paths, &cfg)?;
    }
    Ok(out)
}

pub fn save_config(paths: &Paths, cfg: &Config) -> Result<()> {
    paths.ensure()?;
    write_private(&paths.config(), &serde_json::to_vec_pretty(cfg)?)
}

pub fn load_or_create_key(paths: &Paths) -> Result<SecretKey> {
    let p = paths.key();
    if p.exists() {
        let meta = fs::metadata(&p)?;
        if meta.permissions().mode() & 0o077 != 0 {
            bail!(
                "{} is readable by other users; run `chmod 600 {}`",
                p.display(),
                p.display()
            );
        }
        let text = fs::read_to_string(&p)?;
        let bytes = data_encoding::HEXLOWER
            .decode(text.trim().as_bytes())
            .context("secret key file is corrupt")?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("secret key file has wrong length"))?;
        return Ok(SecretKey::from_bytes(&arr));
    }
    paths.ensure()?;
    let key = SecretKey::generate();
    write_private(&p, data_encoding::HEXLOWER.encode(&key.to_bytes()).as_bytes())?;
    Ok(key)
}

/// Writes a file readable only by the current user, atomically.
pub fn write_private(path: &std::path::Path, data: &[u8]) -> Result<()> {
    // Unique per write: threads of one process may write the same file.
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{n}", std::process::id()));
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn default_name() -> String {
    let user = std::env::var("USER").unwrap_or_default();
    let host = hostname();
    let host = host.split('.').next().unwrap_or("").to_string();
    let raw = match (user.is_empty(), host.is_empty()) {
        (false, false) => format!("{user}-{host}"),
        (false, true) => user,
        (true, false) => host,
        (true, true) => "node".to_string(),
    };
    sanitize_name(&raw)
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: buf is valid for buf.len() bytes and gethostname NUL-terminates on success.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Peer names are local labels used by humans and agents to refer to nodes.
/// They are restricted to a safe, unambiguous character set.
pub fn sanitize_name(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    match out.as_str() {
        "" => "node".into(),
        // "you" is how your own messages are shown.
        "you" => "you-peer".into(),
        _ => out,
    }
}

/// A valid share name (and the character rules for all names).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && (name == "you" || sanitize_name(name) == name)
}

/// A valid name for a machine or peer: "you" is reserved, since that is how
/// your own messages are shown. (Share names may be "you".)
pub fn valid_peer_name(name: &str) -> bool {
    name != "you" && valid_name(name)
}

/// Why a name is not valid, for error messages.
pub fn name_rule(name: &str) -> &'static str {
    if name == "you" {
        "\"you\" is reserved (it is how your own messages are shown)"
    } else {
        "use lowercase letters, digits, - and _"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn you_is_reserved_for_peers_only() {
        // Your own messages are shown as "you"; older owners may still have
        // a share named "you", which must keep working.
        assert!(!valid_peer_name("you"));
        assert_eq!(sanitize_name("You"), "you-peer");
        assert!(valid_name("you"));
        assert!(valid_peer_name("bob") && !valid_name("Bad Name"));
    }
}
