//! What the automation log says (`automation.md`, "The log"). The server
//! appends these lines to a bounded file; the rules for what may be written
//! live here, beside the protocol. Each line is one JSON object: `event`
//! and its fields for a program, `message` for a person.
//!
//! Nothing typed into a password field is written: no characters and no key
//! names, only how many keys it was. The server checks focus before each
//! key, so text that tabs into a field is cut where it goes in.

use crate::json::write_str;
use crate::protocol::Gesture;

/// One thing that happened.
pub enum Entry<'a> {
    /// A client connected; `who` is how the prompt names it.
    Connected,
    Approved {
        remembered: bool,
        how: &'a str,
    },
    Denied,
    Refused(&'a str),
    /// The same peer refused again within a second, this many times:
    /// one line for them all.
    RefusedAgain(u64),
    Disconnected,
    /// An action run by name, and whether it ran.
    Ran {
        action: &'a str,
        ran: bool,
    },
    /// Input, and the action it set off, if any.
    Input {
        gesture: &'a Gesture,
        /// For text, what was typed while focus wasn't on a password
        /// field. The gesture's own text is never written.
        open: &'a str,
        /// Keys that went into a password field.
        hidden: usize,
        ran: Option<&'a str>,
    },
    /// Input that went to the open remote session: only how many events.
    /// What's typed there may be a password, so no key or character is
    /// ever written.
    Session {
        gesture: &'a Gesture,
        events: usize,
    },
    Read(&'a str),
    /// The wall clock was set, to this many seconds since 1970 (a headless
    /// run).
    Clock(u64),
    /// After this many denials, unapproved clients are refused without a
    /// prompt until restart. Written once; those refusals aren't.
    Paused(usize),
    /// A request refused (bad JSON, a prompt in the way…).
    Error(&'a str),
}

/// The longest stretch of typed text written to the log.
const MAX_TEXT: usize = 200;

/// `2026-12-08T18:50:00Z` for seconds since 1970 (UTC).
pub fn timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The seconds since 1970 that `timestamp` writes as `s`, and only that
/// form: UTC, whole seconds, a date that exists, from 1970 to 9999.
pub fn time(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 20 {
        return None;
    }
    let n = |from: usize, to: usize| {
        b[from..to].iter().try_fold(0u64, |n, c| {
            c.is_ascii_digit().then(|| n * 10 + u64::from(c - b'0'))
        })
    };
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (hour, minute, second) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if y < 1970 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant's days-from-civil.
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y / 400, y % 400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    // Out-of-range parts and separators that aren't ours come back
    // different.
    (timestamp(secs) == s).then_some(secs)
}

/// Controls, format characters (bidi, zero-width) and the line and
/// paragraph separators as `\u{..}`, so one entry is one line whatever a
/// client sends, and reads the same in any viewer.
fn clean(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i == max {
            out.push('…');
            break;
        }
        if crate::text::invisible(c) {
            out.push_str(&c.escape_unicode().to_string());
        } else {
            out.push(c);
        }
    }
    out
}

/// One log line, newline included: a JSON object with the time, the pid of
/// the instance writing it (several can share the file), the client and
/// what it did.
pub fn line(secs: u64, pid: u32, client: &str, entry: &Entry) -> String {
    let (event, fields) = event(entry);
    let what = match entry {
        Entry::Connected => "connected".to_string(),
        Entry::Approved { remembered, how } => {
            format!(
                "approved ({how}{})",
                if *remembered { ", remembered" } else { "" }
            )
        }
        Entry::Denied => "denied by a person".into(),
        Entry::Refused(why) => format!("refused: {}", clean(why, 200)),
        Entry::RefusedAgain(n) => format!("refused {n} more times within a second of the last"),
        Entry::Disconnected => "disconnected".into(),
        Entry::Ran { action, ran } => format!(
            "ran {action}{}",
            if *ran { "" } else { " (not available yet)" }
        ),
        Entry::Input {
            gesture,
            open,
            hidden,
            ran,
        } => {
            let g = match gesture {
                Gesture::Move => "pointer move".to_string(),
                Gesture::Press => "pointer press".into(),
                Gesture::Release => "pointer release".into(),
                Gesture::Click => "click".into(),
                Gesture::Scroll => "scroll".into(),
                Gesture::Leave => "pointer leave".into(),
                // The rule: a password's keys and characters never reach
                // the log.
                Gesture::Key(_) if *hidden > 0 => "a key into a password field".into(),
                Gesture::Key(k) => format!("key {}", clean(k, 40)),
                Gesture::Text(_) if *hidden == 0 => format!("typed \"{}\"", clean(open, MAX_TEXT)),
                Gesture::Text(_) if open.is_empty() => {
                    format!("typed {hidden} characters into a password field")
                }
                Gesture::Text(_) => format!(
                    "typed \"{}\" and {hidden} characters into a password field",
                    clean(open, MAX_TEXT)
                ),
            };
            match ran {
                Some(a) => format!("{g}, which ran {a}"),
                None => g,
            }
        }
        Entry::Session { gesture, events } => {
            let what = match gesture {
                Gesture::Key(_) => "a key".to_string(),
                Gesture::Text(_) => format!("{events} keys"),
                Gesture::Move => "pointer move".into(),
                Gesture::Press => "pointer press".into(),
                Gesture::Release => "pointer release".into(),
                Gesture::Click => "click".into(),
                Gesture::Scroll => "scroll".into(),
                Gesture::Leave => "pointer leave".into(),
            };
            format!("{what} into the remote session")
        }
        Entry::Read(what) => format!("read the {what}"),
        Entry::Clock(now) => format!("set the clock to {}", timestamp(*now)),
        Entry::Paused(n) => format!(
            "automation requests paused after {n} denials: unapproved clients are refused without asking until restart"
        ),
        Entry::Error(why) => format!("request refused: {}", clean(why, 200)),
    };
    let mut l = format!(
        "{{\"time\":\"{}\",\"pid\":{pid},\"client\":",
        timestamp(secs)
    );
    write_str(&mut l, &clean(client, 300));
    l.push_str(&format!(",\"event\":\"{event}\",\"message\":"));
    write_str(&mut l, &what);
    l.push_str(&fields);
    l.push_str("}\n");
    l
}

/// An entry's name, and its fields as JSON members. Only what a program
/// would look for: never a key or a character typed, which only `message`
/// may hold, by the rules there.
fn event(entry: &Entry) -> (&'static str, String) {
    let ran = |action: &str, ran: bool| {
        let mut s = String::from(",\"action\":");
        write_str(&mut s, action);
        s.push_str(&format!(",\"ran\":{ran}"));
        s
    };
    match entry {
        Entry::Connected => ("connected", String::new()),
        Entry::Approved { remembered, .. } => ("approved", format!(",\"remembered\":{remembered}")),
        Entry::Denied => ("denied", String::new()),
        Entry::Refused(_) => ("refused", String::new()),
        Entry::RefusedAgain(n) => ("refused", format!(",\"times\":{n}")),
        Entry::Disconnected => ("disconnected", String::new()),
        Entry::Ran { action, ran: r } => ("run", ran(action, *r)),
        Entry::Input { ran: r, .. } => ("input", r.map_or(String::new(), |a| ran(a, true))),
        Entry::Session { events, .. } => ("session_input", format!(",\"events\":{events}")),
        Entry::Read(what) => {
            let mut s = String::from(",\"what\":");
            write_str(&mut s, what);
            ("read", s)
        }
        Entry::Clock(now) => ("clock", format!(",\"now\":\"{}\"", timestamp(*now))),
        Entry::Paused(_) => ("paused", String::new()),
        Entry::Error(_) => ("request_refused", String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_utc() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_796_755_800), "2026-12-08T18:50:00Z");
    }

    #[test]
    fn times_are_read_back() {
        for t in [0, 951_782_399, 951_782_400, 1_796_755_800, 4_102_444_800] {
            assert_eq!(time(&timestamp(t)), Some(t));
        }
        for bad in [
            "",
            "2026-12-08",
            "2026-12-08 18:50:00Z",
            "2026-12-08T18:50:00+",
            "2026-02-30T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-12-08T24:00:00Z",
            "1969-12-31T23:59:59Z",
            "2026-12-08T18:5\u{e9}:0Z",
        ] {
            assert_eq!(time(bad), None, "{bad:?}");
        }
    }

    /// A program reads each line as JSON: what happened, and to what.
    #[test]
    fn lines_are_json() {
        use crate::json::{Value, parse};
        let l = line(
            60,
            7,
            "/a \"b\"\n",
            &Entry::Ran {
                action: "home.show",
                ran: true,
            },
        );
        let v = parse(l.trim_end()).unwrap();
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap();
        assert_eq!(s("time"), "1970-01-01T00:01:00Z");
        assert_eq!(s("event"), "run");
        assert_eq!(s("action"), "home.show");
        assert_eq!(s("client"), "/a \"b\"\\u{a}");
        assert_eq!(s("message"), "ran home.show");
        assert_eq!(v.get("ran"), Some(&Value::Bool(true)));
        assert_eq!(v.get("pid").and_then(Value::as_index), Some(7));
    }

    #[test]
    fn password_text_never_reaches_the_log() {
        let typed = Gesture::Text("user\thunter2".into());
        let input = |open, hidden| Entry::Input {
            gesture: &typed,
            open,
            hidden,
            ran: None,
        };
        let l = line(0, 7, "agent", &input("", 12));
        assert!(!l.contains("hunter2") && !l.contains("user"), "{l}");
        assert!(l.contains("12 characters"));
        let l = line(0, 7, "agent", &input("user\t", 7));
        assert!(!l.contains("hunter2"), "{l}");
        assert!(l.contains("user") && l.contains("7 characters"), "{l}");
        let l = line(0, 7, "agent", &input("user\thunter2", 0));
        assert!(l.contains("hunter2"));
        let key = Gesture::Key("Shift+Q".into());
        let l = line(
            0,
            7,
            "agent",
            &Entry::Input {
                gesture: &key,
                open: "",
                hidden: 1,
                ran: None,
            },
        );
        assert!(!l.contains('Q'), "{l}");
    }

    #[test]
    fn session_input_is_only_counted() {
        let typed = Gesture::Text("hunter2".into());
        let l = line(
            0,
            7,
            "agent",
            &Entry::Session {
                gesture: &typed,
                events: 7,
            },
        );
        assert!(!l.contains("hunter2"), "{l}");
        assert!(l.contains("7 keys into the remote session"), "{l}");
        let key = Gesture::Key("Shift+Q".into());
        let l = line(
            0,
            7,
            "agent",
            &Entry::Session {
                gesture: &key,
                events: 1,
            },
        );
        assert!(!l.contains('Q'), "{l}");
    }

    #[test]
    fn separators_and_bidi_are_escaped() {
        let l = line(
            0,
            7,
            "a\u{2028}b\u{2029}c\u{202E}d\u{200B}e",
            &Entry::Connected,
        );
        assert_eq!(l.matches('\n').count(), 1);
        for c in ['\u{2028}', '\u{2029}', '\u{202E}', '\u{200B}'] {
            assert!(!l.contains(c), "{l:?}");
        }
        assert!(l.contains("\\u{2028}") && l.contains("\\u{202e}"), "{l}");
    }

    #[test]
    fn one_entry_is_one_line() {
        let typed = Gesture::Text("a\nb".into());
        let l = line(
            0,
            7,
            "evil\nname",
            &Entry::Input {
                gesture: &typed,
                open: "a\nb",
                hidden: 0,
                ran: Some("page.next"),
            },
        );
        assert_eq!(l.matches('\n').count(), 1);
        assert!(l.contains("which ran page.next\""), "{l}");
    }
}
