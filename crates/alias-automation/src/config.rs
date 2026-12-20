//! Automation's settings and approved programs: a small file in the app's
//! config folder (`$XDG_CONFIG_HOME/<app>/automation.toml` on Linux), in a
//! strict subset of TOML parsed by hand:
//!
//! ```toml
//! enabled = true                  # on; false: off. Missing: off, except in
//!                                 # a test session. Before any table.
//!
//! [[approved]]                    # written by the app when a person allows
//! program = "/usr/bin/python3"    # the executable
//! device = 66306
//! inode = 1311943
//! script = "/path/to/agent.py"    # interpreters only: the script
//! script_device = 66306
//! script_inode = 1442001
//!
//! [[preapproved]]                 # read only with --headless --config
//! path = "/path/to/harness"
//! ```
//!
//! Automation is off unless the file says `enabled = true` (an app's
//! setting for it writes that line, from a person's input only). A test
//! session (`--headless --config <scratch>`) is the exception: there it's
//! on unless the scratch config says `enabled = false`.
//!
//! The app only appends to it, so a person's edits and comments stay. To
//! revoke a program, delete its `[[approved]]` block. The socket never
//! writes here: an approval is appended only after a person's answer.

/// A file on disk, as the kernel names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileId {
    pub path: String,
    pub device: u64,
    pub inode: u64,
}

/// A remembered client: its executable and, for an interpreter, its
/// script. Both must match by path, device and inode, so a replaced file
/// asks again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub program: FileId,
    pub script: Option<FileId>,
}

/// The parsed file. The default is an empty file: nothing said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    /// What the file says: None when no line names `enabled`, Some(false)
    /// when any line turns it off or can't be read. Use [`Config::on`].
    pub enabled: Option<bool>,
    pub approved: Vec<Approval>,
    /// Harness paths a `--headless` run with an explicit scratch config
    /// lets in without asking. Ignored everywhere else.
    pub preapproved: Vec<String>,
    /// Lines with problems, and what they are. No value is quoted.
    pub problems: Vec<(usize, String)>,
}

/// The most entries read; more are reported and ignored.
pub const MAX_ENTRIES: usize = 256;

impl Config {
    /// Whether to bind the control socket. Off unless the file turns it
    /// on, except in a test session, which is on unless the file turns it
    /// off.
    pub fn on(&self, test_session: bool) -> bool {
        self.enabled.unwrap_or(test_session)
    }

    /// Whether `who` was approved before.
    pub fn approves(&self, who: &Approval) -> bool {
        self.approved.contains(who)
    }

    /// Whether a headless run lets `path` in.
    pub fn preapproves(&self, path: &str) -> bool {
        self.preapproved.iter().any(|p| p == path)
    }
}

#[derive(Default)]
struct Draft {
    line: usize,
    preapproved: bool,
    program: Option<String>,
    device: Option<u64>,
    inode: Option<u64>,
    script: Option<String>,
    script_device: Option<u64>,
    script_inode: Option<u64>,
    path: Option<String>,
    broken: bool,
}

enum Val {
    Str(String),
    Int(u64),
    Bool(bool),
}

/// Whether a line is about `enabled`, however it's written.
fn names_enabled(line: &str) -> bool {
    let key = line.split('=').next().unwrap_or_default().trim();
    let key = key.trim_matches(|c| c == '"' || c == '\'');
    key.split_whitespace().next() == Some("enabled")
}

