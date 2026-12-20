//! A throwaway session to run a real app in: its own home, config, state
//! and runtime folders, a headless Weston, and a client for the app's
//! control socket. Nothing in it can reach the desktop: the environment is
//! cleared, `XDG_RUNTIME_DIR` is a scratch folder, and no bus address is
//! set. Everything panics on failure, as a test should.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::json::{self, Value};

/// Set (to anything) where Weston has to be there, as in CI: a test that
/// needs it then fails without it instead of passing.
pub const NEED_WESTON: &str = "ALIAS_NEED_WESTON";

/// Set in the child `in_clean_env` runs.
const CLEAN: &str = "ALIAS_AUTOMATION_CLEAN_CHILD";

/// How long anything here is waited for.
const PATIENCE: Duration = Duration::from_secs(20);

/// Whether Weston is installed. A test returns early if it isn't.
pub fn have_weston() -> bool {
    let ok = Command::new("weston")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var_os(NEED_WESTON).is_none(),
            "weston isn't installed, and {NEED_WESTON} is set"
        );
        eprintln!("skipped: weston isn't installed");
    }
    ok
}

/// Waits until `done`, or fails the test.
#[allow(clippy::disallowed_methods)] // Another process's progress: there's no event to wait on.
pub fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// This test binary's path, as the app reads it from `/proc`: what to
/// pre-approve.
pub fn me() -> String {
    std::fs::canonicalize(std::env::current_exe().unwrap())
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Runs the named test again in a child of this binary with a clean
/// environment, and returns false; in that child, returns true:
///
/// ```ignore
/// if !in_clean_env("drives_the_app") { return; }
/// ```
///
/// `cargo test` sets `LD_LIBRARY_PATH`, and a client with a variable that
/// loads code is never pre-approved, so a test that connects as itself has
/// to run in a clean one.
pub fn in_clean_env(test: &str) -> bool {
    if std::env::var_os(CLEAN).is_some() {
        return true;
    }
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(CLEAN, "1")
        .args(["--exact", test, "--test-threads", "1", "--nocapture"]);
    if let Some(v) = std::env::var_os(NEED_WESTON) {
        cmd.env(NEED_WESTON, v);
    }
    let out = cmd.output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        out.status.success(),
        "{test} in a clean environment:\n{stdout}{stderr}"
    );
    // The filter must have matched: the child ran it.
    assert!(stdout.contains("1 passed"), "{stdout}");
    false
}

/// The session. Dropping it kills what it started and removes its folder.
pub struct Session {
    app: String,
    dir: PathBuf,
    children: Vec<Child>,
}

