use super::*;
use crate::config::{Approval, FileId};
use crate::input::Key;
use crate::json::Value;
use crate::testing::{BADGE, BADGE_PAUSED, StandIn};
use std::io::BufRead;
use std::os::unix::fs::PermissionsExt;

const ARMING: Duration = Duration::from_millis(500);

struct T {
    server: Server,
    app: StandIn,
    dir: PathBuf,
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn setup(name: &str, headless: bool, config: Config) -> T {
    let dir = std::env::temp_dir().join(format!("aa-srv-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let opts = Options {
        app: "my-app",
        title: "My App",
        version: "1.2.3",
        headless,
        config: None,
        prompt_arming: ARMING,
    };
    T {
        server: Server::in_folder(&opts, &dir, config),
        app: StandIn::default(),
        dir,
    }
}

/// Lets a deadline that was just brought forward pass.
#[allow(clippy::disallowed_methods)] // A real timerfd has to expire.
fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn approval(path: &str) -> Approval {
    Approval {
        program: FileId {
            path: path.into(),
            device: 1,
            inode: 2,
        },
        script: None,
    }
}

fn who(path: &str, remember: bool) -> Who {
    Who {
        name: path.rsplit('/').next().unwrap().into(),
        detail: path.into(),
        approval: remember.then(|| approval(path)),
        harness_path: Some(path.into()),
        refuse: None,
        relative_script: false,
        every_time: None,
    }
}

impl T {
    fn connect(&mut self, who: Who) -> io::BufReader<UnixStream> {
        let b = self.server.connect_as(who, &mut self.app);
        b.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        io::BufReader::new(b)
    }

    /// Runs the app's loop until nothing is ready.
    fn pump(&mut self) {
        for _ in 0..10_000 {
            self.server.tick(&mut self.app);
            if !wake(self.server.fd(), Duration::ZERO) {
                return;
            }
            self.server.ready(&mut self.app);
        }
        panic!("the loop never went idle");
    }

    /// Brings the prompt's arming deadline forward to now, and lets
    /// the timer fire.
    fn arm(&mut self) {
        if self.server.arm_at.is_some() {
            self.server.arm_at = Some(Instant::now());
            self.server.reschedule();
            pause(1);
            self.pump();
        }
    }

    /// A person's key, once the prompt is armed.
    fn hardware(&mut self, key: Key) {
        self.arm();
        self.early(key);
    }

    /// A person's key, without waiting for the prompt to arm.
    fn early(&mut self, key: Key) {
        self.app.person(key);
        self.server.tick(&mut self.app);
        self.pump();
    }

    fn send(&mut self, c: &mut io::BufReader<UnixStream>, line: &str) {
        c.get_mut()
            .write_all(format!("{line}\n").as_bytes())
            .unwrap();
        self.pump();
    }
}

/// Waits for the server's fd, as an app's event loop does.
fn wake(fd: BorrowedFd, wait: Duration) -> bool {
    use rustix::event::{PollFd, PollFlags, poll};
    let wait = Timespec {
        tv_sec: wait.as_secs() as _,
        tv_nsec: wait.subsec_nanos() as _,
    };
    poll(
        &mut [PollFd::from_borrowed_fd(fd, PollFlags::IN)],
        Some(&wait),
    )
    .unwrap()
        > 0
}

/// The sources ready in the server's own set.
fn sources(t: &T) -> Vec<u64> {
    let mut evs: Vec<epoll::Event> = Vec::with_capacity(8);
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let spare = rustix::buffer::spare_capacity(&mut evs);
    epoll::wait(&t.server.ep, spare, Some(&zero)).unwrap();
    evs.iter().map(|e| e.data.u64()).collect()
}

fn line(c: &mut io::BufReader<UnixStream>) -> String {
    let mut s = String::new();
    c.read_line(&mut s).unwrap();
    s
}

/// Nothing more arrives, and the connection is still open.
fn silent(c: &mut io::BufReader<UnixStream>) -> bool {
    let mut s = String::new();
    match c.read_line(&mut s) {
        Err(e) => e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut,
        Ok(_) => false,
    }
}

/// The server hung up: end of file, or a reset when it closed with
/// requests it never read still queued (Linux resets the peer then).
fn closed(c: &mut io::BufReader<UnixStream>) -> bool {
    let mut s = String::new();
    match c.read_line(&mut s) {
        Ok(0) => true,
        Err(e) => e.kind() == io::ErrorKind::ConnectionReset,
        Ok(_) => false,
    }
}

#[test]
fn approval_refused() {
    let mut t = setup("deny", false, Config::default());
    let mut a = t.connect(who("/opt/agent", true));
    assert!(line(&mut a).contains("\"waiting\""));
    assert!(t.app.prompting());
    // Until it's answered, requests get nothing.
    t.send(&mut a, r#"{"cmd":"tree"}"#);
    assert!(silent(&mut a));
    // Focus starts on Deny: a person presses Enter.
    t.hardware(Key::Enter);
    assert!(line(&mut a).contains("\"denied\""));
    assert!(closed(&mut a));
    assert!(!t.app.prompting());
    // Not asked again in this run.
    let mut again = t.connect(who("/opt/agent", true));
    assert!(line(&mut again).contains("denied earlier"));
    assert!(!t.app.prompting());
    assert!(!t.dir.join("automation.toml").exists());
}

#[test]
fn approval_allowed_is_remembered() {
    let mut t = setup("allow", false, Config::default());
    let mut a = t.connect(who("/opt/agent", true));
    line(&mut a);
    t.hardware(Key::Tab);
    t.hardware(Key::Enter);
    assert!(line(&mut a).contains("\"approved\""));
    t.send(&mut a, r#"{"id":1,"cmd":"ping"}"#);
    assert!(line(&mut a).contains("\"id\":1,\"ok\":true"));
    let stored = fs::read_to_string(t.dir.join("automation.toml")).unwrap();
    assert!(config::parse(&stored).approves(&approval("/opt/agent")));
    // The next connection from it isn't asked.
    let mut b = t.connect(who("/opt/agent", true));
    assert!(line(&mut b).contains("\"approved\""));
    assert!(!t.app.prompting());
}

/// `python3 -c`: approved for this connection only.
#[test]
fn inline_code_is_asked_every_time() {
    let mut t = setup("inline", false, Config::default());
    let mut a = t.connect(who("python3 -c x", false));
    line(&mut a);
    t.hardware(Key::Tab);
    t.hardware(Key::Enter);
    assert!(line(&mut a).contains("\"approved\""));
    assert!(!t.dir.join("automation.toml").exists());
    let mut b = t.connect(who("python3 -c x", false));
    assert!(line(&mut b).contains("\"waiting\""));
    assert!(t.app.prompting());
}

/// An approved client tries every way to press Allow on another
/// client's prompt: keys, a click on its bounds from the tree, running
/// an action. None reach it.
#[test]
fn automation_cannot_press_the_approval_prompt() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/approved"));
    let mut t = setup("press", false, config);
    let mut b = t.connect(who("/opt/approved", true));
    assert!(line(&mut b).contains("\"approved\""));
    let mut a = t.connect(who("/opt/new", true));
    assert!(line(&mut a).contains("\"waiting\""));
    assert!(t.app.prompting());
    t.send(&mut b, r#"{"cmd":"tree"}"#);
    let tree = line(&mut b);
    let v = crate::json::parse(tree.trim()).unwrap();
    let allow = v
        .get("nodes")
        .and_then(Value::as_arr)
        .unwrap()
        .iter()
        .find(|n| n.get("label").and_then(Value::as_str) == Some("Allow"))
        .unwrap()
        .clone();
    assert_eq!(
        allow.get("hardware_only").and_then(Value::as_bool),
        Some(true)
    );
    let bounds: Vec<f64> = allow
        .get("bounds")
        .and_then(Value::as_arr)
        .unwrap()
        .iter()
        .map(|n| n.as_f64().unwrap())
        .collect();
    let (x, y) = (bounds[0] + bounds[2] / 2.0, bounds[1] + bounds[3] / 2.0);
    for req in [
        r#"{"cmd":"key","key":"Tab"}"#.to_string(),
        r#"{"cmd":"key","key":"Enter"}"#.into(),
        r#"{"cmd":"key","key":"Space"}"#.into(),
        format!(r#"{{"cmd":"click","x":{x},"y":{y}}}"#),
        format!(r#"{{"cmd":"press","x":{x},"y":{y}}}"#),
        format!(r#"{{"cmd":"release","x":{x},"y":{y}}}"#),
        r#"{"cmd":"text","text":"\n"}"#.into(),
        r#"{"cmd":"run","action":"page.next"}"#.into(),
    ] {
        t.send(&mut b, &req);
        let answer = line(&mut b);
        assert!(answer.contains("\"ok\":false"), "{req}: {answer}");
        assert!(answer.contains("only a person"), "{answer}");
    }
    assert!(t.app.prompting(), "still asking");
    assert!(silent(&mut a), "not approved");
    assert!(!t.dir.join("automation.toml").exists());
}

/// The timer's time left: zero when it's disarmed.
fn timer_left(t: &T) -> Duration {
    let spec = rustix::time::timerfd_gettime(&t.server.timer.fd).unwrap();
    Duration::new(spec.it_value.tv_sec as u64, spec.it_value.tv_nsec as u32)
}

/// A key that was on its way when the prompt appeared, or that comes
/// within `Options::prompt_arming` of it, doesn't answer it. The timer
/// arms it, and is set only while the prompt is up.
#[test]
fn the_prompt_ignores_input_until_it_is_armed() {
    let mut t = setup("arming", false, Config::default());
    assert_eq!(timer_left(&t), Duration::ZERO, "idle: no timer");
    let mut a = t.connect(who("/opt/new", true));
    assert!(line(&mut a).contains("\"waiting\""));
    assert!(t.app.prompting());
    let left = timer_left(&t);
    assert!(left > Duration::ZERO && left <= ARMING);
    // Queued with whatever showed the prompt: Tab to Allow, Enter.
    t.early(Key::End);
    t.early(Key::Enter);
    t.early(Key::Escape);
    assert!(t.app.prompting(), "not answered");
    assert!(silent(&mut a));
    // The real timer arms it.
    assert!(wake(t.server.fd(), Duration::from_secs(2)));
    assert!(sources(&t).contains(&TIMER));
    t.pump();
    assert_eq!(timer_left(&t), Duration::ZERO, "disarmed once fired");
    t.early(Key::End);
    t.early(Key::Enter);
    assert!(line(&mut a).contains("\"approved\""));
    assert!(!t.app.prompting());
    assert_eq!(timer_left(&t), Duration::ZERO);
}

#[test]
fn a_relay_is_refused() {
    let mut t = setup("relay", false, Config::default());
    let mut w = who("/usr/bin/socat", true);
    w.refuse = Some("socat relays the socket for other programs".into());
    let mut c = t.connect(w);
    assert!(line(&mut c).contains("\"refused\""));
    assert!(closed(&mut c));
    assert!(!t.app.prompting());
}

#[test]
fn an_oversized_message_is_refused() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("big", false, config);
    let mut c = t.connect(who("/opt/a", true));
    line(&mut c);
    let big = vec![b'x'; protocol::MAX_LINE + 1];
    // The socket takes it in pieces, so the loop runs between them.
    let w = c.get_mut().try_clone().unwrap();
    let writer = std::thread::spawn(move || {
        let mut w = w;
        let _ = w.write_all(&big);
    });
    for _ in 0..200 {
        t.pump();
        pause(2);
    }
    let answer = line(&mut c);
    assert!(answer.contains("over 65536 bytes"), "{answer}");
    assert!(closed(&mut c));
    let _ = writer.join();
}

/// A client that asks for screenshots and never reads them: the server
/// stops reading its requests once its queue passes OUT_SOFT, the loop
/// never blocks, and other clients are still answered.
#[test]
fn a_slow_reader_is_bounded() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/slow"));
    config.approved.push(approval("/opt/other"));
    let mut t = setup("slow", false, config);
    let mut slow = t.connect(who("/opt/slow", true));
    line(&mut slow);
    let reqs = r#"{"cmd":"screenshot"}
"#
    .repeat(200);
    slow.get_mut().write_all(reqs.as_bytes()).unwrap();
    let start = std::time::Instant::now();
    t.pump();
    assert!(start.elapsed() < Duration::from_secs(10));
    let shot = 1280 * 800 * 4;
    let c = t.server.clients.iter().flatten().next().unwrap();
    assert!(c.out_len <= OUT_SOFT + shot + 256, "{} queued", c.out_len);
    assert!(c.has_line(), "the rest wait unread");
    let mut other = t.connect(who("/opt/other", true));
    line(&mut other);
    t.send(&mut other, r#"{"id":9,"cmd":"ping"}"#);
    assert!(line(&mut other).contains("\"id\":9"));
    // Reading it lets it continue.
    let mut header = String::new();
    slow.read_line(&mut header).unwrap();
    assert!(header.contains("\"bytes\":4096000"), "{header}");
}

#[test]
fn the_badge_shows_while_a_client_is_attached() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("badge", false, config);
    let badge = |t: &mut T| t.app.tree().find(BADGE).is_some();
    assert!(!badge(&mut t));
    let waiting = t.connect(who("/opt/new", true));
    assert!(!badge(&mut t), "not for a client still waiting");
    let c = t.connect(who("/opt/a", true));
    assert!(badge(&mut t));
    drop(c);
    t.pump();
    assert!(!badge(&mut t));
    drop(waiting);
}

#[test]
fn too_many_clients_are_refused() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("many", false, config);
    let mut keep = Vec::new();
    for _ in 0..MAX_CLIENTS {
        let mut c = t.connect(who("/opt/a", true));
        assert!(line(&mut c).contains("approved"));
        keep.push(c);
    }
    let mut c = t.connect(who("/opt/a", true));
    assert!(line(&mut c).contains("too many clients"));
}

#[test]
fn headless_runs_never_ask() {
    let mut config = Config::default();
    config.preapproved.push("/opt/harness".into());
    let mut t = setup("headless", true, config);
    let mut ok = t.connect(who("/opt/harness", true));
    assert!(line(&mut ok).contains("\"approved\""));
    let mut no = t.connect(who("/opt/other", true));
    assert!(line(&mut no).contains("not pre-approved"));
    let mut inline = t.connect(Who {
        harness_path: None,
        ..who("python3 -c x", false)
    });
    assert!(line(&mut inline).contains("not pre-approved"));
    assert!(!t.app.prompting());
}

#[test]
fn a_waiting_client_that_leaves_takes_its_prompt_with_it() {
    let mut t = setup("leave", false, Config::default());
    let a = t.connect(who("/opt/first", true));
    let mut b = t.connect(who("/opt/second", true));
    line(&mut b);
    let tree = t.app.tree();
    assert!(tree.find("Allow first to control Stand-in?").is_some());
    drop(a);
    t.pump();
    let tree = t.app.tree();
    assert!(tree.find("Allow second to control Stand-in?").is_some());
}

#[test]
fn input_and_actions_run_as_a_persons_would() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("input", false, config);
    let mut c = t.connect(who("/opt/a", true));
    line(&mut c);
    t.send(&mut c, r#"{"id":1,"cmd":"key","key":"n","mods":["ctrl"]}"#);
    assert!(line(&mut c).contains("\"ran\":[\"page.next\"]"));
    t.send(&mut c, r#"{"id":2,"cmd":"run","action":"page.print"}"#);
    assert!(line(&mut c).contains("\"ran\":false"));
    t.send(&mut c, r#"{"id":3,"cmd":"key","key":"Tab"}"#);
    line(&mut c);
    assert!(t.app.focused, "as for a person");
    t.send(&mut c, "not json");
    assert!(line(&mut c).contains("not JSON"));
    t.send(&mut c, r#"{"id":4,"cmd":"screenshot","format":"png"}"#);
    let header = line(&mut c);
    assert!(header.contains("\"format\":\"png\""));
    // What it did is logged.
    let log = fs::read_to_string(t.dir.join("automation.log")).unwrap();
    for want in [
        "connected",
        "approved (approved before)",
        "key Ctrl+n, which ran page.next",
        "ran page.print (not available yet)",
        "key Tab",
        "request refused: not JSON",
        "read the screenshot",
    ] {
        let want = format!("\"message\":\"{want}");
        assert!(log.contains(&want), "{want:?} not in:\n{log}");
    }
}

/// The clock is a test's to set: never in a run a person uses.
#[test]
fn the_clock_is_set_only_in_a_headless_run() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("clock", false, config);
    let mut c = t.connect(who("/opt/a", true));
    line(&mut c);
    t.send(&mut c, r#"{"cmd":"clock","set":"2030-01-01T00:00:00Z"}"#);
    assert!(line(&mut c).contains("only in a --headless run"));
    assert!(!log_of(&t).contains("\"time\":\"2030"));
}

fn secret_setup(name: &str) -> (T, io::BufReader<UnixStream>) {
    let mut config = Config::default();
    config.approved.push(approval("/opt/approved"));
    let mut t = setup(name, false, config);
    // Its field is a password field, with focus from the first Tab.
    t.app.secret = true;
    let mut c = t.connect(who("/opt/approved", true));
    assert!(line(&mut c).contains("\"approved\""));
    assert!(!t.app.focus_is_secret());
    (t, c)
}

fn log_of(t: &T) -> String {
    fs::read_to_string(t.dir.join("automation.log")).unwrap()
}

/// Keys sent one request at a time into a password field: no labels
/// in the log.
#[test]
fn keys_into_a_password_field_never_reach_the_log() {
    let (mut t, mut c) = secret_setup("secret-keys");
    t.send(&mut c, r#"{"cmd":"key","key":"Tab"}"#);
    assert!(line(&mut c).contains("\"ok\":true"));
    assert!(t.app.focus_is_secret());
    for k in ["q", "Z", "7", "Space"] {
        t.send(&mut c, &format!(r#"{{"cmd":"key","key":"{k}"}}"#));
        assert!(line(&mut c).contains("\"ok\":true"));
    }
    t.send(&mut c, r#"{"cmd":"text","text":"zebra"}"#);
    assert!(line(&mut c).contains("\"ok\":true"));
    let log = log_of(&t);
    assert!(log.contains("key Tab"), "{log}");
    for k in ["key q", "key Z", "key 7", "key Space", "zebra"] {
        assert!(!log.contains(k), "{k} in {log}");
    }
    assert!(
        log.contains("typed 5 characters into a password field"),
        "{log}"
    );
}

/// Text that tabs into a password field: what's typed before the tab
/// is logged, and only a count after it.
#[test]
fn text_that_tabs_into_a_password_field_logs_a_count_after_the_tab() {
    let (mut t, mut c) = secret_setup("secret-text");
    t.send(&mut c, r#"{"cmd":"text","text":"user\tkangaroo"}"#);
    assert!(line(&mut c).contains("\"ok\":true"));
    let log = log_of(&t);
    assert!(!log.contains("kangaroo"), "{log}");
    assert!(!log.contains("kang"), "{log}");
    assert!(log.contains("user"), "{log}");
    assert!(log.contains("8 characters into a password field"), "{log}");
}

/// After three denials in a run, every unapproved client is refused
/// without a prompt until the app restarts. The pause is logged once
/// and shown in the badge's place; approved clients still connect.
#[test]
fn three_denials_pause_requests_until_restart() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("pause", false, config);
    for i in 0..3 {
        let mut c = t.connect(who(&format!("/opt/agent{i}"), true));
        assert!(line(&mut c).contains("\"waiting\""));
        assert!(t.app.prompting());
        t.hardware(Key::Enter);
        assert!(line(&mut c).contains("\"denied\""));
    }
    for i in 3..8 {
        let mut c = t.connect(who(&format!("/opt/agent{i}"), true));
        let l = line(&mut c);
        assert!(l.contains("\"refused\"") && l.contains("paused"), "{l}");
        assert!(closed(&mut c));
        assert!(!t.app.prompting());
    }
    let log = fs::read_to_string(t.dir.join("automation.log")).unwrap();
    assert_eq!(log.matches("after 3 denials").count(), 1, "{log}");
    assert!(t.app.tree().find(BADGE_PAUSED).is_some());
    let mut ok = t.connect(who("/opt/a", true));
    assert!(line(&mut ok).contains("\"approved\""));
}

/// Several clients waiting with the same detail are all refused by
/// one Deny, so a flood of the same program asks once.
#[test]
fn one_deny_refuses_every_waiting_client_with_the_same_detail() {
    let mut t = setup("deny-all", false, Config::default());
    let mut same: Vec<_> = (0..MAX_WAITING)
        .map(|_| t.connect(who("/opt/agent", true)))
        .collect();
    for c in &mut same {
        assert!(line(c).contains("\"waiting\""));
    }
    t.hardware(Key::Enter);
    for c in &mut same {
        assert!(line(c).contains("\"denied\""));
        assert!(closed(c));
    }
    // Their places came free: the next is asked about.
    let mut other = t.connect(who("/opt/other", true));
    assert!(line(&mut other).contains("\"waiting\""));
    assert!(t.app.prompting(), "the other client is asked about next");
    assert!(silent(&mut other));
}

/// Fail closed: once the log can't be written, every client is closed
/// and new ones are refused.
#[test]
fn a_log_that_cant_be_written_stops_automation() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("log-fails", false, config);
    // A file where the log's folder should be: fails even as root.
    fs::write(t.dir.join("blocked"), "").unwrap();
    t.server.log = Log::new("my-app", Some(t.dir.join("blocked/automation.log")));
    let mut c = t.connect(who("/opt/a", true));
    t.pump();
    assert!(t.server.stopped());
    let mut saw = String::new();
    while let Ok(n) = c.read_line(&mut saw) {
        if n == 0 {
            break;
        }
    }
    assert!(saw.contains("log can't be written"), "{saw}");
    let mut late = t.connect(who("/opt/a", true));
    assert!(line(&mut late).contains("log can't be written"));
    // The socket is gone, though the app still holds the server, and
    // nothing wakes the app again.
    assert!(UnixStream::connect(t.server.path()).is_err());
    assert!(!t.server.path().exists());
    rustix::io::write(&*t.server.ident_fd, &1u64.to_ne_bytes()).unwrap();
    assert!(!wake(t.server.fd(), Duration::from_millis(20)));
    assert!(t.app.tree().find(BADGE).is_none());
}

/// A client that sends its requests and half-closes gets every answer,
/// even when it was paused with requests still unread in the socket.
#[test]
fn a_half_closed_client_gets_every_answer() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("half-close", false, config);
    let mut c = t.connect(who("/opt/a", true));
    line(&mut c);
    // One screenshot pauses it; the pings run past one read's worth.
    let mut reqs = String::from("{\"cmd\":\"screenshot\"}\n");
    for i in 0..4000 {
        reqs.push_str(&format!("{{\"id\":{i},\"cmd\":\"ping\"}}\n"));
    }
    assert!(reqs.len() > READ_CHUNK);
    let stream = c.into_inner();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let writer = stream.try_clone().unwrap();
    let reader = std::thread::spawn(move || {
        let mut r = io::BufReader::new(stream);
        let mut answers = 0;
        let mut last = String::new();
        loop {
            let mut l = String::new();
            match r.read_line(&mut l) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            answers += 1;
            if let Some(n) = l.split("\"bytes\":").nth(1) {
                let n: usize = n
                    .trim_end_matches(|c: char| !c.is_ascii_digit())
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap();
                io::copy(&mut (&mut r).take(n as u64), &mut io::sink()).unwrap();
            }
            last = l;
        }
        (answers, last)
    });
    let mut w = &writer;
    w.write_all(reqs.as_bytes()).unwrap();
    writer.shutdown(std::net::Shutdown::Write).unwrap();
    let start = Instant::now();
    while !reader.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(20), "stalled");
        t.pump();
        pause(1);
    }
    let (answers, last) = reader.join().unwrap();
    assert_eq!(answers, 4001, "{last}");
    assert!(last.contains("\"id\":3999"), "{last}");
}

/// Whether the listener wakes the loop for a waiting connection.
fn listening(t: &T) -> bool {
    sources(t).contains(&LISTEN)
}

/// After an accept error the listener sits out of the epoll set, so
/// it can't spin the loop, and comes back after a moment.
#[test]
fn an_accept_error_backs_off() {
    let mut t = setup("backoff", false, Config::default());
    let _waiting = UnixStream::connect(&t.server.path).unwrap();
    assert!(listening(&t));
    t.server.stop_listening();
    assert!(!listening(&t), "out of the set");
    assert!(timer_left(&t) > Duration::ZERO);
    // The timer puts it back.
    t.server.relisten_at = Some(Instant::now());
    t.server.reschedule();
    pause(1);
    assert!(sources(&t).contains(&TIMER));
    t.server.event(TIMER, EventFlags::IN, &mut t.app);
    assert!(listening(&t), "back in the set");
    assert_eq!(timer_left(&t), Duration::ZERO);
    // So does a client closing.
    t.server.stop_listening();
    let c = t.connect(who("/opt/x", false));
    drop(c);
    t.pump();
    assert!(t.server.relisten_at.is_none());
}

/// A stand-in for `peer::read` that takes 300 ms and names the
/// caller as `/opt/slow`.
fn slow_identify(_: std::os::fd::BorrowedFd, _: i32) -> Result<peer::Process, String> {
    pause(300);
    Ok(peer::Process {
        exe: FileId {
            path: "/opt/slow".into(),
            device: 1,
            inode: 2,
        },
        argv: vec!["slow".into()],
        argv_whole: true,
        script: None,
        exact: true,
        deleted: false,
        unsure: None,
    })
}

impl T {
    /// Runs the loop until `done`, waiting on epoll for workers.
    fn pump_until(&mut self, mut done: impl FnMut(&mut T) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "never happened");
            if wake(self.server.fd(), Duration::from_millis(20)) {
                self.server.ready(&mut self.app);
            }
            self.server.tick(&mut self.app);
        }
    }

    fn dial(&self) -> io::BufReader<UnixStream> {
        let c = UnixStream::connect(&self.server.path).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        io::BufReader::new(c)
    }
}

/// Reading who a client is never blocks the UI thread: the accept
/// returns at once, and the client waits, unanswered, until its
/// worker is done.
#[test]
fn identity_is_read_off_the_ui_thread() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/slow"));
    let mut t = setup("ident", false, config);
    t.server.identify = slow_identify;
    let mut c = t.dial();
    let start = Instant::now();
    t.server.event(LISTEN, EventFlags::IN, &mut t.app);
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(t.server.pending.iter().flatten().count(), 1);
    c.get_ref().set_nonblocking(true).unwrap();
    assert!(silent(&mut c), "nothing until it's identified");
    c.get_ref().set_nonblocking(false).unwrap();
    t.pump_until(|t| t.server.clients.iter().flatten().count() == 1);
    assert!(line(&mut c).contains("\"approved\""));
    assert_eq!(t.server.pending.iter().flatten().count(), 0);
    assert_eq!(timer_left(&t), Duration::ZERO, "nothing pending");
}

/// A client whose identity takes too long is refused; its worker keeps
/// its place until it finishes, so workers stay at most MAX_CLIENTS.
#[test]
fn identity_that_takes_too_long_is_refused() {
    let mut t = setup("ident-late", false, Config::default());
    t.server.identify = slow_identify;
    t.server.ident_deadline = Duration::from_millis(50);
    let mut cs: Vec<_> = (0..MAX_CLIENTS).map(|_| t.dial()).collect();
    t.server.event(LISTEN, EventFlags::IN, &mut t.app);
    assert_eq!(t.server.pending.iter().flatten().count(), MAX_CLIENTS);
    // One more is refused at once: every worker place is taken.
    let mut extra = t.dial();
    t.server.event(LISTEN, EventFlags::IN, &mut t.app);
    assert!(line(&mut extra).contains("too many clients"));
    for c in &mut cs {
        t.pump_until(|t| {
            t.server
                .pending
                .iter()
                .flatten()
                .all(|p| p.stream.is_none())
        });
        assert!(line(c).contains("in time"));
        // At once, though its worker still runs and holds it.
        c.get_ref().set_nonblocking(true).unwrap();
        assert!(closed(c));
    }
    assert_eq!(
        t.server.pending.iter().flatten().count(),
        MAX_CLIENTS,
        "still working"
    );
    t.pump_until(|t| t.server.pending.iter().all(Option::is_none));
    assert!(!t.app.prompting());
    assert_eq!(t.server.clients.iter().flatten().count(), 0);
}

/// A peer that hangs up before it's identified (another instance
/// checking for stale sockets) isn't asked about.
#[test]
fn a_peer_that_leaves_before_it_is_identified_is_not_asked_about() {
    let mut t = setup("ident-gone", false, Config::default());
    t.server.identify = slow_identify;
    let c = t.dial();
    t.server.event(LISTEN, EventFlags::IN, &mut t.app);
    drop(c);
    t.pump_until(|t| t.server.pending.iter().all(Option::is_none));
    assert!(!t.app.prompting());
    assert_eq!(t.server.clients.iter().flatten().count(), 0);
}

/// A client that sends a request and half-closes while it's being
/// identified still gets its state line and its answer.
#[test]
fn a_client_that_half_closes_while_identified_is_answered() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/slow"));
    let mut t = setup("half-ident", false, config);
    t.server.identify = slow_identify;
    let mut c = t.dial();
    c.get_mut()
        .write_all(b"{\"id\":1,\"cmd\":\"ping\"}\n")
        .unwrap();
    c.get_ref().shutdown(std::net::Shutdown::Write).unwrap();
    t.server.event(LISTEN, EventFlags::IN, &mut t.app);
    t.pump_until(|t| t.server.pending.iter().all(Option::is_none));
    t.pump();
    assert!(line(&mut c).contains("\"approved\""));
    assert!(line(&mut c).contains("\"id\":1,\"ok\":true"));
    assert!(closed(&mut c));
}

/// A waiting client that half-closes keeps its place and its prompt,
/// and gets the person's answer and then its own.
#[test]
fn a_client_that_half_closes_while_waiting_is_answered() {
    let mut t = setup("half-wait", false, Config::default());
    t.server.identify = slow_identify;
    let mut c = t.dial();
    t.server.event(LISTEN, EventFlags::IN, &mut t.app);
    t.pump_until(|t| t.server.clients.iter().flatten().count() == 1);
    assert!(line(&mut c).contains("\"waiting\""));
    c.get_mut()
        .write_all(b"{\"id\":1,\"cmd\":\"ping\"}\n")
        .unwrap();
    c.get_ref().shutdown(std::net::Shutdown::Write).unwrap();
    t.pump();
    assert!(t.app.prompting(), "still waiting");
    t.hardware(Key::Tab);
    t.hardware(Key::Enter);
    assert!(line(&mut c).contains("\"approved\""));
    assert!(line(&mut c).contains("\"id\":1,\"ok\":true"));
    assert!(closed(&mut c));
}

/// At most `MAX_WAITING` clients wait for approval, so the other
/// places stay free for approved programs.
#[test]
fn waiting_clients_are_capped() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/ok"));
    let mut t = setup("wait-cap", false, config);
    let mut waiting = Vec::new();
    for i in 0..MAX_WAITING {
        let mut c = t.connect(who(&format!("/opt/w{i}"), true));
        assert!(line(&mut c).contains("\"waiting\""));
        waiting.push(c);
    }
    let mut extra = t.connect(who("/opt/extra", true));
    assert!(line(&mut extra).contains("too many clients waiting"));
    for _ in MAX_WAITING..MAX_CLIENTS {
        let mut ok = t.connect(who("/opt/ok", true));
        assert!(line(&mut ok).contains("\"approved\""));
        waiting.push(ok);
    }
}

/// A waiting client whose prompt isn't up is refused after
/// `WAIT_DEADLINE`; the one being asked about waits for the person.
#[test]
fn a_client_waiting_behind_the_prompt_times_out() {
    let mut t = setup("wait-late", false, Config::default());
    let mut a = t.connect(who("/opt/first", true));
    let mut b = t.connect(who("/opt/second", true));
    line(&mut a);
    line(&mut b);
    assert!(t.server.clients[0].as_ref().unwrap().wait_until.is_none());
    assert!(t.server.clients[1].as_ref().unwrap().wait_until.is_some());
    // Bring the second one's deadline forward, past the prompt's own.
    t.server.clients[1].as_mut().unwrap().wait_until = Some(Instant::now());
    t.server.arm_at = None;
    t.server.reschedule();
    pause(1);
    t.pump();
    assert!(line(&mut b).contains("waited too long"));
    assert!(closed(&mut b));
    let tree = t.app.tree();
    assert!(tree.find("Allow first to control Stand-in?").is_some());
    assert!(silent(&mut a), "the first still waits");
}

/// An answer meant for one prompt never lands on the next: A is
/// answered, then hangs up in the same wake, before the answer is
/// taken, and B's prompt opens. B stays unanswered.
#[test]
fn a_stale_answer_never_approves_the_next_client() {
    let mut t = setup("stale-answer", false, Config::default());
    let a = t.connect(who("/opt/first", true));
    let mut b = t.connect(who("/opt/second", true));
    line(&mut b);
    t.arm();
    // A person allows A; the server hasn't taken the answer yet.
    for key in [Key::Tab, Key::Enter] {
        t.app.person(key);
    }
    assert!(!t.app.prompting());
    // A hangs up in the same wake: B's prompt opens.
    drop(a);
    t.server
        .event(1 << SERIAL | CLIENT_BASE, EventFlags::HUP, &mut t.app);
    assert!(t.app.prompting());
    t.server.tick(&mut t.app);
    t.pump();
    assert!(t.app.prompting(), "B is still asked about");
    assert!(!t.server.clients[1].as_ref().unwrap().approved);
    assert!(silent(&mut b), "B got no answer");
    assert!(
        !t.dir.join("automation.toml").exists(),
        "nothing remembered"
    );
}

/// A client that stops reading its answers is closed after
/// `WRITE_STALL` without progress. The deadline is set only while
/// answers are held up, so an idle client sets no timer.
#[test]
fn a_client_that_stops_reading_is_closed() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("stall", false, config);
    let mut c = t.connect(who("/opt/a", true));
    line(&mut c);
    t.send(&mut c, r#"{"id":1,"cmd":"ping"}"#);
    line(&mut c);
    assert!(t.server.clients[0].as_ref().unwrap().stall.is_none());
    assert_eq!(timer_left(&t), Duration::ZERO, "idle: no timer");
    // Screenshots it never reads fill the socket.
    t.send(&mut c, r#"{"cmd":"screenshot"}"#);
    let (at, _) = t.server.clients[0]
        .as_ref()
        .unwrap()
        .stall
        .expect("held up");
    assert!(at > Instant::now() + WRITE_STALL - Duration::from_secs(1));
    assert!(timer_left(&t) > Duration::ZERO);
    t.server.clients[0].as_mut().unwrap().stall = Some((Instant::now(), 0));
    t.server.clients[0].as_mut().unwrap().sent = 0;
    t.server.reschedule();
    pause(1);
    t.pump();
    assert!(t.server.clients[0].is_none(), "closed");
    assert!(log_of(&t).contains("stopped reading its answers"));
    assert_eq!(timer_left(&t), Duration::ZERO);
}

/// `ping` says what the app is and can be asked; `clock` only where it
/// may be set. Everything listed works.
#[test]
fn ping_lists_what_can_be_asked() {
    let ask = |headless: bool| {
        let mut config = Config::default();
        config.approved.push(approval("/opt/a"));
        config.preapproved.push("/opt/a".into());
        let mut t = setup(if headless { "ping-h" } else { "ping" }, headless, config);
        let mut c = t.connect(who("/opt/a", true));
        line(&mut c);
        t.send(&mut c, r#"{"id":1,"cmd":"ping"}"#);
        line(&mut c)
    };
    assert_eq!(
        ask(false),
        "{\"id\":1,\"ok\":true,\"version\":1,\"state\":\"approved\",\"app\":\"my-app\",\"app_version\":\"1.2.3\",\"caps\":[\"actions\",\"run\",\"tree\",\"screenshot\",\"input\",\"settle\",\"state\"],\"headless\":false}\n"
    );
    assert!(ask(true).contains("\"state\",\"clock\"],\"headless\":true"));
}

/// An action that isn't listed, or with an argument it doesn't take,
/// never reaches the app.
#[test]
fn only_listed_actions_run() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("resolve", false, config);
    let mut c = t.connect(who("/opt/a", true));
    line(&mut c);
    for (req, want) in [
        (r#"{"cmd":"run","action":"page.next"}"#, "\"ran\":true"),
        (
            r#"{"cmd":"run","action":"page.open","arg":7}"#,
            "\"ran\":true",
        ),
        (
            r#"{"cmd":"run","action":"page.open"}"#,
            "page.open needs an arg",
        ),
        (
            r#"{"cmd":"run","action":"page.next","arg":1}"#,
            "takes no arg",
        ),
        (r#"{"cmd":"run","action":"page.burn"}"#, "no action"),
    ] {
        t.send(&mut c, req);
        let answer = line(&mut c);
        assert!(answer.contains(want), "{req}: {answer}");
    }
    assert_eq!(t.app.pages, 7);
    t.send(&mut c, r#"{"cmd":"state"}"#);
    let state = line(&mut c);
    assert!(state.contains("\"schema\":\"stand-in.state/1\",\"state\":{\"pages\":7,"));
}

/// A screenshot never shows a password field, whatever the app drew
/// there.
#[test]
fn secrets_are_painted_over_in_a_screenshot() {
    let (mut t, mut c) = secret_setup("secret-shot");
    c.get_mut()
        .write_all(b"{\"cmd\":\"screenshot\"}\n")
        .unwrap();
    c.get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let reader = std::thread::spawn(move || {
        let header = line(&mut c);
        assert!(header.contains("\"bytes\":4096000"), "{header}");
        let mut px = vec![0; 4_096_000];
        c.read_exact(&mut px).unwrap();
        px
    });
    while !reader.is_finished() {
        t.pump();
        pause(1);
    }
    let px = reader.join().unwrap();
    let at = |x: usize, y: usize| &px[(y * StandIn::WIDTH + x) * 4..][..4];
    assert_eq!(at(0, 0), [0x30, 0x20, 0x10, 0xff]);
    assert_eq!(at(300, 120), [0xff, 0, 0, 0xff], "painted over");
}

/// An event collected for a client that has since left does nothing to
/// the one that took its place.
#[test]
fn a_late_event_never_reaches_the_next_client() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("late-event", false, config);
    let a = t.connect(who("/opt/a", true));
    let old = t.server.clients[0].as_ref().unwrap().token(0).u64();
    drop(a);
    t.pump();
    let mut b = t.connect(who("/opt/a", true));
    line(&mut b);
    t.server
        .event(old, EventFlags::HUP | EventFlags::ERR, &mut t.app);
    t.send(&mut b, r#"{"id":1,"cmd":"ping"}"#);
    assert!(line(&mut b).contains("\"id\":1,\"ok\":true"));
}

/// A drawing that isn't the size it says is an error, not a crash.
#[test]
fn a_drawing_of_the_wrong_size_is_refused() {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup("short-shot", false, config);
    t.app.short = true;
    let mut c = t.connect(who("/opt/a", true));
    line(&mut c);
    t.send(&mut c, r#"{"cmd":"screenshot"}"#);
    assert!(line(&mut c).contains("isn't the size it says"));
}

fn settle_setup(name: &str) -> (T, io::BufReader<UnixStream>) {
    let mut config = Config::default();
    config.approved.push(approval("/opt/a"));
    let mut t = setup(name, false, config);
    let mut c = t.connect(who("/opt/a", true));
    assert!(line(&mut c).contains("\"approved\""));
    (t, c)
}

/// An app that has settled answers `settle` at once, and the app's
/// default says it always has.
#[test]
fn settle_answers_at_once_when_settled() {
    let (mut t, mut c) = settle_setup("settle-now");
    t.send(&mut c, r#"{"id":1,"cmd":"settle"}"#);
    assert_eq!(
        line(&mut c),
        "{\"id\":1,\"ok\":true,\"settled\":true,\"waited_ms\":0}\n"
    );
    assert!(!t.server.settling());
    assert_eq!(timer_left(&t), Duration::ZERO, "no timer left set");

    struct Plain;
    impl Host for Plain {
        fn actions(&self) -> Vec<protocol::ActionInfo> {
            Vec::new()
        }
        fn run(&mut self, _: &'static str, _: Option<usize>) -> bool {
            false
        }
        fn input(&mut self, _: EventKind) -> Handled {
            Handled::App(None)
        }
        fn focus_is_secret(&mut self) -> bool {
            false
        }
        fn tree(&mut self) -> crate::tree::ScreenTree {
            crate::tree::ScreenTree { nodes: Vec::new() }
        }
        fn screenshot(&mut self) -> crate::host::Frame {
            unreachable!()
        }
        fn ask(&mut self, _: Prompt) -> PromptId {
            PromptId(1)
        }
        fn arm_prompt(&mut self) {}
        fn cancel_prompt(&mut self) {}
        fn prompting(&self) -> bool {
            false
        }
        fn take_answer(&mut self, _: PromptId) -> Option<Answer> {
            None
        }
        fn set_badge(&mut self, _: bool, _: bool) {}
    }
    assert!(Plain.settled());
}

/// While the app is busy, `settle` waits for a `tick` after which it has
/// settled, and requests sent after it wait too, so answers stay in order.
#[test]
fn settle_waits_for_the_app() {
    let (mut t, mut c) = settle_setup("settle-wait");
    t.app.busy = true;
    t.send(&mut c, r#"{"id":1,"cmd":"settle"}"#);
    t.send(&mut c, r#"{"id":2,"cmd":"run","action":"page.next"}"#);
    assert!(silent(&mut c), "nothing until the app settles");
    assert!(t.server.settling());
    assert_eq!(t.app.pages, 0, "the request after it waits too");
    assert!(timer_left(&t) > Duration::ZERO, "its time limit is set");

    t.app.busy = false;
    t.pump();
    let settled = line(&mut c);
    assert!(
        settled.starts_with("{\"id\":1,\"ok\":true,\"settled\":true,\"waited_ms\":"),
        "{settled}"
    );
    assert_eq!(line(&mut c), "{\"id\":2,\"ok\":true,\"ran\":true}\n");
    assert_eq!(t.app.pages, 1);
    assert!(!t.server.settling());
    assert_eq!(timer_left(&t), Duration::ZERO, "no timer left set");
}

/// An app that doesn't settle in time gets `settled: false`, and the
/// client goes on.
#[test]
fn settle_gives_up_at_its_time_limit() {
    let (mut t, mut c) = settle_setup("settle-late");
    t.app.busy = true;
    t.send(&mut c, r#"{"id":1,"cmd":"settle","timeout_ms":20}"#);
    t.send(&mut c, r#"{"id":2,"cmd":"ping"}"#);
    assert!(silent(&mut c));
    pause(30);
    t.pump();
    let late = line(&mut c);
    assert!(
        late.starts_with("{\"id\":1,\"ok\":true,\"settled\":false,\"waited_ms\":"),
        "{late}"
    );
    assert!(line(&mut c).starts_with("{\"id\":2,\"ok\":true,\"version\":1"));
    assert!(!t.server.settling());
    assert_eq!(timer_left(&t), Duration::ZERO, "no timer left set");
}

/// A client that stops writing after `settle` still gets its answer, and
/// the answers to what it sent after.
#[test]
fn settle_is_answered_after_a_half_close() {
    let (mut t, mut c) = settle_setup("settle-eof");
    t.app.busy = true;
    c.get_mut()
        .write_all(b"{\"id\":1,\"cmd\":\"settle\"}\n{\"id\":2,\"cmd\":\"ping\"}\n")
        .unwrap();
    c.get_mut().shutdown(std::net::Shutdown::Write).unwrap();
    t.pump();
    assert!(t.server.settling());
    assert!(t.server.clients[0].is_some(), "still connected");
    t.app.busy = false;
    t.pump();
    assert!(line(&mut c).contains("\"settled\":true"));
    assert!(line(&mut c).starts_with("{\"id\":2,\"ok\":true"));
    assert!(t.server.clients[0].is_none(), "then closed");
}

/// A client that hangs up while its `settle` waits is dropped at once,
/// with its deadline: the loop goes idle and no timer is left set.
#[test]
fn settle_ends_when_its_client_hangs_up() {
    let (mut t, mut c) = settle_setup("settle-hup");
    t.app.busy = true;
    t.send(&mut c, r#"{"id":1,"cmd":"settle","timeout_ms":60000}"#);
    assert!(t.server.settling());
    drop(c);
    t.pump();
    assert!(t.server.clients[0].is_none(), "dropped");
    assert!(!t.server.settling());
    assert_eq!(timer_left(&t), Duration::ZERO, "no timer left set");
}