/// Parses the file. Broken entries are left out and reported.
///
/// `enabled` fails closed: anywhere in the file, any line naming it that
/// isn't exactly `enabled = true` turns automation off, test session or
/// not. `enabled = true` turns it on only at the top, before the first
/// table: inside a table it belongs to that table, and is reported.
pub fn parse(text: &str) -> Config {
    let mut out = Config::default();
    let mut draft: Option<Draft> = None;
    let mut entries = 0;
    // Past MAX_ENTRIES only `enabled` is read.
    let mut full = false;
    // Past the first table header, `enabled = true` can't turn it on.
    let mut in_table = false;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with('[') && names_enabled(line) {
            let set = line
                .split_once('=')
                .filter(|(k, _)| k.trim() == "enabled")
                .and_then(|(_, v)| value(v.trim()).ok());
            match set {
                Some(Val::Bool(true)) if in_table => out.problems.push((
                    n,
                    "enabled = true counts only at the top, before any table".into(),
                )),
                Some(Val::Bool(true)) => {
                    out.enabled.get_or_insert(true);
                }
                Some(Val::Bool(false)) => out.enabled = Some(false),
                _ => {
                    out.enabled = Some(false);
                    out.problems.push((
                        n,
                        "enabled must be true or false; automation is off until it's fixed".into(),
                    ));
                }
            }
            continue;
        }
        if full {
            continue;
        }
        if line.starts_with('[') {
            in_table = true;
            if let Some(d) = draft.take() {
                finish(d, &mut out);
            }
            let pre = match line {
                "[[approved]]" => false,
                "[[preapproved]]" => true,
                _ => {
                    out.problems.push((n, "an unknown table".into()));
                    draft = Some(Draft {
                        line: n,
                        broken: true,
                        ..Draft::default()
                    });
                    continue;
                }
            };
            entries += 1;
            if entries > MAX_ENTRIES {
                out.problems.push((
                    n,
                    format!("more than {MAX_ENTRIES} entries; the rest are ignored"),
                ));
                full = true;
                continue;
            }
            draft = Some(Draft {
                line: n,
                preapproved: pre,
                ..Draft::default()
            });
            continue;
        }
        let Some((key, rest)) = line.split_once('=') else {
            out.problems.push((n, "expected key = value".into()));
            if let Some(d) = draft.as_mut() {
                d.broken = true;
            }
            continue;
        };
        let key = key.trim();
        let value = match value(rest.trim()) {
            Ok(v) => v,
            Err(e) => {
                out.problems.push((n, e.into()));
                if let Some(d) = draft.as_mut() {
                    d.broken = true;
                }
                continue;
            }
        };
        let Some(d) = draft.as_mut() else {
            out.problems.push((n, "an unknown key".into()));
            continue;
        };
        let ok = match (d.preapproved, key, value) {
            (false, "program", Val::Str(s)) if d.program.is_none() => {
                d.program = Some(s);
                true
            }
            (false, "device", Val::Int(v)) if d.device.is_none() => {
                d.device = Some(v);
                true
            }
            (false, "inode", Val::Int(v)) if d.inode.is_none() => {
                d.inode = Some(v);
                true
            }
            (false, "script", Val::Str(s)) if d.script.is_none() => {
                d.script = Some(s);
                true
            }
            (false, "script_device", Val::Int(v)) if d.script_device.is_none() => {
                d.script_device = Some(v);
                true
            }
            (false, "script_inode", Val::Int(v)) if d.script_inode.is_none() => {
                d.script_inode = Some(v);
                true
            }
            (true, "path", Val::Str(s)) if d.path.is_none() => {
                d.path = Some(s);
                true
            }
            _ => false,
        };
        if !ok {
            out.problems
                .push((n, "an unknown or repeated key, or the wrong type".into()));
            d.broken = true;
        }
    }
    if let Some(d) = draft.take() {
        finish(d, &mut out);
    }
    out
}

fn finish(d: Draft, out: &mut Config) {
    if d.broken {
        out.problems
            .push((d.line, "this entry has a problem and is ignored".into()));
        return;
    }
    if d.preapproved {
        match d.path {
            Some(p) if p.starts_with('/') => out.preapproved.push(p),
            _ => out
                .problems
                .push((d.line, "a [[preapproved]] needs an absolute path".into())),
        }
        return;
    }
    let script = match (d.script, d.script_device, d.script_inode) {
        (None, None, None) => Some(None),
        (Some(path), Some(device), Some(inode)) => Some(Some(FileId {
            path,
            device,
            inode,
        })),
        _ => None,
    };
    match (d.program, d.device, d.inode, script) {
        (Some(path), Some(device), Some(inode), Some(script)) => out.approved.push(Approval {
            program: FileId {
                path,
                device,
                inode,
            },
            script,
        }),
        _ => out.problems.push((
            d.line,
            "an [[approved]] needs program, device and inode (and all three script keys or none)"
                .into(),
        )),
    }
}

/// Drops a `#` comment that isn't inside a string.
fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

fn value(v: &str) -> Result<Val, &'static str> {
    match v {
        "true" => return Ok(Val::Bool(true)),
        "false" => return Ok(Val::Bool(false)),
        _ => {}
    }
    if let Some(body) = v.strip_prefix('"') {
        let body = body.strip_suffix('"').ok_or("an unfinished string")?;
        let mut out = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    _ => return Err("strings take only \\\" and \\\\ escapes"),
                },
                '"' => return Err("a stray quote in a string"),
                c => out.push(c),
            }
        }
        return Ok(Val::Str(out));
    }
    v.parse::<u64>()
        .map(Val::Int)
        .map_err(|_| "values are quoted strings, whole numbers, true or false")
}

fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether a path can be written to the file and read back the same: no
/// line breaks or other control characters.
pub fn storable(path: &str) -> bool {
    !path.chars().any(char::is_control)
}

