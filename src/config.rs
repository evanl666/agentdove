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

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    pub name: String,
    /// Custom relay servers (e.g. a self-hosted iroh-relay). Empty = n0 defaults.
    /// Overridable with AGENTDOVE_RELAYS (comma separated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<String>,
    /// Set once agentdove has been connected to the local coding agents.
    #[serde(default)]
    pub agents_connected: bool,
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
        relays: Vec::new(),
        agents_connected: false,
    };
    save_config(paths, &cfg)?;
    Ok(cfg)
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
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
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
    if out.is_empty() { "node".into() } else { out }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && sanitize_name(name) == name
}
