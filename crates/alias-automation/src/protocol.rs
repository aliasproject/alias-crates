//! The control protocol's messages (`automation.md`): one JSON object
//! per line each way. A screenshot's answer is a JSON line followed by the
//! image's bytes, whose count the line gives.
//!
//! Everything here is platform-neutral: the server reads lines off its
//! socket, hands them to `parse`, and writes back what the encoders make.

use crate::input::{Button, EventKind, Key, Mods};
use crate::json::{self, Value};
use crate::tree::{Role, ScreenTree};

/// The protocol's version, sent in every state message.
pub const VERSION: u32 = 1;

/// The longest request line, newline included. Longer ones are refused
/// and the client is disconnected.
pub const MAX_LINE: usize = 64 * 1024;

/// The most characters one `text` request may type.
pub const MAX_TEXT: usize = 4096;

/// Pointer positions further out than this are refused: they're logical
/// pixels from the window's top left.
const MAX_COORD: f64 = 1_000_000.0;

/// What a screenshot is sent as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    /// Raw RGBA, 8 bits a channel, rows packed, top row first.
    Rgba,
    /// A PNG (RGBA, uncompressed deflate): opens anywhere, as large as raw.
    Png,
}

impl ImageFormat {
    pub fn name(self) -> &'static str {
        match self {
            ImageFormat::Rgba => "rgba",
            ImageFormat::Png => "png",
        }
    }
}

/// One request.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// The protocol version and this client's state.
    Ping,
    /// Every action's name and whether it's available.
    Actions,
    /// Runs an action by name, with its argument if it takes one
    /// (`resolve` checks both against the app's list).
    Run {
        action: String,
        arg: Option<usize>,
    },
    /// What the app is doing, in short (`app_state`).
    State,
    /// Stops the wall clock: a headless run only.
    Clock(Clock),
    /// Answers once the app has settled (`Host::settled`), or once this
    /// many milliseconds have passed.
    Settle {
        timeout_ms: u64,
    },
    /// The screen tree.
    Tree,
    Screenshot(ImageFormat),
    /// Input, as a person's would arrive: one gesture (a click is a move,
    /// a press and a release; text is a key press per character).
    Input(Input),
}

/// Where a test stops the wall clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// Seconds since 1970, UTC.
    Set(u64),
    /// Milliseconds later than it is now.
    Advance(u64),
}

/// The furthest one `clock` request moves the time on: ten years.
const MAX_ADVANCE_MS: u64 = 10 * 366 * 86_400_000;

/// How long `settle` waits when it isn't told, and the most it may be told.
pub const SETTLE_DEFAULT_MS: u64 = 5_000;
pub const SETTLE_MAX_MS: u64 = 60_000;

/// A gesture, and how the log describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub events: Vec<EventKind>,
    pub what: Gesture,
}

/// What the log says a gesture was. Text keeps its characters only until
/// the log decides whether they may be written (never for a password
/// field, `log::Entry`).
#[derive(Clone, Debug, PartialEq)]
pub enum Gesture {
    Move,
    Press,
    Release,
    Click,
    Scroll,
    Leave,
    Key(String),
    Text(String),
}

/// A request line: the client's `id` (echoed in the answer) and the
/// request, or why it was refused.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub id: Option<u64>,
    pub request: Result<Request, String>,
}

/// Parses one request line (without its newline).
pub fn parse(line: &str) -> Parsed {
    let value = match json::parse(line) {
        Ok(v) => v,
        Err(e) => {
            return Parsed {
                id: None,
                request: Err(format!("not JSON: {e}")),
            };
        }
    };
    let id = value.get("id").and_then(Value::as_index);
    let request = if !matches!(value, Value::Obj(_)) {
        Err("a request is a JSON object".into())
    } else if value.get("id").is_some() && id.is_none() {
        Err("id must be a whole number".into())
    } else {
        request(&value)
    };
    Parsed { id, request }
}