impl Drop for Session {
    fn drop(&mut self) {
        for c in self.children.iter_mut().rev() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Session {
    /// A session for `app` (its short name). `name` tells this test's
    /// folder from another's: keep it short, as a socket's path must fit in
    /// 108 bytes.
    pub fn new(app: &str, name: &str) -> Session {
        let dir = std::env::temp_dir().join(format!("aa-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = Session {
            app: app.into(),
            dir,
            children: Vec::new(),
        };
        for d in [s.runtime_dir(), s.config_dir(), s.dir.join("state")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let only_us = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(s.runtime_dir(), only_us).unwrap();
        s
    }

    /// The scratch folder everything is in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.dir.join("run")
    }

    /// The app's own config folder, for what it should start with.
    pub fn config_dir(&self) -> PathBuf {
        self.dir.join("home/.config").join(&self.app)
    }

    /// The app's automation log.
    pub fn log(&self) -> String {
        let path = self.dir.join("state").join(&self.app);
        std::fs::read_to_string(path.join("automation.log")).unwrap_or_default()
    }

    /// Gives `cmd` the session's environment, and nothing else of ours.
    pub fn env(&self, cmd: &mut Command) {
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.dir.join("home"))
            .env("XDG_CONFIG_HOME", self.dir.join("home/.config"))
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_RUNTIME_DIR", self.runtime_dir())
            .env("WAYLAND_DISPLAY", "wl-test")
            .env("NO_AT_BRIDGE", "1");
    }

    /// Starts a headless Weston, the session's `WAYLAND_DISPLAY`.
    pub fn weston(&mut self, width: u32, height: u32) {
        let ini = self.dir.join("weston.ini");
        let log = self.dir.join("weston.log");
        std::fs::write(
            &ini,
            "[core]\nidle-time=0\nrequire-input=false\n\n[shell]\npanel-position=none\nanimation=none\nstartup-animation=none\nclose-animation=none\nfocus-animation=none\n",
        )
        .unwrap();
        let mut cmd = Command::new("weston");
        self.env(&mut cmd);
        cmd.env_remove("WAYLAND_DISPLAY")
            .args(["--backend=headless", "--renderer=pixman"])
            .arg("--socket=wl-test")
            .arg(format!("--width={width}"))
            .arg(format!("--height={height}"))
            .arg(format!("--config={}", ini.display()))
            .arg(format!("--log={}", log.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut weston = cmd.spawn().expect("start weston");
        let sock = self.runtime_dir().join("wl-test");
        wait_for("weston's socket", || {
            if let Ok(Some(st)) = weston.try_wait() {
                let log = std::fs::read_to_string(&log).unwrap_or_default();
                panic!("weston exited ({st}):\n{log}");
            }
            sock.exists()
        });
        self.children.push(weston);
    }

    /// A scratch automation config that pre-approves `paths`, for
    /// `--headless --config`. It's outside the scratch home's config
    /// folder: a config there would be the real one to the app.
    pub fn preapprove(&self, paths: &[&str]) -> PathBuf {
        let path = self.dir.join("automation.toml");
        let text: String = paths
            .iter()
            .map(|p| {
                let mut s = String::from("[[preapproved]]\npath = ");
                json::write_str(&mut s, p);
                s.push('\n');
                s
            })
            .collect();
        std::fs::write(&path, text).unwrap();
        path
    }

    /// Starts `cmd` in the session; returns its pid. What it prints on
    /// stderr is in `stderr`.
    pub fn start(&mut self, mut cmd: Command, env: &[(&str, &str)]) -> u32 {
        self.env(&mut cmd);
        let err = std::fs::File::create(self.dir.join("app.err")).unwrap();
        cmd.envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(err);
        let child = cmd.spawn().expect("start the app");
        let pid = child.id();
        self.children.push(child);
        pid
    }

    pub fn stderr(&self) -> String {
        std::fs::read_to_string(self.dir.join("app.err")).unwrap_or_default()
    }

    /// Where the app with `pid` has its socket.
    pub fn socket(&self, pid: u32) -> PathBuf {
        self.runtime_dir().join(format!("{}-{pid}.sock", self.app))
    }

    /// Connects to the app with `pid`, once its socket is there.
    pub fn connect(&self, pid: u32) -> Client {
        let path = self.socket(pid);
        let start = Instant::now();
        wait_for("the control socket", || {
            assert!(start.elapsed() < PATIENCE / 2, "{}", self.stderr());
            path.exists()
        });
        Client::connect(&path)
    }
}

/// A client of the control socket.
pub struct Client {
    r: BufReader<UnixStream>,
    next: u64,
}

impl Client {
    pub fn connect(path: &Path) -> Client {
        let s = UnixStream::connect(path).expect("connect");
        s.set_read_timeout(Some(PATIENCE)).unwrap();
        Client {
            r: BufReader::new(s),
            next: 1,
        }
    }

    /// The next line the app sends: a state message, or an answer.
    pub fn line(&mut self) -> Value {
        let mut s = String::new();
        self.r.read_line(&mut s).expect("an answer");
        json::parse(s.trim_end()).unwrap_or_else(|e| panic!("{e}: {s:?}"))
    }

    /// Sends a request (a JSON object, without an `id`), and returns its
    /// answer.
    pub fn req(&mut self, body: &str) -> Value {
        let id = self.next;
        self.next += 1;
        let rest = body.strip_prefix('{').expect("a JSON object");
        let line = format!("{{\"id\":{id},{rest}\n");
        self.r.get_mut().write_all(line.as_bytes()).unwrap();
        let v = self.line();
        assert_eq!(v.get("id").and_then(Value::as_index), Some(id), "{v:?}");
        v
    }

    /// The same, for a request that has to work.
    pub fn ok(&mut self, body: &str) -> Value {
        let v = self.req(body);
        assert_eq!(v.get("ok"), Some(&Value::Bool(true)), "{body}: {v:?}");
        v
    }

    /// The screen tree's nodes.
    pub fn tree(&mut self) -> Vec<Value> {
        let v = self.ok(r#"{"cmd":"tree"}"#);
        v.get("nodes").and_then(Value::as_arr).unwrap().to_vec()
    }

    /// A screenshot: its header, and its bytes (`rgba` or `png`).
    pub fn screenshot(&mut self, format: &str) -> (Value, Vec<u8>) {
        let v = self.ok(&format!(r#"{{"cmd":"screenshot","format":"{format}"}}"#));
        let n = v.get("bytes").and_then(Value::as_index).unwrap() as usize;
        let mut bytes = vec![0; n];
        self.r.read_exact(&mut bytes).unwrap();
        (v, bytes)
    }
}
