//! Who is on the other end of a control socket connection, read once at
//! connect time (automation.md, "Who is asked about").
//!
//! The peer is pinned with a pidfd from `SO_PEERPIDFD` (Linux 6.5): it
//! names the process that connected, so a pid reused after it exits can't
//! stand in for it. Its executable and command line are read from
//! `/proc/<pid>`, then its script, then the executable and command line
//! again. They must match, and the pidfd must still name a live process:
//! otherwise the process exec'd, or its pid was reused, while it was being
//! read, and the connection is refused.
//!
//! **Scripts** are remembered only when the command line names them by an
//! absolute path. A relative path depends on a working directory that can
//! change under the reader, and a path under `/dev/fd`, `/proc` or
//! `/dev/stdin` names an open file, not a file on disk: either way the
//! client is asked about every time.
//!
//! **Asked every time** too, never remembered or pre-approved:
//! - an executable deleted or replaced since it started (its name without
//!   " (deleted)" still decides whether it's a relay, which is refused);
//! - a process in another mount namespace, or under another root: the
//!   paths it names aren't the files read here;
//! - an environment that sets a variable that loads code, or can't be
//!   read (`identity::risky_env`, matched on the raw bytes).
//!
//! These are best-effort hardening against surprises, not a wall against
//! code already running as the user: it can change its own environment
//! after exec, or preload itself and tidy up.
//!
//! This runs off the UI thread (server.rs, "Identity off the UI thread"):
//! `/proc` reads can block.
//!
//! **Fallback** (a kernel without `SO_PEERPIDFD`): `pidfd_open` on the pid
//! `SO_PEERCRED` reports. That pid could in principle have been reused
//! between the connect and the accept, so an identity read this way is
//! never remembered: the person is asked every time, as for inline code.
//! Without `pidfd_open` either (before Linux 5.3), the client is refused.

use std::ffi::c_void;
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::config::{Approval, FileId};
use crate::identity::{self, Kind, Script};
use rustix::process::{Pid, PidfdFlags, pidfd_open};

/// The longest command line read; a longer one can't be read for sure, so
/// its client is asked about every time.
const MAX_CMDLINE: u64 = 64 * 1024;

/// The most environment read; a larger one can't be checked, so its
/// client is asked about every time.
const MAX_ENVIRON: u64 = 256 * 1024;

/// What was read about the process that connected.
#[derive(Debug)]
pub struct Process {
    pub exe: FileId,
    pub argv: Vec<String>,
    /// The whole command line was read.
    pub argv_whole: bool,
    /// The script an interpreter runs, when the command line names a
    /// regular file by its absolute path.
    pub script: Option<FileId>,
    /// Pinned by `SO_PEERPIDFD`, not the fallback.
    pub exact: bool,
    /// The executable was deleted or replaced since it started (`exe.path`
    /// is its path without " (deleted)").
    pub deleted: bool,
    /// Why it's "can't tell" though its command line is read for sure, if
    /// it is: its executable is gone, it sees another filesystem, or its
    /// environment loads code or can't be read.
    pub unsure: Option<String>,
}

/// What the app does with a client, and how it names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// For the prompt's question: the script's or program's file name.
    pub name: String,
    /// For the prompt's detail line and the log: the full paths.
    pub detail: String,
    /// What a "yes" remembers. None: asked every time, never stored.
    pub approval: Option<Approval>,
    /// The path a headless run's `[[preapproved]]` is matched against.
    pub harness_path: Option<String>,
    /// Refused without asking, and why.
    pub refuse: Option<String>,
    /// An interpreter whose script is named by a relative path: the
    /// prompt says to run it by its absolute path to have it remembered.
    pub relative_script: bool,
    /// Why it's asked every time, for the prompt ("NODE_OPTIONS is set").
    pub every_time: Option<String>,
}

#[allow(non_camel_case_types)]
type socklen_t = u32;

unsafe extern "C" {
    fn getsockopt(fd: i32, level: i32, name: i32, value: *mut c_void, len: *mut socklen_t) -> i32;
}

const SOL_SOCKET: i32 = 1;
/// linux/asm-generic/socket.h. rustix 1 has no wrapper for it.
const SO_PEERPIDFD: i32 = 77;