fn request(v: &Value) -> Result<Request, String> {
    let cmd = v.get("cmd").and_then(Value::as_str).ok_or("no \"cmd\"")?;
    let allowed: &[&str] = match cmd {
        "ping" | "actions" | "state" | "tree" | "leave" => &[],
        "clock" => &["set", "advance_ms"],
        "settle" => &["timeout_ms"],
        "run" => &["action", "arg"],
        "screenshot" => &["format"],
        "move" => &["x", "y"],
        "press" | "click" => &["x", "y", "button", "count"],
        "release" => &["x", "y", "button"],
        "scroll" => &["x", "y", "dy"],
        "key" => &["key", "mods"],
        "text" => &["text"],
        other => return Err(format!("unknown cmd {other:?}")),
    };
    if let Value::Obj(members) = v {
        for (k, _) in members {
            if k != "cmd" && k != "id" && !allowed.contains(&k.as_str()) {
                return Err(format!("{cmd} takes no {k:?}"));
            }
        }
    }
    let input = |events: Vec<EventKind>, what: Gesture| Ok(Request::Input(Input { events, what }));
    match cmd {
        "ping" => Ok(Request::Ping),
        "actions" => Ok(Request::Actions),
        "state" => Ok(Request::State),
        "clock" => match (v.get("set"), v.get("advance_ms")) {
            (Some(t), None) => t
                .as_str()
                .and_then(crate::log::time)
                .map(|t| Request::Clock(Clock::Set(t)))
                .ok_or_else(|| "set is a time like \"2026-12-08T18:50:00Z\"".into()),
            (None, Some(ms)) => ms
                .as_index()
                .filter(|ms| *ms <= MAX_ADVANCE_MS)
                .map(|ms| Request::Clock(Clock::Advance(ms)))
                .ok_or_else(|| "advance_ms is a whole number, at most ten years".into()),
            _ => Err("clock needs \"set\" or \"advance_ms\"".into()),
        },
        "settle" => match v.get("timeout_ms") {
            None => Ok(Request::Settle {
                timeout_ms: SETTLE_DEFAULT_MS,
            }),
            Some(ms) => ms
                .as_index()
                .filter(|ms| *ms <= SETTLE_MAX_MS)
                .map(|timeout_ms| Request::Settle { timeout_ms })
                .ok_or_else(|| format!("timeout_ms is a whole number, at most {SETTLE_MAX_MS}")),
        },
        "tree" => Ok(Request::Tree),
        "run" => {
            let name = v
                .get("action")
                .and_then(Value::as_str)
                .ok_or("run needs \"action\"")?;
            let arg = match v.get("arg") {
                None | Some(Value::Null) => None,
                Some(a) => Some(a.as_index().ok_or("arg must be a whole number")? as usize),
            };
            Ok(Request::Run {
                action: name.into(),
                arg,
            })
        }
        "screenshot" => match v.get("format").map(|f| f.as_str()) {
            None | Some(Some("rgba")) => Ok(Request::Screenshot(ImageFormat::Rgba)),
            Some(Some("png")) => Ok(Request::Screenshot(ImageFormat::Png)),
            _ => Err("format is \"rgba\" or \"png\"".into()),
        },
        "move" => {
            let (x, y) = point(v)?;
            input(vec![EventKind::PointerMotion { x, y }], Gesture::Move)
        }
        "press" | "release" | "click" => {
            let (x, y) = point(v)?;
            let button = match v.get("button").map(|b| b.as_str()) {
                None | Some(Some("left")) => Button::Left,
                Some(Some("right" | "middle")) => Button::Other,
                _ => return Err("button is \"left\", \"right\" or \"middle\"".into()),
            };
            // A double or triple click: the presses a person's would
            // make, each counting the clicks so far.
            let count = match v.get("count") {
                None => 1,
                Some(c) => match c.as_index() {
                    Some(n @ 1..=3) => n as u8,
                    _ => return Err("count is 1, 2 or 3".into()),
                },
            };
            let press = |clicks| EventKind::PointerPress {
                x,
                y,
                button,
                clicks,
            };
            let release = EventKind::PointerRelease { x, y, button };
            match cmd {
                "press" => input(vec![press(count)], Gesture::Press),
                "release" => input(vec![release], Gesture::Release),
                _ => {
                    let mut events = vec![EventKind::PointerMotion { x, y }];
                    for clicks in 1..=count {
                        events.extend([press(clicks), release]);
                    }
                    input(events, Gesture::Click)
                }
            }
        }
        "scroll" => {
            let (x, y) = point(v)?;
            let dy = coord(v, "dy")?;
            input(vec![EventKind::Scroll { x, y, dy }], Gesture::Scroll)
        }
        "leave" => input(vec![EventKind::PointerLeave], Gesture::Leave),
        "key" => {
            let name = v
                .get("key")
                .and_then(Value::as_str)
                .ok_or("key needs \"key\"")?;
            let key = key_named(name).ok_or_else(|| format!("no key {name:?}"))?;
            let mut mods = Mods::NONE;
            if let Some(m) = v.get("mods") {
                for m in m.as_arr().ok_or("mods is a list")? {
                    match m.as_str() {
                        Some("ctrl") => mods.ctrl = true,
                        Some("shift") => mods.shift = true,
                        Some("alt") => mods.alt = true,
                        Some("logo") => mods.logo = true,
                        _ => return Err("mods are \"ctrl\", \"shift\", \"alt\", \"logo\"".into()),
                    }
                }
            }
            input(
                vec![EventKind::KeyPress { key, mods }],
                Gesture::Key(key_label(name, mods)),
            )
        }
        "text" => {
            let text = v
                .get("text")
                .and_then(Value::as_str)
                .ok_or("text needs \"text\"")?;
            if text.chars().count() > MAX_TEXT {
                return Err(format!("text is over {MAX_TEXT} characters"));
            }
            let events = text.chars().filter_map(text_key).collect();
            input(events, Gesture::Text(text.into()))
        }
        _ => unreachable!("checked above"),
    }
}

