//! The control socket's file: one per running instance, at
//! `$XDG_RUNTIME_DIR/<app>-<pid>.sock`, mode 0600, removed on exit.
//! Sockets left by instances that died are removed when the next one
//! binds. A live socket is never replaced, and only the socket this
//! instance bound is removed when it exits.

use std::fs;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use rustix::process::getuid;

const SUFFIX: &str = ".sock";

/// `$XDG_RUNTIME_DIR`, if it's ours and closed to everyone else (0700, as
/// the XDG spec requires). Anything looser and the socket isn't made.
pub fn runtime_dir() -> Result<PathBuf, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("XDG_RUNTIME_DIR isn't set")?;
    check_runtime_dir(dir)
}

fn check_runtime_dir(dir: PathBuf) -> Result<PathBuf, String> {
    let meta = fs::metadata(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != getuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{} isn't a directory only this user can open",
            dir.display()
        ));
    }
    Ok(dir)
}

/// The socket for the instance of `app` with `pid`.
pub fn path_for(dir: &Path, app: &str, pid: u32) -> PathBuf {
    dir.join(format!("{app}-{pid}{SUFFIX}"))
}

/// The instances of `app` with a socket something listens on, by pid, in order.
pub fn running(dir: &Path, app: &str) -> Vec<u32> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut pids: Vec<u32> = entries
        .flatten()
        .filter_map(|e| pid_of(e.file_name().to_str()?, app))
        .filter_map(|pid| u32::try_from(pid).ok())
        .filter(|pid| {
            let path = path_for(dir, app, *pid);
            fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) && !is_stale(&path)
        })
        .collect();
    pids.sort_unstable();
    pids
}

/// The pid in the file name of one of `app`'s sockets.
fn pid_of(name: &str, app: &str) -> Option<i32> {
    name.strip_prefix(app)?
        .strip_prefix('-')?
        .strip_suffix(SUFFIX)?
        .parse()
        .ok()
        .filter(|p| *p > 0)
}

/// Whether nothing listens on the socket at `path`: a connect is refused.
/// A connect that succeeds, or would block on a full backlog, means an
/// instance is there. The pid in the name can't tell: it may have been
/// reused, or belong to another pid namespace (a sandbox).
fn is_stale(path: &Path) -> bool {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    let Ok(addr) = SocketAddrUnix::new(path) else {
        return false;
    };
    let Ok(fd) = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    ) else {
        return false;
    };
    // The live instance sees a peer that hung up before it was
    // identified, and drops it without asking anyone.
    matches!(
        rustix::net::connect(&fd, &addr),
        Err(rustix::io::Errno::CONNREFUSED)
    )
}

/// Removes this user's sockets that nothing listens on. Only sockets named
/// as ours and owned by this user are touched. Returns how many.
pub fn remove_stale(dir: &Path, app: &str) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let me = getuid().as_raw();
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str().and_then(|n| pid_of(n, app)).is_none() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.file_type().is_socket() || meta.uid() != me {
            continue;
        }
        if is_stale(&entry.path()) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The bound, listening socket. Its file goes when it's dropped, if it's
/// still the one bound.
pub struct Socket {
    pub listener: UnixListener,
    pub path: PathBuf,
    /// The socket file's device and inode, as bound.
    file: (u64, u64),
}