/// The connecting process's pidfd, from `SO_PEERPIDFD`.
fn peer_pidfd(sock: BorrowedFd) -> io::Result<OwnedFd> {
    let mut fd: i32 = -1;
    let mut len = std::mem::size_of::<i32>() as socklen_t;
    // SAFETY: `fd` and `len` are valid for writes of the sizes given, and
    // the kernel writes at most `len` bytes.
    let r = unsafe {
        getsockopt(
            sock.as_raw_fd(),
            SOL_SOCKET,
            SO_PEERPIDFD,
            (&mut fd as *mut i32).cast(),
            &mut len,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    if fd < 0 || len as usize != std::mem::size_of::<i32>() {
        return Err(io::Error::other("SO_PEERPIDFD gave no fd"));
    }
    // SAFETY: the kernel just installed `fd` (close-on-exec) in this
    // process's table, and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The pid a pidfd refers to, from fdinfo: -1 once the process has exited.
fn pidfd_pid(pidfd: BorrowedFd) -> io::Result<i32> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()))?;
    info.lines()
        .find_map(|l| l.strip_prefix("Pid:"))
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| io::Error::other("no Pid in the pidfd's fdinfo"))
}

fn file_id(path: String, meta: &fs::Metadata) -> FileId {
    FileId {
        path,
        device: meta.dev(),
        inode: meta.ino(),
    }
}

/// The parts of a process that an exec changes, read twice to catch one.
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    exe_path: String,
    exe_device: u64,
    exe_inode: u64,
    cmdline: Vec<u8>,
}

fn snapshot(proc_dir: &Path) -> Result<Snapshot, String> {
    let exe_path = fs::read_link(proc_dir.join("exe"))
        .map_err(|e| format!("can't read the peer's executable: {e}"))?;
    let exe_meta = fs::metadata(proc_dir.join("exe"))
        .map_err(|e| format!("can't read the peer's executable: {e}"))?;
    let mut cmdline = Vec::new();
    fs::File::open(proc_dir.join("cmdline"))
        .and_then(|f| f.take(MAX_CMDLINE + 1).read_to_end(&mut cmdline))
        .map_err(|e| format!("can't read the peer's command line: {e}"))?;
    Ok(Snapshot {
        exe_path: exe_path.to_string_lossy().into_owned(),
        exe_device: exe_meta.dev(),
        exe_inode: exe_meta.ino(),
        cmdline,
    })
}

/// Reads the peer of a connected Unix socket, whose uid was already
/// checked to be ours and whose pid `SO_PEERCRED` gave as `pid`.
pub fn read(sock: BorrowedFd, pid: i32) -> Result<Process, String> {
    read_between(sock, pid, &PathBuf::from(format!("/proc/{pid}")), || {})
}

/// `read`, with the process's `/proc` folder given, running `between`
/// after the first reading and before the second (the tests swap the
/// program there).
fn read_between(
    sock: BorrowedFd,
    pid: i32,
    proc_dir: &Path,
    between: impl FnOnce(),
) -> Result<Process, String> {
    let cred = rustix::net::sockopt::socket_peercred(sock)
        .map_err(|e| format!("can't read the peer's credentials: {e}"))?;
    if cred.pid.as_raw_nonzero().get() != pid {
        return Err("the pid given isn't the peer's".into());
    }
    let (pidfd, exact) = match peer_pidfd(sock) {
        Ok(fd) => (fd, true),
        // ENOPROTOOPT: a kernel before 6.5.
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::NOPROTOOPT.raw_os_error()) => {
            let p = Pid::from_raw(pid).ok_or("the peer has no pid")?;
            let fd = pidfd_open(p, PidfdFlags::empty())
                .map_err(|e| format!("can't pin the peer (pidfd_open: {e})"))?;
            (fd, false)
        }
        Err(e) => return Err(format!("can't pin the peer (SO_PEERPIDFD: {e})")),
    };
    let pinned = pidfd_pid(pidfd.as_fd()).map_err(|e| format!("can't read the pidfd: {e}"))?;
    if pinned <= 0 {
        return Err("the peer exited".into());
    }
    if pinned != pid {
        // SO_PEERCRED and the pidfd disagree (another pid namespace).
        return Err("the peer's pid can't be read in this namespace".into());
    }
    let first = snapshot(proc_dir)?;
    let argv_whole = first.cmdline.len() as u64 <= MAX_CMDLINE;
    let argv: Vec<String> = first.cmdline[..first.cmdline.len().min(MAX_CMDLINE as usize)]
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    // A deleted executable (replaced since it started) can't be the one
    // that was approved: it's classified by its old name, so a relay is
    // still refused, but anything else is asked about every time.
    let (exe_path, deleted) = match first.exe_path.strip_suffix(" (deleted)") {
        Some(path) => (path.to_string(), true),
        None => (first.exe_path.clone(), false),
    };
    let exe = FileId {
        path: exe_path,
        device: first.exe_device,
        inode: first.exe_inode,
    };
    let unsure = if deleted {
        Some("Its program was deleted or replaced since it started".into())
    } else {
        view_problem(proc_dir).or_else(|| environ_problem(proc_dir, &exe.path))
    };
    let script = match identity::classify(&exe.path, &argv) {
        Kind::Interpreter {
            script: Script::File(s),
        } if argv_whole => script_file(&s),
        _ => None,
    };

    between();
    // The same program, still running: no exec swapped the executable or
    // command line while the script was read, and the pid wasn't reused.
    let again = snapshot(proc_dir)?;
    if again != first {
        return Err("the peer started another program while it was being identified".into());
    }
    if pidfd_pid(pidfd.as_fd()).ok() != Some(pid) {
        return Err("the peer exited while it was being identified".into());
    }
    Ok(Process {
        exe,
        argv,
        argv_whole,
        script,
        exact,
        deleted,
        unsure,
    })
}