fn coord(v: &Value, k: &str) -> Result<f32, String> {
    let n = v
        .get(k)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("needs a number \"{k}\""))?;
    if n.abs() > MAX_COORD {
        return Err(format!("{k} is out of range"));
    }
    Ok(n as f32)
}

fn point(v: &Value) -> Result<(f32, f32), String> {
    Ok((coord(v, "x")?, coord(v, "y")?))
}

/// The core key a name means: the named keys, or one character.
fn key_named(name: &str) -> Option<Key> {
    Some(match name {
        "Tab" => Key::Tab,
        "Up" => Key::Up,
        "Down" => Key::Down,
        "Left" => Key::Left,
        "Right" => Key::Right,
        "Home" => Key::Home,
        "End" => Key::End,
        "Enter" => Key::Enter,
        "Space" => Key::Space,
        "Escape" => Key::Escape,
        "Backspace" => Key::Backspace,
        "Delete" => Key::Delete,
        _ => {
            let mut chars = name.chars();
            let c = chars.next()?;
            if chars.next().is_some() || c.is_control() {
                return None;
            }
            // " " is the space bar, as typed text has it (`text_key`).
            if c == ' ' {
                return Some(Key::Space);
            }
            Key::Char(c.to_lowercase().next().unwrap_or(c))
        }
    })
}

fn key_label(name: &str, mods: Mods) -> String {
    let mut s = String::new();
    for (on, m) in [
        (mods.ctrl, "Ctrl+"),
        (mods.alt, "Alt+"),
        (mods.shift, "Shift+"),
        (mods.logo, "Logo+"),
    ] {
        if on {
            s.push_str(m);
        }
    }
    s.push_str(name);
    s
}

/// The characters of `text` that type something, one per event a text
/// request makes, in order.
pub fn typed(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|&c| text_key(c).is_some())
}

/// The key press a typed character makes, as a layout would: capitals are
/// Shift and the letter. Control characters other than newline and tab
/// type nothing.
fn text_key(c: char) -> Option<EventKind> {
    let (key, shift) = match c {
        '\n' => (Key::Enter, false),
        '\t' => (Key::Tab, false),
        ' ' => (Key::Space, false),
        c if c.is_control() => return None,
        c if c.is_uppercase() => (Key::Char(c.to_lowercase().next().unwrap_or(c)), true),
        c => (Key::Char(c), false),
    };
    Some(EventKind::KeyPress {
        key,
        mods: Mods {
            shift,
            ..Mods::NONE
        },
    })
}

