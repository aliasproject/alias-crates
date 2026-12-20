//! A whole test session: an app in a headless Weston, with a scratch home
//! and runtime folder, driven through its control socket by a pre-approved
//! client. The app is this same test binary, run again as `the_app`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use alias_automation::json::Value;
use alias_automation::server::{Options, Server};
use alias_automation::testing::StandIn;
use alias_automation::testing::session::{Client, Session, have_weston, in_clean_env, me};

/// Set for `the_app`: its scratch config, or nothing for a normal run.
const CONFIG: &str = "STAND_IN_CONFIG";

/// The names of the compositor's globals, over a Wayland connection made
/// by hand: the session really has a display an app can use.
fn globals() -> String {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let display = std::env::var_os("WAYLAND_DISPLAY").unwrap();
    let mut s = UnixStream::connect(dir.join(display)).expect("the compositor");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    // wl_display (1): get_registry (opcode 1) as object 2, then sync
    // (opcode 0) as object 3, whose answer comes after every global.
    let mut out = Vec::new();
    for word in [1u32, (12 << 16) | 1, 2, 1, 12 << 16, 3] {
        out.extend(word.to_ne_bytes());
    }
    s.write_all(&out).unwrap();
    let mut all = Vec::new();
    loop {
        let mut head = [0u8; 8];
        s.read_exact(&mut head).expect("a Wayland event");
        let word = |i: usize| u32::from_ne_bytes(head[i..i + 4].try_into().unwrap());
        let mut body = vec![0; (word(4) >> 16) as usize - 8];
        s.read_exact(&mut body).unwrap();
        if word(0) == 3 {
            return String::from_utf8_lossy(&all).into_owned();
        }
        all.extend(body);
    }
}

/// The app, when a session runs this binary as one. Run as a test like
/// the others, it has nothing to do.
#[test]
fn the_app() {
    use rustix::event::{PollFd, PollFlags, poll};
    let Some(config) = std::env::var_os(CONFIG) else {
        return;
    };
    assert!(globals().contains("wl_compositor"));
    if !config.is_empty() {
        alias_automation::clock::fix_from_env().unwrap();
    }
    let opts = Options {
        app: "my-app",
        title: "My App",
        version: "1.2.3",
        headless: !config.is_empty(),
        config: (!config.is_empty()).then(|| config.into()),
        prompt_arming: Duration::from_millis(500),
    };
    let mut server = Server::start(&opts).unwrap().expect("automation is on");
    let mut app = StandIn::default();
    // Until the session kills it.
    while !server.stopped() {
        let fd = PollFd::from_borrowed_fd(server.fd(), PollFlags::IN);
        poll(&mut [fd], None).unwrap();
        server.ready(&mut app);
    }
}

fn start(s: &mut Session, approved: &[&str]) -> u32 {
    let config = s.preapprove(approved);
    launch(s, config.to_str().unwrap())
}

fn launch(s: &mut Session, config: &str) -> u32 {
    let mut app = Command::new(me());
    app.args(["--exact", "the_app", "--nocapture"]);
    s.start(
        app,
        &[(CONFIG, config), ("ALIAS_FAKE_NOW", "2026-12-08T18:50:00Z")],
    )
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

#[test]
fn a_preapproved_client_drives_the_app() {
    if !in_clean_env("a_preapproved_client_drives_the_app") || !have_weston() {
        return;
    }
    let mut s = Session::new("my-app", "drive");
    s.weston(1280, 800);
    let pid = start(&mut s, &[&me()]);
    let mut c: Client = s.connect(pid);
    assert_eq!(text(&c.line(), "state"), "approved");

    let ping = c.ok(r#"{"cmd":"ping"}"#);
    assert_eq!(text(&ping, "app"), "my-app");
    assert_eq!(ping.get("headless"), Some(&Value::Bool(true)));

    // As a person would: into the field by Tab, then type.
    c.ok(r#"{"cmd":"key","key":"Tab"}"#);
    c.ok(r#"{"cmd":"text","text":"Hi there"}"#);
    let nodes = c.tree();
    let field = nodes.iter().find(|n| text(n, "label") == "Field").unwrap();
    assert_eq!(text(field, "value"), "Hi there");

    c.ok(r#"{"cmd":"run","action":"page.next"}"#);
    c.ok(r#"{"cmd":"clock","advance_ms":60000}"#);
    let answer = c.ok(r#"{"cmd":"state"}"#);
    let state = answer.get("state").unwrap();
    assert_eq!(state.get("pages").and_then(Value::as_index), Some(1));
    assert_eq!(text(state, "now"), "2026-12-08T18:51:00Z");

    let (_, png) = c.screenshot("png");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(s.log().contains("\"message\":\"ran page.next\""));
}

#[test]
fn a_client_that_isnt_preapproved_is_refused() {
    if !in_clean_env("a_client_that_isnt_preapproved_is_refused") || !have_weston() {
        return;
    }
    let mut s = Session::new("my-app", "refuse");
    s.weston(1280, 800);
    let pid = start(&mut s, &["/opt/harness"]);
    let answer = s.connect(pid).line();
    assert_eq!(text(&answer, "state"), "refused");
    assert!(text(&answer, "reason").contains("not pre-approved"));
}

/// A normal run, as on a desktop: a program a person allowed before, known
/// by its path, device and inode as really read from the connection, is
/// let in. The same path with another inode is a new program: it's asked
/// about, and gets nothing until then.
#[test]
fn a_normal_run_knows_an_approved_program() {
    use alias_automation::config::{Approval, FileId, entry};
    use std::os::unix::fs::MetadataExt;
    if !in_clean_env("a_normal_run_knows_an_approved_program") || !have_weston() {
        return;
    }
    let file = std::fs::metadata(me()).unwrap();
    for (name, inode, want) in [
        ("known", file.ino(), "approved"),
        ("other", file.ino() + 1, "waiting"),
    ] {
        let program = FileId {
            path: me(),
            device: file.dev(),
            inode,
        };
        let script = None;
        let approved = entry(&Approval { program, script }, "2026-12-08T18:50:00Z").unwrap();
        let mut s = Session::new("my-app", name);
        let config = s.config_dir().join("automation.toml");
        std::fs::write(config, format!("enabled = true\n{approved}")).unwrap();
        s.weston(1280, 800);
        let pid = launch(&mut s, "");
        assert_eq!(text(&s.connect(pid).line(), "state"), want, "{name}");
    }
}