/// Why the process sees the filesystem differently from this one, if it
/// does: another mount namespace or root, so the paths it names aren't
/// the files read here. Unreadable counts as different.
fn view_problem(proc_dir: &Path) -> Option<String> {
    let ns = |dir: &Path| fs::read_link(dir.join("ns/mnt")).ok();
    let ours = ns(Path::new("/proc/self"));
    if ours.is_none() || ns(proc_dir) != ours {
        return Some("It runs in another mount namespace".into());
    }
    let root = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let ours = root(Path::new("/"));
    if ours.is_none() || root(&proc_dir.join("root")) != ours {
        return Some("It runs under another root folder".into());
    }
    None
}

/// Why the process's environment makes it "can't tell", if it does: a
/// variable that loads code or changes what runs is set, or a name isn't
/// text (`identity::risky_env`, on the raw bytes), or the environment
/// can't be read whole.
fn environ_problem(proc_dir: &Path, exe: &str) -> Option<String> {
    let mut raw = Vec::new();
    let read = fs::File::open(proc_dir.join("environ"))
        .and_then(|f| f.take(MAX_ENVIRON + 1).read_to_end(&mut raw));
    if read.is_err() || raw.len() as u64 > MAX_ENVIRON {
        return Some("Its environment can't be read".into());
    }
    identity::risky_env(exe, raw.split(|b| *b == 0))
}

/// Whether a path names an open file or a process's view of one, not a
/// file on disk.
fn names_an_open_file(path: &str) -> bool {
    [
        "/dev/fd/",
        "/proc/",
        "/dev/stdin",
        "/dev/stdout",
        "/dev/stderr",
    ]
    .iter()
    .any(|p| path.starts_with(p) || path == p.trim_end_matches('/'))
}

/// An interpreter's script: a regular file the command line names by its
/// absolute path. Anything else is asked about every time.
fn script_file(arg: &str) -> Option<FileId> {
    if !arg.starts_with('/') || names_an_open_file(arg) {
        return None;
    }
    // Resolves symlinks to the real path.
    let real = fs::canonicalize(arg).ok()?;
    let real = real.to_string_lossy().into_owned();
    if names_an_open_file(&real) || real.starts_with("/dev/") {
        return None;
    }
    let meta = fs::metadata(&real).ok()?;
    meta.is_file().then(|| file_id(real, &meta))
}

/// A command line longer than this is shown by its start and end.
const SHOWN: usize = 160;
/// How much of each end of a long argument is shown.
const EDGE: usize = 48;

/// The first and last `edge` characters of `s`, with "…" between when
/// there's more.
fn ends(s: &str, edge: usize) -> String {
    let n = s.chars().count();
    if n <= 2 * edge {
        return s.into();
    }
    let head: String = s.chars().take(edge).collect();
    let tail: String = s.chars().skip(n - edge).collect();
    format!("{head}\u{2026}{tail}")
}

/// A command line for the prompt, never cut to its start alone. A long
/// one shows the arguments before its longest (usually the code), that
/// argument's length, and its start and end:
/// "python3 -c: 412 characters: `import socket…app.drive()`".
fn command_line(argv: &[String]) -> String {
    let whole = argv.join(" ");
    if whole.chars().count() <= SHOWN {
        return whole;
    }
    let Some((i, long)) = argv
        .iter()
        .enumerate()
        .max_by_key(|(_, a)| a.chars().count())
    else {
        return whole;
    };
    let before = ends(&argv[..i].join(" "), EDGE);
    let n = long.chars().count();
    let mut s = format!("{before}: {n} characters: `{}`", ends(long, EDGE));
    let after = &argv[i + 1..];
    if !after.is_empty() {
        let rest = after.join(" ");
        s.push_str(&format!(
            ", then {} more characters: {}",
            rest.chars().count(),
            ends(&rest, EDGE / 2)
        ));
    }
    s
}