fn open(id: Option<u64>, ok: bool) -> String {
    let mut s = String::from("{");
    if let Some(id) = id {
        s.push_str(&format!("\"id\":{id},"));
    }
    s.push_str(if ok { "\"ok\":true" } else { "\"ok\":false" });
    s
}

/// `{"id":…,"ok":false,"error":…}`.
pub fn error(id: Option<u64>, why: &str) -> String {
    let mut s = open(id, false);
    s.push_str(",\"error\":");
    json::write_str(&mut s, why);
    s.push_str("}\n");
    s
}

/// The answer to `settle`: whether the app settled, and after how long.
pub fn settled(id: Option<u64>, settled: bool, waited_ms: u64) -> String {
    ok(
        id,
        &format!("\"settled\":{settled},\"waited_ms\":{waited_ms}"),
    )
}

/// `{"id":…,"ok":true}` with `extra` members (`"k":v,…`, or empty).
pub fn ok(id: Option<u64>, extra: &str) -> String {
    let mut s = open(id, true);
    if !extra.is_empty() {
        s.push(',');
        s.push_str(extra);
    }
    s.push_str("}\n");
    s
}

/// A client's state, sent unasked when it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The prompt is up (or queued); nothing else is answered until it is.
    Waiting,
    Approved,
    /// A person said no. The connection closes.
    Denied,
    /// Refused without asking (a relay, too many clients, unknown program
    /// in a headless run…). The connection closes.
    Refused,
}

/// `{"state":…,"version":1,…}`, with `reason` for a refusal.
pub fn state(state: State, reason: Option<&str>) -> String {
    let name = match state {
        State::Waiting => "waiting",
        State::Approved => "approved",
        State::Denied => "denied",
        State::Refused => "refused",
    };
    let mut s = format!("{{\"state\":\"{name}\",\"version\":{VERSION}");
    if let Some(r) = reason {
        s.push_str(",\"reason\":");
        json::write_str(&mut s, r);
    }
    s.push_str("}\n");
    s
}

/// One of the app's named actions, as `actions` lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionInfo {
    pub name: &'static str,
    /// Whether it needs an argument (a whole number).
    pub takes_arg: bool,
    /// Whether it works yet; `run` answers `"ran":false` if not.
    pub available: bool,
}

/// The action a `run` request names, or why there's none.
pub fn resolve(
    actions: &[ActionInfo],
    name: &str,
    arg: Option<usize>,
) -> Result<&'static str, String> {
    match (actions.iter().find(|a| a.name == name), arg) {
        (None, _) => Err(format!("no action {name:?}")),
        (Some(a), Some(_)) if !a.takes_arg => Err(format!("{name} takes no arg")),
        (Some(a), None) if a.takes_arg => Err(format!("{name} needs an arg")),
        (Some(a), _) => Ok(a.name),
    }
}

/// The answer to `actions`.
pub fn actions(id: Option<u64>, actions: &[ActionInfo]) -> String {
    let mut s = String::from("\"actions\":[");
    for (i, a) in actions.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"name\":");
        json::write_str(&mut s, a.name);
        s.push_str(&format!(
            ",\"arg\":{},\"available\":{}}}",
            a.takes_arg, a.available
        ));
    }
    s.push(']');
    ok(id, &s)
}

/// The answer to `ping`: the protocol, the app, and what it can be asked
/// (`caps`). A client sends only what's listed, so a request an older app
/// doesn't know is never sent to it.
pub fn ping(
    id: Option<u64>,
    app: &str,
    app_version: &str,
    caps: &[&str],
    headless: bool,
) -> String {
    let mut s = format!("\"version\":{VERSION},\"state\":\"approved\",\"app\":");
    json::write_str(&mut s, app);
    s.push_str(",\"app_version\":");
    json::write_str(&mut s, app_version);
    s.push_str(",\"caps\":[");
    for (i, c) in caps.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        json::write_str(&mut s, c);
    }
    s.push_str(&format!("],\"headless\":{headless}"));
    ok(id, &s)
}