impl Drop for Socket {
    fn drop(&mut self) {
        // Another instance may have taken the name since (after this one's
        // file was removed by hand): its socket stays.
        let ours = fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.file);
        if ours {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Binds the socket at `path`: under a temporary name first, made 0600,
/// then renamed into place, so it's never reachable with looser
/// permissions. Non-blocking. A socket something listens on at `path` is
/// never replaced: that fails with `AddrInUse`. A stale one is.
pub fn bind(path: &Path) -> io::Result<Socket> {
    let tmp = path.with_extension("sock.new");
    let _ = fs::remove_file(&tmp);
    let listener = UnixListener::bind(&tmp)?;
    let done = (|| {
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let meta = fs::symlink_metadata(&tmp)?;
        place(&tmp, path)?;
        Ok((meta.dev(), meta.ino()))
    })();
    match done {
        Ok(file) => Ok(Socket {
            listener,
            path: path.to_path_buf(),
            file,
        }),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Renames `tmp` to `path` without replacing anything there; a stale
/// socket in the way is removed first.
fn place(tmp: &Path, path: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    for _ in 0..2 {
        match renameat_with(CWD, tmp, CWD, path, RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(()),
            Err(rustix::io::Errno::EXIST) => {
                let in_the_way = fs::symlink_metadata(path)?;
                if !in_the_way.file_type().is_socket() || !is_stale(path) {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("{} is in use", path.display()),
                    ));
                }
                fs::remove_file(path)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AddrInUse,
        format!("{} keeps coming back", path.display()),
    ))
}

/// The peer's pid, if its uid is ours. `SO_PEERCRED` is what the kernel
/// recorded at connect time.
pub fn peer(stream: &UnixStream) -> Result<i32, String> {
    let cred = rustix::net::sockopt::socket_peercred(stream.as_fd())
        .map_err(|e| format!("can't read the peer's credentials: {e}"))?;
    uid_allowed(cred.uid.as_raw(), getuid().as_raw())?;
    Ok(cred.pid.as_raw_nonzero().get())
}

/// Only this user's programs may connect.
pub fn uid_allowed(peer: u32, me: u32) -> Result<(), String> {
    if peer == me {
        Ok(())
    } else {
        Err(format!("uid {peer} isn't this user's ({me})"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ar-sock-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    #[test]
    fn another_users_uid_is_refused() {
        assert!(uid_allowed(1000, 1000).is_ok());
        assert!(uid_allowed(0, 1000).is_err());
        assert!(uid_allowed(1001, 1000).is_err());
    }

    #[test]
    fn our_own_connection_passes_the_uid_check() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(peer(&a).unwrap(), std::process::id() as i32);
    }

    #[test]
    fn binds_0600_and_removes_its_file() {
        let d = scratch("bind");
        let path = path_for(&d, "my-app", std::process::id());
        {
            let s = bind(&path).unwrap();
            let meta = fs::symlink_metadata(&s.path).unwrap();
            assert!(meta.file_type().is_socket());
            assert_eq!(meta.mode() & 0o777, 0o600);
            assert!(!path.with_extension("sock.new").exists());
            UnixStream::connect(&path).unwrap();
        }
        assert!(!path.exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stale_sockets_are_found_by_connecting() {
        let d = scratch("stale");
        // Nothing listens (its listener closed), one listens under a pid
        // that isn't running (another pid namespace, say), one under this
        // process's pid, a file that isn't a socket, and a socket not
        // named as ours.
        let dead = d.join("my-app-999999997.sock");
        drop(UnixListener::bind(&dead).unwrap());
        let elsewhere = d.join("my-app-999999999.sock");
        let _l = UnixListener::bind(&elsewhere).unwrap();
        let live = path_for(&d, "my-app", std::process::id());
        let _l2 = UnixListener::bind(&live).unwrap();
        let plain = d.join("my-app-999999998.sock");
        fs::write(&plain, "not a socket").unwrap();
        let other = d.join("other-999999999.sock");
        let _l3 = UnixListener::bind(&other).unwrap();
        assert_eq!(remove_stale(&d, "my-app"), 1);
        assert!(!dead.exists());
        assert!(elsewhere.exists(), "something listens there: live");
        assert!(live.exists() && plain.exists() && other.exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_runtime_dir_open_to_others_is_refused() {
        let d = scratch("perm");
        assert!(check_runtime_dir(d.clone()).is_ok());
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check_runtime_dir(d.clone()).is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    /// A socket something listens on is never replaced; a stale one is.
    #[test]
    fn a_live_socket_is_never_replaced() {
        let d = scratch("live");
        let path = path_for(&d, "my-app", std::process::id());
        let other = UnixListener::bind(&path).unwrap();
        let e = bind(&path).err().expect("refused");
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse);
        assert!(!path.with_extension("sock.new").exists());
        // The other instance still has its socket.
        UnixStream::connect(&path).unwrap();
        drop(other);
        // Now nothing listens there: replaced.
        let s = bind(&path).unwrap();
        UnixStream::connect(&s.path).unwrap();
        drop(s);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Dropped, it removes its own socket only: not one another instance
    /// bound at the same path since.
    #[test]
    fn drop_leaves_another_instances_socket() {
        let d = scratch("drop");
        let path = path_for(&d, "my-app", std::process::id());
        let s = bind(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let _other = UnixListener::bind(&path).unwrap();
        drop(s);
        assert!(path.exists());
        UnixStream::connect(&path).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }
}