/// What the app makes of a process.
pub fn judge(p: &Process, app: &str) -> Who {
    let exe_name = identity::file_name(&p.exe.path).to_string();
    let kind = if p.argv_whole {
        identity::classify(&p.exe.path, &p.argv)
    } else {
        // A command line too long to read whole: if it's an interpreter,
        // its script can't be known.
        match identity::classify(&p.exe.path, &p.argv) {
            Kind::Interpreter { .. } => Kind::Interpreter {
                script: Script::Inline,
            },
            k => k,
        }
    };
    let shown_exe = if p.deleted {
        format!("{} (deleted)", p.exe.path)
    } else {
        p.exe.path.clone()
    };
    let mut who = match &kind {
        Kind::Relay => Who {
            name: exe_name.clone(),
            detail: shown_exe,
            approval: None,
            harness_path: None,
            refuse: Some(format!(
                "{exe_name} relays the socket for other programs; connect directly"
            )),
            relative_script: false,
            every_time: None,
        },
        // The app's own command line tool (`app ctl …`): whoever runs it
        // controls the app through it, so it's asked about every time,
        // like inline code. A headless run may pre-approve it.
        // What it's told to do, after its real path: the name it gives
        // itself (argv[0]) could be anything.
        Kind::Program if exe_name == app => Who {
            name: exe_name,
            detail: command_line(
                &std::iter::once(shown_exe)
                    .chain(p.argv.iter().skip(1).cloned())
                    .collect::<Vec<_>>(),
            ),
            approval: None,
            harness_path: Some(p.exe.path.clone()),
            refuse: None,
            relative_script: false,
            every_time: Some("Any program can run this command".into()),
        },
        Kind::Program => Who {
            name: exe_name,
            detail: shown_exe,
            approval: Some(Approval {
                program: p.exe.clone(),
                script: None,
            }),
            harness_path: Some(p.exe.path.clone()),
            refuse: None,
            relative_script: false,
            every_time: None,
        },
        Kind::Interpreter { .. } => match &p.script {
            Some(script) => Who {
                name: identity::file_name(&script.path).to_string(),
                detail: format!("{shown_exe} {}", script.path),
                approval: Some(Approval {
                    program: p.exe.clone(),
                    script: Some(script.clone()),
                }),
                harness_path: Some(script.path.clone()),
                refuse: None,
                relative_script: false,
                every_time: None,
            },
            // Inline code, a module, stdin, or a script that isn't a file
            // named by its absolute path: the whole command line, so the
            // person sees what runs.
            None => Who {
                name: exe_name,
                detail: command_line(&p.argv),
                approval: None,
                harness_path: None,
                refuse: None,
                relative_script: matches!(
                    &kind,
                    Kind::Interpreter { script: Script::File(s) } if !s.starts_with('/')
                ),
                every_time: None,
            },
        },
        // php, java, awk…: asked every time, with the whole command line.
        Kind::Unremembered { name } => Who {
            name: name.clone(),
            detail: command_line(&p.argv),
            approval: None,
            harness_path: None,
            refuse: None,
            relative_script: false,
            every_time: Some(format!("{name} scripts can't be remembered")),
        },
    };
    if !p.exact {
        who.approval = None;
    }
    // A deleted executable, another filesystem view, or a variable that
    // loads code: asked every time, never remembered, and never
    // pre-approved.
    if let (Some(why), None) = (&p.unsure, &who.refuse) {
        who.approval = None;
        who.harness_path = None;
        who.every_time = Some(why.clone());
    }
    who
}