/// The answer to `state`: the app's own description of what it's doing,
/// under the name of its schema, so a script can wait for something
/// without reading the whole tree.
pub fn app_state(id: Option<u64>, schema: &str, state: &Value) -> String {
    let mut s = String::from("\"schema\":");
    json::write_str(&mut s, schema);
    s.push_str(",\"state\":");
    json::write(&mut s, state);
    ok(id, &s)
}

fn role_name(r: Role) -> &'static str {
    match r {
        Role::Window => "window",
        Role::Navigation => "navigation",
        Role::Main => "main",
        Role::Heading => "heading",
        Role::Text => "text",
        Role::Button => "button",
        Role::List => "list",
        Role::ListItem => "listitem",
        Role::Dialog => "dialog",
        Role::Status => "status",
        Role::TextField => "textfield",
        Role::PasswordField => "password",
        Role::CheckBox => "checkbox",
        Role::RemoteDesktop => "remotedesktop",
    }
}

/// The answer to `tree`. Secret nodes are blanked first
/// (`ScreenTree::redacted`), so a password never reaches the wire.
pub fn tree(id: Option<u64>, tree: &ScreenTree) -> String {
    let tree = tree.redacted();
    let mut s = String::from("\"nodes\":[");
    for (i, n) in tree.nodes.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{{\"role\":\"{}\",\"label\":", role_name(n.role)));
        json::write_str(&mut s, &n.label);
        s.push_str(",\"bounds\":[");
        for (j, v) in [n.bounds.x, n.bounds.y, n.bounds.w, n.bounds.h]
            .into_iter()
            .enumerate()
        {
            if j > 0 {
                s.push(',');
            }
            json::write_num(&mut s, v);
        }
        s.push_str(&format!(
            "],\"visible\":{},\"focusable\":{},\"focused\":{},\"current\":{},\"enabled\":{},\"hardware_only\":{},\"secret\":{}",
            n.visible, n.focusable, n.focused, n.current, n.enabled, n.hardware_only, n.secret
        ));
        if let Some((name, arg)) = n.action {
            s.push_str(",\"action\":");
            json::write_str(&mut s, name);
            if let Some(a) = arg {
                s.push_str(&format!(",\"arg\":{a}"));
            }
        }
        if let Some(v) = &n.value {
            s.push_str(",\"value\":");
            json::write_str(&mut s, v);
        }
        if let Some(c) = n.caret {
            s.push_str(&format!(",\"caret\":{c}"));
        }
        if let Some((a, b)) = n.selection {
            s.push_str(&format!(",\"selection\":[{a},{b}]"));
        }
        if let Some(c) = n.checked {
            s.push_str(&format!(",\"checked\":{c}"));
        }
        if let Some(p) = n.parent {
            s.push_str(&format!(",\"parent\":{p}"));
        }
        s.push('}');
    }
    s.push(']');
    ok(id, &s)
}

