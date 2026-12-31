//! Directory-fd based file operations for the *local* side of transfers.
//!
//! Every path component below an opened root is opened with O_NOFOLLOW via
//! openat(2), so neither a malicious peer (choosing file names) nor a local
//! agent (racing symlinks into place) can redirect a write or read outside the
//! intended directory.

use std::{
    ffi::CString,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

pub struct Dir {
    fd: OwnedFd,
}

fn name_c(name: &str) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid file name {name:?}"),
        ));
    }
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in file name"))
}

fn check(rc: libc::c_int) -> io::Result<libc::c_int> {
    if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(rc) }
}

fn symlink_refused(e: io::Error, name: &str) -> io::Error {
    match e.raw_os_error() {
        Some(libc::ELOOP) | Some(libc::ENOTDIR) => io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to follow a symlink or non-directory at {name:?}"),
        ),
        _ => e,
    }
}

impl Dir {
    /// Opens a root directory. `follow` controls whether the final component
    /// of `path` may itself be a symlink.
    pub fn open(path: &Path, follow: bool) -> io::Result<Dir> {
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if !follow {
            flags |= libc::O_NOFOLLOW;
        }
        // SAFETY: c is a valid C string.
        let fd = check(unsafe { libc::open(c.as_ptr(), flags) })?;
        // SAFETY: fd is a freshly opened, owned descriptor.
        Ok(Dir { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }

    /// Opens (optionally creating) a direct subdirectory, never following symlinks.
    pub fn sub(&self, name: &str, create: bool) -> io::Result<Dir> {
        let c = name_c(name)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: valid dirfd and C string.
        let fd = unsafe { libc::openat(self.fd.as_raw_fd(), c.as_ptr(), flags) };
        if fd >= 0 {
            // SAFETY: freshly opened, owned descriptor.
            return Ok(Dir { fd: unsafe { OwnedFd::from_raw_fd(fd) } });
        }
        let err = io::Error::last_os_error();
        if create && err.kind() == io::ErrorKind::NotFound {
            // SAFETY: valid dirfd and C string.
            if unsafe { libc::mkdirat(self.fd.as_raw_fd(), c.as_ptr(), 0o755) } != 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
            return self.sub(name, false);
        }
        Err(symlink_refused(err, name))
    }

    /// Walks a sequence of components below this directory.
    pub fn walk(&self, comps: &[String], create: bool) -> io::Result<Dir> {
        let mut cur = Dir {
            fd: self.fd.try_clone()?,
        };
        for c in comps {
            cur = cur.sub(c, create)?;
        }
        Ok(cur)
    }

    pub fn kind(&self, name: &str) -> io::Result<Option<(Kind, u64)>> {
        Ok(self.stat(name)?.map(|(k, size, _)| (k, size)))
    }

    /// (kind, size, mtime in seconds) without following symlinks.
    pub fn stat(&self, name: &str) -> io::Result<Option<(Kind, u64, i64)>> {
        let c = name_c(name)?;
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid dirfd, C string and out pointer.
        let rc = unsafe {
            libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        };
        if rc != 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(e) };
        }
        let kind = match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => Kind::File,
            libc::S_IFDIR => Kind::Dir,
            libc::S_IFLNK => Kind::Symlink,
            _ => Kind::Other,
        };
        Ok(Some((kind, st.st_size as u64, st.st_mtime as i64)))
    }

    /// Like [`Dir::stat`], plus the nanoseconds of the mtime (downloads get
    /// whole-second mtimes, so non-zero nanoseconds mean an edit here).
    pub fn stat_ns(&self, name: &str) -> io::Result<Option<(Kind, u64, i64, i64)>> {
        let c = name_c(name)?;
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid dirfd, C string and out pointer.
        let rc = unsafe {
            libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        };
        if rc != 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(e) };
        }
        let kind = match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => Kind::File,
            libc::S_IFDIR => Kind::Dir,
            libc::S_IFLNK => Kind::Symlink,
            _ => Kind::Other,
        };
        Ok(Some((kind, st.st_size as u64, st.st_mtime as i64, st.st_mtime_nsec as i64)))
    }

    /// What identifies this exact version of an entry on this disk: (kind,
    /// size, inode, mtime ns, ctime ns). Any write, rename, link or chmod
    /// changes it; ctime cannot be set back by an ordinary process.
    pub fn identity(&self, name: &str) -> io::Result<Option<(Kind, u64, u64, i128, i128)>> {
        let c = name_c(name)?;
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid dirfd, C string and out pointer.
        let rc = unsafe {
            libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        };
        if rc != 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(e) };
        }
        let kind = match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => Kind::File,
            libc::S_IFDIR => Kind::Dir,
            libc::S_IFLNK => Kind::Symlink,
            _ => Kind::Other,
        };
        let ns = |s: i64, n: i64| s as i128 * 1_000_000_000 + n as i128;
        Ok(Some((
            kind,
            st.st_size as u64,
            st.st_ino as u64,
            ns(st.st_mtime as i64, st.st_mtime_nsec as i64),
            ns(st.st_ctime as i64, st.st_ctime_nsec as i64),
        )))
    }

    /// Permission bits of a regular file (None if missing or not a regular file).
    pub fn file_mode(&self, name: &str) -> io::Result<Option<u32>> {
        let c = name_c(name)?;
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid dirfd, C string and out pointer.
        let rc = unsafe {
            libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        };
        if rc != 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(e) };
        }
        Ok(((st.st_mode & libc::S_IFMT) == libc::S_IFREG).then_some(st.st_mode as u32 & 0o777))
    }

    /// Opens a regular file below this directory without following symlinks.
    pub fn open_file(&self, name: &str, flags: libc::c_int, mode: u32) -> io::Result<File> {
        let c = name_c(name)?;
        let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: valid dirfd and C string; mode is passed as the variadic arg.
        let fd = unsafe { libc::openat(self.fd.as_raw_fd(), c.as_ptr(), flags, mode as libc::c_uint) };
        let fd = check(fd).map_err(|e| symlink_refused(e, name))?;
        // SAFETY: freshly opened, owned descriptor.
        let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name:?} is not a regular file"),
            ));
        }
        // Clear O_NONBLOCK now that we know it is a regular file.
        // SAFETY: valid fd.
        unsafe {
            let fl = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(file.as_raw_fd(), libc::F_SETFL, fl & !libc::O_NONBLOCK);
        }
        Ok(file)
    }

    pub fn read_small(&self, name: &str, max: usize) -> io::Result<Vec<u8>> {
        use std::io::Read;
        let f = self.open_file(name, libc::O_RDONLY, 0)?;
        let mut buf = Vec::new();
        f.take(max as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// Replaces a small file. The old entry is unlinked and a fresh file is
    /// created exclusively, so a pre-placed hardlink or symlink is never
    /// written through.
    pub fn write_small(&self, name: &str, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        match self.remove(name) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut f = self.open_file(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o644)?;
        f.write_all(data)
    }

    /// Absolute on-disk path of this directory (with the names the filesystem
    /// actually stores, which may differ in case/Unicode from what was asked).
    pub fn real_path(&self) -> io::Result<std::path::PathBuf> {
        #[cfg(target_os = "macos")]
        {
            let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
            // SAFETY: buf has room for PATH_MAX bytes as F_GETPATH requires.
            check(unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) })?;
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..end])))
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::fs::read_link(format!("/proc/self/fd/{}", self.fd.as_raw_fd()))
        }
    }

    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let (a, b) = (name_c(from)?, name_c(to)?);
        let fd = self.fd.as_raw_fd();
        // SAFETY: valid dirfds and C strings.
        check(unsafe { libc::renameat(fd, a.as_ptr(), fd, b.as_ptr()) })?;
        Ok(())
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        let c = name_c(name)?;
        // SAFETY: valid dirfd and C string.
        check(unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), 0) })?;
        Ok(())
    }

    /// Removes an empty subdirectory.
    pub fn remove_dir(&self, name: &str) -> io::Result<()> {
        let c = name_c(name)?;
        // SAFETY: valid dirfd and C string.
        check(unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR) })?;
        Ok(())
    }

    /// The names in this directory (without "." and "..").
    pub fn names(&self) -> io::Result<Vec<String>> {
        // fdopendir takes ownership of the descriptor: give it a copy.
        let dup = self.fd.try_clone()?;
        let raw = std::os::fd::IntoRawFd::into_raw_fd(dup);
        // SAFETY: raw is an owned, open directory descriptor; on success the
        // DIR owns it and closedir closes it.
        let dirp = unsafe { libc::fdopendir(raw) };
        if dirp.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: still ours when fdopendir failed.
            unsafe { libc::close(raw) };
            return Err(e);
        }
        // SAFETY: dirp is valid; rewind in case the descriptor was read before.
        unsafe { libc::rewinddir(dirp) };
        let mut out = Vec::new();
        loop {
            // SAFETY: dirp is valid until closedir.
            let ent = unsafe { libc::readdir(dirp) };
            if ent.is_null() {
                break;
            }
            // SAFETY: d_name is NUL-terminated within the dirent.
            let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
            let name = String::from_utf8_lossy(name.to_bytes()).into_owned();
            if name != "." && name != ".." {
                out.push(name);
            }
        }
        // SAFETY: dirp came from fdopendir.
        unsafe { libc::closedir(dirp) };
        Ok(out)
    }

    /// Deletes `name` and, if it is a directory, everything below it, never
    /// following symlinks (a link is removed, not what it points to).
    pub fn remove_tree(&self, name: &str) -> io::Result<()> {
        match self.stat(name)? {
            None => Ok(()),
            Some((Kind::Dir, ..)) => {
                let sub = self.sub(name, false)?;
                for n in sub.names()? {
                    sub.remove_tree(&n)?;
                }
                drop(sub);
                self.remove_dir(name)
            }
            Some(_) => self.remove(name),
        }
    }

    /// Sets a regular file's permission bits (not through a symlink).
    pub fn set_file_mode(&self, name: &str, mode: u32) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let f = self.open_file(name, libc::O_RDONLY, 0)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn never_follows_symlinks_below_root() {
        let base = std::env::temp_dir().join(format!("agentdove-localfs-{}", crate::store::new_id()));
        let root = base.join("root");
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::fs::create_dir_all(base.join("outside")).unwrap();
        symlink(base.join("outside"), root.join("link")).unwrap();
        std::fs::write(base.join("victim"), "keep").unwrap();
        symlink(base.join("victim"), root.join("real/x.json")).unwrap();

        let d = Dir::open(&root, false).unwrap();
        assert!(d.walk(&["link".into()], true).is_err());
        assert!(d.walk(&["link".into(), "deeper".into()], true).is_err());
        let real = d.walk(&["real".into(), "new".into()], true).unwrap();
        real.write_small("a.txt", b"hi").unwrap();
        assert_eq!(std::fs::read(root.join("real/new/a.txt")).unwrap(), b"hi");
        let r = d.walk(&["real".into()], false).unwrap();
        assert!(r.open_file("x.json", libc::O_WRONLY | libc::O_TRUNC, 0).is_err(), "opened through symlink");
        assert!(r.open_file("x.json", libc::O_RDONLY, 0).is_err(), "read through symlink");
        assert_eq!(r.kind("x.json").unwrap().unwrap().0, Kind::Symlink);
        // write_small replaces the link itself, never the target.
        r.write_small("x.json", b"new").unwrap();
        assert_eq!(std::fs::read_to_string(base.join("victim")).unwrap(), "keep");
        std::fs::hard_link(base.join("victim"), root.join("real/hard.json")).unwrap();
        r.write_small("hard.json", b"new").unwrap();
        assert_eq!(std::fs::read_to_string(base.join("victim")).unwrap(), "keep");
        assert!(r.real_path().unwrap().ends_with("root/real"));
        assert!(d.sub("..", false).is_err());
        // remove_tree removes links, never what they point to.
        symlink(base.join("outside"), root.join("real/new/out")).unwrap();
        std::fs::write(base.join("outside/keep.txt"), "keep").unwrap();
        d.remove_tree("real").unwrap();
        assert!(!root.join("real").exists());
        assert_eq!(std::fs::read_to_string(base.join("outside/keep.txt")).unwrap(), "keep");
        std::fs::remove_dir_all(&base).unwrap();
    }
}

/// Opens a regular file for reading (following symlinks: for paths the local
/// user chose). FIFOs and devices are refused without blocking on them.
pub fn open_regular(path: &std::path::Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    // SAFETY: valid fd.
    unsafe {
        let fl = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(file.as_raw_fd(), libc::F_SETFL, fl & !libc::O_NONBLOCK);
    }
    Ok(file)
}