/// For tests: the program at `path`, as if it had connected.
#[cfg(any(test, feature = "test-support"))]
impl Who {
    pub fn program(path: &str) -> Who {
        Who {
            name: identity::file_name(path).into(),
            detail: path.into(),
            approval: Some(Approval {
                program: FileId {
                    path: path.into(),
                    device: 1,
                    inode: 2,
                },
                script: None,
            }),
            harness_path: Some(path.into()),
            refuse: None,
            relative_script: false,
            every_time: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    fn process(exe: &str, argv: &str, script: Option<&str>, exact: bool) -> Process {
        Process {
            exe: FileId {
                path: exe.into(),
                device: 1,
                inode: 2,
            },
            argv: argv.split(' ').map(String::from).collect(),
            argv_whole: true,
            script: script.map(|s| FileId {
                path: s.into(),
                device: 1,
                inode: 3,
            }),
            exact,
            deleted: false,
            unsure: None,
        }
    }

    /// Whether this kernel has `SO_PEERPIDFD` (Linux 6.5). Tests that need
    /// it skip, saying so, on an older one.
    fn has_peerpidfd(test: &str) -> bool {
        let (a, _b) = UnixStream::pair().unwrap();
        match peer_pidfd(a.as_fd()) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("{test}: skipped: no SO_PEERPIDFD on this kernel ({e})");
                false
            }
        }
    }

    /// This test process connects to itself: the pidfd names it, and its
    /// executable is the test binary.
    #[test]
    fn reads_its_own_peer() {
        let (a, _b) = UnixStream::pair().unwrap();
        let me = std::process::id() as i32;
        let p = read(a.as_fd(), me).unwrap();
        let exe = std::env::current_exe().unwrap();
        let meta = fs::metadata(&exe).unwrap();
        assert_eq!(p.exe.inode, meta.ino());
        assert_eq!(p.exe.device, meta.dev());
        assert!(p.argv_whole);
        if has_peerpidfd("reads_its_own_peer: exact") {
            assert!(p.exact);
        }
    }