/// The block appended for a new approval, with a blank line before it.
/// None when a path can't be stored (`storable`).
pub fn entry(a: &Approval, when: &str) -> Option<String> {
    if !storable(&a.program.path) || a.script.as_ref().is_some_and(|s| !storable(&s.path)) {
        return None;
    }
    let mut s = format!(
        "\n[[approved]] # {when}\nprogram = {}\ndevice = {}\ninode = {}\n",
        quoted(&a.program.path),
        a.program.device,
        a.program.inode
    );
    if let Some(sc) = &a.script {
        s.push_str(&format!(
            "script = {}\nscript_device = {}\nscript_inode = {}\n",
            quoted(&sc.path),
            sc.device,
            sc.inode
        ));
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(path: &str, device: u64, inode: u64) -> FileId {
        FileId {
            path: path.into(),
            device,
            inode,
        }
    }

    #[test]
    fn approvals_round_trip() {
        let a = Approval {
            program: id("/usr/bin/python3", 1, 2),
            script: Some(id("/home/m/a \"b\".py", 1, 3)),
        };
        let b = Approval {
            program: id("/opt/agent", 5, 6),
            script: None,
        };
        let text = format!(
            "# mine\nenabled = false\n{}{}",
            entry(&a, "2026-12-08T10:00:00Z").unwrap(),
            entry(&b, "x").unwrap()
        );
        let c = parse(&text);
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        assert_eq!(c.enabled, Some(false));
        assert!(c.approves(&a) && c.approves(&b));
        // A replaced file (a new inode) isn't approved.
        let replaced = Approval {
            program: id("/opt/agent", 5, 7),
            script: None,
        };
        assert!(!c.approves(&replaced));
        // Nor is the interpreter alone, when only a script was approved.
        let bare = Approval {
            program: id("/usr/bin/python3", 1, 2),
            script: None,
        };
        assert!(!c.approves(&bare));
    }

    #[test]
    fn broken_entries_are_left_out() {
        let c = parse(
            "enabled = maybe\n[[approved]]\nprogram = \"/a\"\ndevice = 1\n\n[[approved]]\nprogram = \"/b\"\ndevice = 1\ninode = 2\nscript = \"/s\"\n[[preapproved]]\npath = \"rel\"\n[[preapproved]]\npath = \"/h\"\n[x]\nk = 1\n",
        );
        assert_eq!(c.enabled, Some(false), "a broken enabled turns it off");
        assert!(c.approved.is_empty());
        assert_eq!(c.preapproved, vec!["/h".to_string()]);
        assert!(c.problems.len() >= 4);
    }

    #[test]
    fn unstorable_paths_are_never_written() {
        let a = Approval {
            program: id("/tmp/a\n[[preapproved]]", 1, 2),
            script: None,
        };
        assert_eq!(entry(&a, "now"), None);
    }

    #[test]
    fn entries_are_bounded() {
        let text = "[[preapproved]]\npath = \"/h\"\n".repeat(MAX_ENTRIES + 5);
        let c = parse(&text);
        assert_eq!(c.preapproved.len(), MAX_ENTRIES);
    }

    const ENTRY: &str = "[[approved]]\nprogram = \"/a\"\ndevice = 1\ninode = 2\n";

    /// `enabled = false` turns automation off wherever it is in the file,
    /// including after a block, where it once read as the block's key.
    #[test]
    fn enabled_false_works_anywhere() {
        for text in [
            "enabled = false\n".to_string(),
            format!("{ENTRY}enabled = false\n"),
            format!("{ENTRY}\n\nenabled = false # off"),
            "[[preapproved]]\npath = \"/h\"\nenabled = false\n".to_string(),
            "[x]\nenabled = false\n".to_string(),
            "enabled = true\nenabled = false\n".into(),
            "enabled = false\nenabled = true\n".into(),
            format!(
                "{}enabled = false\n",
                "[[preapproved]]\npath = \"/h\"\n".repeat(MAX_ENTRIES + 5)
            ),
        ] {
            let c = parse(&text);
            assert!(!c.on(false) && !c.on(true), "{text}");
        }
    }

    /// Fail closed: any line naming `enabled` that doesn't set it to true
    /// turns automation off.
    #[test]
    fn an_unclear_enabled_turns_automation_off() {
        for text in [
            "enabled = maybe\n",
            "enabled = 0\n",
            "enabled = \"true\"\n",
            "enabled = True\n",
            "enabled false\n",
            "enabled\n",
            "\"enabled\" = false\n",
        ] {
            let c = parse(text);
            assert!(!c.on(false) && !c.on(true), "{text}");
            assert!(!c.problems.is_empty(), "{text}");
        }
        let c = parse("enabled = true\n");
        assert!(c.on(false) && c.on(true));
    }

    /// `enabled = true` inside a table, or under one nothing knows, isn't
    /// the switch: a hand edit there can't turn automation on.
    #[test]
    fn enabled_true_counts_only_at_the_top() {
        for text in [
            format!("{ENTRY}enabled = true\n"),
            "[general]\nenabled = true\n".to_string(),
            "[[preapproved]]\npath = \"/h\"\nenabled = true\n".to_string(),
        ] {
            let c = parse(&text);
            assert_eq!(c.enabled, None, "{text}");
            assert!(!c.on(false), "{text}");
            assert!(
                c.problems
                    .iter()
                    .any(|(_, p)| p.contains("only at the top")),
                "{text}"
            );
        }
        let c = parse(&format!("enabled = true\n{ENTRY}"));
        assert!(c.on(false));
    }

    /// Off by default: with nothing said, a normal run binds no
    /// socket and a test session does.
    #[test]
    fn off_unless_turned_on_outside_a_test_session() {
        for c in [
            Config::default(),
            parse(""),
            parse("# nothing\n"),
            parse(ENTRY),
            parse("[[preapproved]]\npath = \"/h\"\n"),
        ] {
            assert_eq!(c.enabled, None);
            assert!(!c.on(false), "{c:?}");
            assert!(c.on(true), "{c:?}");
        }
    }
}