/// The line before a screenshot's bytes.
pub fn screenshot_header(
    id: Option<u64>,
    format: ImageFormat,
    width: usize,
    height: usize,
    scale: f32,
    bytes: usize,
) -> String {
    let mut extra = format!(
        "\"format\":\"{}\",\"width\":{width},\"height\":{height},\"scale\":",
        format.name()
    );
    json::write_num(&mut extra, scale);
    extra.push_str(&format!(",\"bytes\":{bytes}"));
    ok(id, &extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIONS: &[ActionInfo] = &[
        ActionInfo {
            name: "home.show",
            takes_arg: false,
            available: true,
        },
        ActionInfo {
            name: "host.open",
            takes_arg: true,
            available: false,
        },
    ];

    #[test]
    fn runs_only_a_listed_action_with_the_arg_it_takes() {
        assert_eq!(resolve(ACTIONS, "home.show", None), Ok("home.show"));
        assert_eq!(resolve(ACTIONS, "host.open", Some(1)), Ok("host.open"));
        for (name, arg, why) in [
            ("nope", None, "no action \"nope\""),
            ("nope", Some(1), "no action \"nope\""),
            ("home.show", Some(1), "home.show takes no arg"),
            ("host.open", None, "host.open needs an arg"),
        ] {
            assert_eq!(resolve(ACTIONS, name, arg), Err(why.into()));
        }
    }

    fn req(line: &str) -> Result<Request, String> {
        parse(line).request
    }

    #[test]
    fn parses_every_request() {
        assert_eq!(req(r#"{"cmd":"ping"}"#), Ok(Request::Ping));
        assert_eq!(req(r#"{"cmd":"actions"}"#), Ok(Request::Actions));
        assert_eq!(req(r#"{"cmd":"tree"}"#), Ok(Request::Tree));
        assert_eq!(
            req(r#"{"cmd":"settle"}"#),
            Ok(Request::Settle {
                timeout_ms: SETTLE_DEFAULT_MS
            })
        );
        assert_eq!(
            req(r#"{"cmd":"settle","timeout_ms":0}"#),
            Ok(Request::Settle { timeout_ms: 0 })
        );
        for bad in [
            r#"{"cmd":"settle","timeout_ms":60001}"#,
            r#"{"cmd":"settle","timeout_ms":-1}"#,
            r#"{"cmd":"settle","timeout_ms":1.5}"#,
            r#"{"cmd":"settle","timeout_ms":null}"#,
        ] {
            assert!(req(bad).is_err(), "{bad}");
        }
        assert_eq!(req(r#"{"cmd":"state"}"#), Ok(Request::State));
        assert_eq!(
            req(r#"{"cmd":"clock","set":"1970-01-01T00:01:00Z"}"#),
            Ok(Request::Clock(Clock::Set(60)))
        );
        assert!(req(r#"{"cmd":"clock"}"#).is_err());
        assert_eq!(
            req(r#"{"cmd":"clock","advance_ms":1500}"#),
            Ok(Request::Clock(Clock::Advance(1500)))
        );
        for bad in [
            r#"{"cmd":"clock","set":60}"#,
            r#"{"cmd":"clock","advance_ms":-1}"#,
            r#"{"cmd":"clock","advance_ms":9000000000000000}"#,
            r#"{"cmd":"clock","set":"1970-01-01T00:01:00Z","advance_ms":1}"#,
        ] {
            assert!(req(bad).is_err(), "{bad}");
        }
        assert_eq!(
            req(r#"{"cmd":"run","action":"host.open","arg":2}"#),
            Ok(Request::Run {
                action: "host.open".into(),
                arg: Some(2)
            })
        );
        assert_eq!(
            req(r#"{"cmd":"run","action":"host.add"}"#),
            Ok(Request::Run {
                action: "host.add".into(),
                arg: None
            })
        );
        assert_eq!(
            req(r#"{"cmd":"screenshot","format":"png"}"#),
            Ok(Request::Screenshot(ImageFormat::Png))
        );
        assert_eq!(
            req(r#"{"cmd":"screenshot"}"#),
            Ok(Request::Screenshot(ImageFormat::Rgba))
        );
        let Ok(Request::Input(click)) = req(r#"{"cmd":"click","x":10,"y":20.5}"#) else {
            panic!()
        };
        assert_eq!(click.events.len(), 3);
        assert_eq!(click.what, Gesture::Click);
        // A triple click: three presses, counting.
        let Ok(Request::Input(triple)) = req(r#"{"cmd":"click","x":1,"y":2,"count":3}"#) else {
            panic!()
        };
        let counts: Vec<u8> = triple
            .events
            .iter()
            .filter_map(|e| match e {
                EventKind::PointerPress { clicks, .. } => Some(*clicks),
                _ => None,
            })
            .collect();
        assert_eq!((triple.events.len(), counts), (7, vec![1, 2, 3]));
        let Ok(Request::Input(p)) = req(r#"{"cmd":"press","x":1,"y":2,"count":2}"#) else {
            panic!()
        };
        assert!(matches!(
            p.events[..],
            [EventKind::PointerPress { clicks: 2, .. }]
        ));
        assert!(matches!(
            req(r#"{"cmd":"key","key":"Delete","mods":["ctrl"]}"#),
            Ok(Request::Input(Input { ref events, .. })) if events[..] == [EventKind::KeyPress {
                key: Key::Delete,
                mods: Mods::CTRL,
            }]
        ));
        let Ok(Request::Input(k)) = req(r#"{"cmd":"key","key":"B","mods":["ctrl"]}"#) else {
            panic!()
        };
        assert_eq!(
            k.events,
            vec![EventKind::KeyPress {
                key: Key::Char('b'),
                mods: Mods::CTRL
            }]
        );
        assert_eq!(k.what, Gesture::Key("Ctrl+B".into()));
        let Ok(Request::Input(t)) = req(r#"{"cmd":"text","text":"aB \n"}"#) else {
            panic!()
        };
        assert_eq!(t.events.len(), 4);
        assert_eq!(
            t.events[1],
            EventKind::KeyPress {
                key: Key::Char('b'),
                mods: Mods::SHIFT
            }
        );
        assert!(matches!(
            req(r#"{"cmd":"scroll","x":1,"y":2,"dy":30}"#),
            Ok(Request::Input(_))
        ));
    }

    /// A key named by the one character " " is the space bar, as a space
    /// in typed text is.
    #[test]
    fn a_space_key_is_the_space_bar() {
        assert_eq!(key_named(" "), Some(Key::Space));
        assert_eq!(key_named("Space"), Some(Key::Space));
        assert_eq!(key_named("A"), Some(Key::Char('a')));
        assert!(matches!(
            text_key(' '),
            Some(EventKind::KeyPress {
                key: Key::Space,
                ..
            })
        ));
    }

    #[test]
    fn echoes_the_id() {
        assert_eq!(parse(r#"{"id":7,"cmd":"ping"}"#).id, Some(7));
        let p = parse(r#"{"id":"x","cmd":"ping"}"#);
        assert!(p.request.is_err());
    }

    #[test]
    fn refuses_bad_requests() {
        for bad in [
            "[]",
            "{}",
            r#"{"cmd":"nope"}"#,
            r#"{"cmd":"run","action":"host.open","arg":-1}"#,
            r#"{"cmd":"click","x":1}"#,
            r#"{"cmd":"click","x":1e9,"y":1}"#,
            r#"{"cmd":"click","x":1,"y":1,"count":4}"#,
            r#"{"cmd":"click","x":1,"y":1,"count":0}"#,
            r#"{"cmd":"release","x":1,"y":1,"count":2}"#,
            r#"{"cmd":"key","key":"Hyper"}"#,
            r#"{"cmd":"key","key":"a","mods":["super"]}"#,
            r#"{"cmd":"screenshot","format":"jpeg"}"#,
            r#"{"cmd":"ping","extra":1}"#,
        ] {
            assert!(req(bad).is_err(), "{bad} was taken");
        }
        let long = format!(r#"{{"cmd":"text","text":"{}"}}"#, "a".repeat(MAX_TEXT + 1));
        assert!(req(&long).is_err());
    }

    #[test]
    fn answers_are_one_json_line() {
        for line in [
            error(Some(1), "no \"thing\"\n"),
            ok(None, ""),
            ok(Some(2), "\"ran\":true"),
            state(State::Refused, Some("relay")),
            actions(Some(3), ACTIONS),
            screenshot_header(None, ImageFormat::Rgba, 2, 1, 1.5, 8),
        ] {
            assert!(line.ends_with('\n'));
            assert_eq!(line.matches('\n').count(), 1, "{line}");
            json::parse(line.trim_end()).unwrap();
        }
        let a = json::parse(actions(None, ACTIONS).trim_end()).unwrap();
        let list = a.get("actions").and_then(Value::as_arr).unwrap();
        let open = list
            .iter()
            .find(|v| v.get("name").and_then(Value::as_str) == Some("host.open"))
            .unwrap();
        assert_eq!(open.get("arg"), Some(&Value::Bool(true)));
        assert_eq!(open.get("available"), Some(&Value::Bool(false)));
    }
}