    /// A pid that isn't the one `SO_PEERCRED` gives is refused, whichever
    /// way the peer is pinned, and even as root (who could read pid 1).
    #[test]
    fn a_pid_that_isnt_the_peers_is_refused() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert!(read(a.as_fd(), 1).is_err());
    }

    #[test]
    fn relays_are_refused() {
        for (exe, argv) in [
            (
                "/usr/bin/socat",
                "socat - UNIX-CONNECT:/run/user/1000/my-app-1.sock",
            ),
            ("/usr/bin/nc", "nc -U /run/user/1000/my-app-1.sock"),
            ("/usr/bin/curl", "curl --unix-socket /run/x.sock http://x/"),
        ] {
            let who = judge(&process(exe, argv, None, true), "my-app");
            assert!(who.refuse.is_some(), "{exe}");
            assert!(who.approval.is_none());
        }
    }

    /// `my-app ctl` passes on what any caller says: a yes is never
    /// remembered, but a headless run's config can let it in.
    #[test]
    fn our_own_client_is_never_remembered() {
        let w = judge(
            &process(
                "/usr/bin/my-app",
                "/elsewhere/my-app ctl run home.show",
                None,
                true,
            ),
            "my-app",
        );
        assert_eq!(w.approval, None);
        assert_eq!(w.harness_path.as_deref(), Some("/usr/bin/my-app"));
        assert_eq!(w.detail, "/usr/bin/my-app ctl run home.show");
        assert!(w.every_time.is_some());
    }

    /// `python3 -c`: no script file, so it's asked every time and nothing
    /// is remembered; nor can a headless run pre-approve it.
    #[test]
    fn inline_code_is_never_remembered() {
        let who = judge(
            &process(
                "/usr/bin/python3.12",
                "python3 -c import socket",
                None,
                true,
            ),
            "my-app",
        );
        assert!(who.refuse.is_none());
        assert_eq!(who.approval, None);
        assert_eq!(who.harness_path, None);
        assert_eq!(who.detail, "python3 -c import socket");
        assert!(!who.relative_script);
    }

    #[test]
    fn scripts_name_the_prompt_and_the_approval() {
        let who = judge(
            &process(
                "/usr/bin/python3.12",
                "python3 /home/m/agent.py",
                Some("/home/m/agent.py"),
                true,
            ),
            "my-app",
        );
        assert_eq!(who.name, "agent.py");
        let a = who.approval.unwrap();
        assert_eq!(a.program.path, "/usr/bin/python3.12");
        assert_eq!(a.script.unwrap().path, "/home/m/agent.py");
        assert_eq!(who.harness_path.as_deref(), Some("/home/m/agent.py"));
    }

    #[test]
    fn the_fallback_is_never_remembered() {
        let who = judge(&process("/opt/agent", "agent", None, false), "my-app");
        assert_eq!(who.approval, None);
        assert_eq!(who.harness_path.as_deref(), Some("/opt/agent"));
    }

    /// A relative path depends on a working directory that can change
    /// while it's read: never remembered, and the prompt says why.
    #[test]
    fn a_relative_script_is_asked_every_time() {
        // Cargo.toml is in the test's working directory, the crate's.
        assert!(Path::new("Cargo.toml").is_file());
        assert_eq!(script_file("Cargo.toml"), None);
        assert_eq!(script_file("./Cargo.toml"), None);
        let who = judge(
            &process("/usr/bin/python3", "python3 agent.py", None, true),
            "my-app",
        );
        assert_eq!(who.approval, None);
        assert!(who.relative_script);
    }

    /// `/dev/fd/N` and `/proc/…/fd/N` name an open file, which can be
    /// anything by the time it's read again.
    #[test]
    fn a_script_named_by_an_open_file_is_asked_every_time() {
        let dir = std::env::temp_dir().join(format!("aa-peer-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent.py");
        fs::write(&path, "print(1)\n").unwrap();
        let f = fs::File::open(&path).unwrap();
        let fd = f.as_raw_fd();
        assert!(script_file(path.to_str().unwrap()).is_some());
        for arg in [
            format!("/dev/fd/{fd}"),
            format!("/proc/self/fd/{fd}"),
            format!("/proc/{}/fd/{fd}", std::process::id()),
            "/dev/stdin".to_string(),
        ] {
            assert_eq!(script_file(&arg), None, "{arg}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// An exec between the first reading and the second swaps the program
    /// the script was read for: the connection is refused. A stand-in
    /// `/proc` folder is changed in between, so no process is spawned
    /// (a fork here would hold other tests' sockets open for a moment).
    /// Real clients are read end to end in tests/automation.rs.
    #[test]
    fn a_peer_that_execs_while_read_is_refused() {
        let dir = std::env::temp_dir().join(format!("aa-exec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("python3"), "").unwrap();
        fs::write(dir.join("sleep"), "").unwrap();
        let fake = dir.join("proc");
        fs::create_dir(&fake).unwrap();
        let (a, _b) = UnixStream::pair().unwrap();
        let me = std::process::id() as i32;
        let set = |exe: &str, cmdline: &[u8]| {
            let _ = fs::remove_file(fake.join("exe"));
            std::os::unix::fs::symlink(dir.join(exe), fake.join("exe")).unwrap();
            fs::write(fake.join("cmdline"), cmdline).unwrap();
        };
        set("python3", b"python3\0/a/agent.py\0");
        assert!(read_between(a.as_fd(), me, &fake, || {}).is_ok());
        // The executable changes.
        let r = read_between(a.as_fd(), me, &fake, || {
            set("sleep", b"python3\0/a/agent.py\0")
        });
        assert!(r.is_err(), "{r:?}");
        // The command line changes.
        set("python3", b"python3\0/a/agent.py\0");
        let r = read_between(a.as_fd(), me, &fake, || {
            set("python3", b"python3\0/b/other.py\0")
        });
        assert!(r.is_err(), "{r:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Inline code padded to push what runs out of sight shows its start,
    /// its end and its length.
    #[test]
    fn a_padded_command_shows_its_start_and_end() {
        let code = format!("import socket{}app.drive()", " ".repeat(400));
        let mut p = process("/usr/bin/python3", "python3 -c", None, true);
        p.argv.push(code.clone());
        let who = judge(&p, "my-app");
        let n = code.chars().count();
        assert!(
            who.detail
                .starts_with(&format!("python3 -c: {n} characters: `import socket")),
            "{}",
            who.detail
        );
        assert!(who.detail.ends_with("app.drive()`"), "{}", who.detail);
        assert!(who.detail.chars().count() < 160, "{}", who.detail);
    }

    /// A stand-in `/proc/<pid>` folder: `exe` links to a file named like
    /// the program, with the command line and environment given.
    struct FakeProc {
        dir: PathBuf,
    }

    impl FakeProc {
        /// In this process's mount namespace and root, as a process
        /// started from here would be.
        fn new(name: &str) -> FakeProc {
            let dir = std::env::temp_dir().join(format!("aa-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("proc/ns")).unwrap();
            fs::create_dir_all(dir.join("bin")).unwrap();
            let f = FakeProc { dir };
            f.set_view(
                Some(&fs::read_link("/proc/self/ns/mnt").unwrap()),
                Some(Path::new("/")),
            );
            f
        }

        /// Points `ns/mnt` and `root` where given; None removes them.
        fn set_view(&self, ns: Option<&Path>, root: Option<&Path>) {
            let proc_dir = self.dir.join("proc");
            for (link, to) in [(proc_dir.join("ns/mnt"), ns), (proc_dir.join("root"), root)] {
                let _ = fs::remove_file(&link);
                if let Some(to) = to {
                    std::os::unix::fs::symlink(to, &link).unwrap();
                }
            }
        }

        /// Reads and judges a process running `argv` (`argv[0]` names the
        /// executable) with `environ`, or no environ file at all.
        fn judge(&self, argv: &[&str], environ: Option<&str>) -> Who {
            let environ = environ.map(|e| e.replace(' ', "\0"));
            self.judge_exe(argv[0], argv, environ.as_deref().map(str::as_bytes))
        }

        /// `judge`, with the executable's file name and the raw environ
        /// file given.
        fn judge_exe(&self, exe: &str, argv: &[&str], environ: Option<&[u8]>) -> Who {
            let exe = self.dir.join("bin").join(exe);
            fs::write(&exe, "").unwrap();
            let proc_dir = self.dir.join("proc");
            let _ = fs::remove_file(proc_dir.join("exe"));
            std::os::unix::fs::symlink(&exe, proc_dir.join("exe")).unwrap();
            let mut cmdline = Vec::new();
            for a in argv {
                cmdline.extend_from_slice(a.as_bytes());
                cmdline.push(0);
            }
            fs::write(proc_dir.join("cmdline"), cmdline).unwrap();
            let _ = fs::remove_file(proc_dir.join("environ"));
            if let Some(env) = environ {
                fs::write(proc_dir.join("environ"), env).unwrap();
            }
            let (a, _b) = UnixStream::pair().unwrap();
            let p = read_between(a.as_fd(), std::process::id() as i32, &proc_dir, || {}).unwrap();
            judge(&p, "my-app")
        }

        fn script(&self, name: &str) -> String {
            let p = self.dir.join(name);
            fs::write(&p, "").unwrap();
            fs::canonicalize(p).unwrap().to_string_lossy().into_owned()
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// One case per interpreter family: with a variable that loads code
    /// set, the client is asked every time (never remembered or
    /// pre-approved) and the prompt says which variable; without it, the
    /// same command line is remembered.
    #[test]
    fn code_loading_variables_are_asked_every_time() {
        let f = FakeProc::new("env");
        let has_exact = has_peerpidfd("code_loading_variables_are_asked_every_time");
        for (argv, script, var) in [
            (&["node", "@"][..], "a.js", "NODE_OPTIONS"),
            (&["perl", "@"], "a.pl", "PERL5OPT"),
            (&["ruby", "@"], "a.rb", "RUBYOPT"),
            (&["bash", "@"], "a.sh", "BASH_ENV"),
            (&["sh", "@"], "a.sh", "ENV"),
            (&["python3", "@"], "a.py", "PYTHONPATH"),
            (&["python3", "@"], "a.py", "PYTHONUSERBASE"),
            (&["python3", "@"], "a.py", "PYTHONWARNINGS"),
            (&["python3", "@"], "a.py", "PYTHONBREAKPOINT"),
            (&["python3", "@"], "a.py", "PYTHONPYCACHEPREFIX"),
            (&["node", "@"], "a.js", "NODE_REPL_EXTERNAL_MODULE"),
            (&["bash", "@"], "a.sh", "SHELLOPTS"),
            (&["bash", "@"], "a.sh", "BASHOPTS"),
            (&["bash", "@"], "a.sh", "PS4"),
            (&["zsh", "@"], "a.sh", "ZDOTDIR"),
            // A plain program: the loader's variables count for it too.
            (&["agent"], "unused", "LD_PRELOAD"),
        ] {
            let path = f.script(script);
            let argv: Vec<&str> = argv
                .iter()
                .map(|a| if *a == "@" { path.as_str() } else { a })
                .collect();
            let clean = f.judge(&argv, Some("HOME=/home/m PATH=/usr/bin"));
            if has_exact {
                assert!(clean.approval.is_some(), "{argv:?} without {var}");
            }
            assert!(clean.harness_path.is_some(), "{argv:?}");
            let empty = f.judge(&argv, Some(&format!("HOME=/home/m {var}=")));
            assert!(empty.harness_path.is_some(), "{argv:?}: empty is unset");
            let who = f.judge(&argv, Some(&format!("HOME=/home/m {var}=/tmp/x")));
            assert_eq!(who.approval, None, "{argv:?} {var}");
            assert_eq!(who.harness_path, None, "{argv:?} {var}: never pre-approved");
            assert_eq!(who.every_time.as_deref(), Some(&*format!("{var} is set")));
        }
    }

    /// An environment that can't be read is "can't tell" too.
    #[test]
    fn an_unreadable_environment_is_asked_every_time() {
        let f = FakeProc::new("env-gone");
        let who = f.judge(&["agent"], None);
        assert_eq!(who.approval, None);
        assert_eq!(who.harness_path, None);
        assert_eq!(
            who.every_time.as_deref(),
            Some("Its environment can't be read")
        );
    }

    /// A variable that loads code counts whatever bytes it holds; one
    /// that isn't valid UTF-8 was skipped before.
    #[test]
    fn a_variable_that_isnt_text_is_asked_every_time() {
        let f = FakeProc::new("env-bytes");
        let path = f.script("a.py");
        for (argv, entry, why) in [
            (
                &["python3", path.as_str()][..],
                &b"PYTHONPATH=/tmp/\xff"[..],
                "PYTHONPATH is set",
            ),
            (&["agent"], b"LD_PRELOAD=/tmp/\xff.so", "LD_PRELOAD is set"),
            (
                &["agent"],
                b"LD_\xff=x",
                "An environment variable's name isn't text",
            ),
        ] {
            let mut environ = b"HOME=/home/m\0".to_vec();
            environ.extend_from_slice(entry);
            let who = f.judge_exe(argv[0], argv, Some(&environ));
            assert_eq!(who.approval, None, "{argv:?}");
            assert_eq!(who.harness_path, None, "{argv:?}");
            assert_eq!(who.every_time.as_deref(), Some(why), "{argv:?}");
        }
    }

    /// A process in another mount namespace or under another root names
    /// paths that aren't the files read here: asked every time. So is one
    /// whose view can't be read.
    #[test]
    fn another_filesystem_view_is_asked_every_time() {
        let f = FakeProc::new("view");
        let path = f.script("a.py");
        let argv = ["python3", path.as_str()];
        let env = Some("HOME=/home/m");
        let has_exact = has_peerpidfd("another_filesystem_view_is_asked_every_time");
        let same = f.judge(&argv, env);
        assert!(same.harness_path.is_some());
        if has_exact {
            assert!(same.approval.is_some());
        }
        let ns = fs::read_link("/proc/self/ns/mnt").unwrap();
        let other_root = f.dir.join("bin");
        for (ns, root, why) in [
            (
                Some(Path::new("mnt:[1]")),
                Some(Path::new("/")),
                "It runs in another mount namespace",
            ),
            (
                None,
                Some(Path::new("/")),
                "It runs in another mount namespace",
            ),
            (
                Some(ns.as_path()),
                Some(other_root.as_path()),
                "It runs under another root folder",
            ),
            (
                Some(ns.as_path()),
                None,
                "It runs under another root folder",
            ),
        ] {
            f.set_view(ns, root);
            let who = f.judge(&argv, env);
            assert_eq!(who.approval, None, "{why}");
            assert_eq!(who.harness_path, None, "{why}");
            assert_eq!(who.every_time.as_deref(), Some(why));
        }
    }

    /// A deleted executable is classified by its name without
    /// " (deleted)": a relay is still refused, anything else is asked
    /// about every time.
    #[test]
    fn a_deleted_executable_is_asked_every_time() {
        let f = FakeProc::new("deleted");
        let env = Some(&b"HOME=/home/m"[..]);
        let nc = f.judge_exe("nc (deleted)", &["nc", "-U", "/run/x.sock"], env);
        assert!(nc.refuse.is_some(), "{nc:?}");
        let path = f.script("a.py");
        let py = f.judge_exe("python3 (deleted)", &["python3", &path], env);
        assert!(py.refuse.is_none());
        assert_eq!(py.approval, None);
        assert_eq!(py.harness_path, None);
        assert_eq!(
            py.every_time.as_deref(),
            Some("Its program was deleted or replaced since it started")
        );
        assert!(py.detail.contains("python3 (deleted)"), "{}", py.detail);
    }

    /// php, java, awk and the rest: asked every time, never remembered or
    /// pre-approved, and the prompt says why.
    #[test]
    fn other_interpreters_are_asked_every_time() {
        let f = FakeProc::new("unremembered");
        let path = f.script("t.php");
        let who = f.judge(&["php", "-f", &path, "-d", "x=1"], Some("HOME=/home/m"));
        assert_eq!(who.approval, None);
        assert_eq!(who.harness_path, None);
        assert_eq!(who.name, "php");
        assert_eq!(
            who.every_time.as_deref(),
            Some("php scripts can't be remembered")
        );
    }
}
