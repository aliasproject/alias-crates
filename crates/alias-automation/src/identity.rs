//! Who a client is, from its executable and command line
//! (automation.md, "Who is asked about"). The server reads both
//! through the peer's pidfd; this decides what they mean, with no platform
//! types.
//!
//! - A **relay** (socat, nc, `curl --unix-socket`…) passes the socket on to
//!   callers nobody can see, so it's refused.
//! - An **interpreter** or shell is known by the script it runs, for the
//!   few whose command lines are read for sure: python, node, perl, ruby,
//!   bash, sh, dash and zsh. With no script file (`-c`, `-e`, `-m`, stdin)
//!   there is nothing to remember, so it's asked about every time.
//! - Every other interpreter (php, java, awk, deno…) is asked about every
//!   time, and so is a name that can't be told apart from one.
//! - Anything else is known by its executable.
//!
//! Names are matched on the executable's file name. A copy renamed to
//! dodge the list isn't caught: the approval guards against programs the
//! user didn't expect, not against hostile code already running as them.

/// What kind of client a program is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Known by its executable.
    Program,
    /// Refused: it relays the socket for others.
    Relay,
    /// An interpreter running `script`.
    Interpreter { script: Script },
    /// An interpreter whose scripts are never remembered, named for the
    /// prompt: asked every time.
    Unremembered { name: String },
}

/// An interpreter's program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Script {
    /// A file, as the command line names it (relative to the process's
    /// working directory unless absolute).
    File(String),
    /// Inline code, a module, stdin, a REPL, or a command line that can't
    /// be read for sure: asked every time, never remembered.
    Inline,
}

/// Programs that relay a socket for other callers.
const RELAYS: &[&str] = &[
    "socat",
    "nc",
    "ncat",
    "netcat",
    "nc.openbsd",
    "nc.traditional",
    "curl",
    "websocat",
    "ssh",
    "systemd-socket-proxyd",
    "busybox",
    "toybox",
];

/// How an interpreter's command line names its script.
///
/// Options are read from an allow-list: only options known to take no
/// value and to load no code are passed over. Any other option, known or
/// not, may take the script's place as its value or run code of its own
/// (`node -r`, `perl -M`, `python -X`), so the command line can't be read
/// for sure and the client is asked about every time.
struct Rules {
    /// Short options that take no value and load no code. They may be
    /// clustered (`-uB`); one letter outside this set spoils the cluster.
    short: &'static str,
    /// Whole-argument options (`--no-warnings`) that take no value and
    /// load no code. Given with `=value`, they don't match.
    long: &'static [&'static str],
    /// Shells: `+e` clusters turn options off, with the same letters.
    plus: bool,
}

/// The sh family's letters: errexit, nounset, xtrace, verbose, noglob,
/// noexec, allexport, notify, hashall, keyword, monitor, restricted,
/// braceexpand, noclobber, histexpand, physical, functrace, errtrace.
/// Not `-i` or `-l` (they read rc and profile files), `-c`, `-s` or `-o`.
const SHELL: Rules = Rules {
    short: "euxvfnabhkmrBCHPTE",
    long: &[
        "--norc",
        "--noprofile",
        "--posix",
        "--noediting",
        "--restricted",
        "--verbose",
    ],
    plus: true,
};

/// Unbuffered, no .pyc, bytes warnings, ignore the environment, isolated,
/// optimise, quiet, no user site, no site, safe path, skip the first line,
/// verbose, parser debug.
const PYTHON: Rules = Rules {
    short: "uBbEIOqsSPxvd",
    long: &[],
    plus: false,
};

const NODE: Rules = Rules {
    short: "",
    long: &[
        "--no-warnings",
        "--no-deprecation",
        "--trace-warnings",
        "--trace-deprecation",
        "--throw-deprecation",
        "--pending-deprecation",
        "--trace-uncaught",
        "--enable-source-maps",
        "--expose-gc",
    ],
    plus: false,
};

/// Warnings, taint, autosplit and loops, line endings, switches. Not -M,
/// -m, -I, -x, -i or -0.
const PERL: Rules = Rules {
    short: "wWXTtanpls",
    long: &[],
    plus: false,
};

/// Not -r, -I, -E, -x or -K.
const RUBY: Rules = Rules {
    short: "wWdlnpas",
    long: &["--verbose", "--disable-gems", "--yjit"],
    plus: false,
};

/// Interpreters whose scripts are remembered: their options are few and
/// well known, and their command lines are read with the rules above.
const REMEMBERED: &[(&str, Rules)] = &[
    ("python", PYTHON),
    ("node", NODE),
    ("nodejs", NODE),
    ("perl", PERL),
    ("ruby", RUBY),
    ("bash", SHELL),
    ("sh", SHELL),
    ("dash", SHELL),
    ("zsh", SHELL),
];

/// Other interpreters, shells and script runners. Their command lines
/// have too many ways to load other code (`php -d`, `expect -c` after
/// `-f`, `java -cp`, `deno --preload`, an awk program as its first word)
/// to be read for sure, so their scripts are never remembered: asked
/// every time, never pre-approved.
const UNREMEMBERED: &[&str] = &[
    // The python and node worlds' other runners.
    "pypy",
    "ipython",
    "uv",
    "uvx",
    "pipx",
    "tsx",
    "ts-node",
    "deno",
    "bun",
    "bunx",
    "npx",
    "npm",
    "pnpm",
    "pnpx",
    "yarn",
    "corepack",
    // Other shells.
    "fish",
    "ksh",
    "mksh",
    "ash",
    "csh",
    "tcsh",
    "elvish",
    "nu",
    "xonsh",
    "pwsh",
    "powershell",
    "rbash",
    "oksh",
    "loksh",
    "yash",
    "posh",
    "lksh",
    // Other languages.
    "php",
    "expect",
    "tclsh",
    "wish",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "lua",
    "luajit",
    "R",
    "Rscript",
    "julia",
    "java",
    "jshell",
    "kotlin",
    "groovy",
    "scala",
    "dotnet",
    "guile",
    "racket",
    "sbcl",
    "escript",
    "elixir",
    "gjs",
    "qjs",
    "osascript",
    "raku",
    "perl6",
    "rakudo",
    "dart",
    "mono",
    "ocaml",
    "runghc",
    "runhaskell",
    "ghci",
    "swipl",
    "clisp",
    "gforth",
    // Programs that run scripts or commands given as arguments.
    "bc",
    "dc",
    "m4",
    "make",
    "gdb",
    "lldb",
    "vim",
    "nvim",
    "emacs",
];

/// Node scripts that run another program, fetched or found (npx, npm),
/// or a script read with their own options (tsx): never remembered.
const NODE_LAUNCHERS: &[&str] = &[
    "npx",
    "npx-cli.js",
    "npm",
    "npm-cli.js",
    "pnpm",
    "pnpm.cjs",
    "pnpx",
    "yarn",
    "yarn.js",
    "corepack",
    "tsx",
    "ts-node",
];

/// An executable's file name without its version: python3.12 → python,
/// node22 → node, gawk-5.3.0 → gawk.
fn unversioned(name: &str) -> &str {
    let is_version = |s: &str| s.chars().all(|c| c.is_ascii_digit() || c == '.');
    let name = match name.rsplit_once('-') {
        Some((head, tail)) if !head.is_empty() && !tail.is_empty() && is_version(tail) => head,
        _ => name,
    };
    name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
}

/// What an executable's file name says about it.
enum Family {
    /// An interpreter whose scripts are remembered, read with these rules.
    Remembered(&'static Rules),
    /// An interpreter whose scripts are never remembered.
    Unremembered,
    /// Not an interpreter: known by its executable.
    Program,
}

/// Whether `name` is one of `names`, or starts like one and goes on with
/// something other than a letter (`nc6`, `ncat-7`, `python3-dbg`).
fn starts_like(name: &str, names: impl IntoIterator<Item = &'static str>) -> bool {
    names.into_iter().any(|n| {
        name.strip_prefix(n).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with(|c: char| !c.is_ascii_alphabetic())
        })
    })
}

fn family(name: &str) -> Family {
    // By its whole name first: perl6 is Raku, m4 isn't "m".
    if UNREMEMBERED.contains(&name) {
        return Family::Unremembered;
    }
    let base = unversioned(name);
    if let Some((_, r)) = REMEMBERED.iter().find(|(n, _)| *n == base) {
        return Family::Remembered(r);
    }
    if UNREMEMBERED.contains(&base) {
        return Family::Unremembered;
    }
    // A name that starts like an interpreter's and goes on with something
    // other than a letter (python3-dbg, node_22, perl5.40-x): it can't be
    // told apart from one, so it's treated as one that isn't remembered.
    let known = REMEMBERED
        .iter()
        .map(|(n, _)| *n)
        .chain(UNREMEMBERED.iter().copied());
    if starts_like(name, known) {
        return Family::Unremembered;
    }
    Family::Program
}

/// Environment variables that load code or change what runs, for every
/// program: the dynamic loader's. A name ending in `*` is a prefix.
const LOADER_ENV: &[&str] = &["LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT"];

/// The same, for an interpreter whose scripts are remembered (by
/// executable file name). The others are asked every time anyway.
fn interpreter_env(name: &str) -> &'static [&'static str] {
    match unversioned(name) {
        "python" => &[
            "PYTHONPATH",
            "PYTHONSTARTUP",
            "PYTHONHOME",
            "PYTHONINSPECT",
            // Where user site-packages live: code to import.
            "PYTHONUSERBASE",
            // A warnings filter imports the category's module.
            "PYTHONWARNINGS",
            // A function run by breakpoint().
            "PYTHONBREAKPOINT",
            // Where compiled modules are read from.
            "PYTHONPYCACHEPREFIX",
            // Where the standard library is read from.
            "PYTHONPLATLIBDIR",
        ],
        // NODE_REPL_EXTERNAL_MODULE replaces the REPL with a module.
        // Loaders and preloads come through NODE_OPTIONS.
        // The symlink settings change which module file a path resolves to.
        "node" | "nodejs" => &[
            "NODE_OPTIONS",
            "NODE_PATH",
            "NODE_REPL_EXTERNAL_MODULE",
            "NODE_PRESERVE_SYMLINKS",
            "NODE_PRESERVE_SYMLINKS_MAIN",
        ],
        "perl" => &["PERL5OPT", "PERL5LIB", "PERLLIB"],
        "ruby" => &["RUBYOPT", "RUBYLIB"],
        "bash" | "sh" | "dash" | "zsh" => &[
            "BASH_ENV",
            "ENV",
            // Exported functions, which can stand in for commands.
            "BASH_FUNC_*",
            // Options such as xtrace, set from outside.
            "SHELLOPTS",
            "BASHOPTS",
            // Expanded, command substitutions and all, under xtrace.
            "PS4",
            // Where zsh reads its startup files.
            "ZDOTDIR",
        ],
        _ => &[],
    }
}

/// Why the environment of the program running `exe` makes it "can't
/// tell", if it does: a variable that loads code or changes what runs is
/// set (an empty value counts as unset), or a variable's name isn't text.
/// `env` is the raw `NAME=value` entries; values needn't be text.
pub fn risky_env<'a>(exe: &str, env: impl IntoIterator<Item = &'a [u8]>) -> Option<String> {
    let watched = interpreter_env(file_name(exe));
    for entry in env {
        let Some(eq) = entry.iter().position(|b| *b == b'=') else {
            continue;
        };
        let Ok(name) = std::str::from_utf8(&entry[..eq]) else {
            return Some("An environment variable's name isn't text".into());
        };
        if entry.len() == eq + 1 {
            continue;
        }
        for pattern in LOADER_ENV.iter().chain(watched) {
            match pattern.strip_suffix('*') {
                Some(prefix) if name.starts_with(prefix) => {
                    return Some(format!("A {prefix}\u{2026} variable is set"));
                }
                None if name == *pattern => return Some(format!("{name} is set")),
                _ => {}
            }
        }
    }
    None
}

/// The file name at the end of a path.
pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// What the client running `exe` with `argv` (argv[0] first) is.
pub fn classify(exe: &str, argv: &[String]) -> Kind {
    let name = file_name(exe);
    // A relay by its family too: nc6, ncat-7, socat2.
    if starts_like(name, RELAYS.iter().copied()) {
        return Kind::Relay;
    }
    let r = match family(name) {
        Family::Remembered(r) => r,
        Family::Unremembered => return Kind::Unremembered { name: name.into() },
        Family::Program => return Kind::Program,
    };
    let script = script(r, argv.get(1..).unwrap_or_default());
    // A node launcher: npx runs anything, tsx reads its own options.
    if let Script::File(f) = &script
        && matches!(unversioned(name), "node" | "nodejs")
        && NODE_LAUNCHERS.contains(&file_name(f))
    {
        return Kind::Unremembered {
            name: file_name(f).into(),
        };
    }
    Kind::Interpreter { script }
}

/// The script an interpreter's arguments name, or `Inline` when they
/// don't name one for sure.
fn script(r: &Rules, args: &[String]) -> Script {
    for (i, a) in args.iter().enumerate() {
        let a = a.as_str();
        if a == "--" {
            return args
                .get(i + 1)
                .map_or(Script::Inline, |s| Script::File(s.clone()));
        }
        if a == "-" {
            // stdin
            return Script::Inline;
        }
        if a.starts_with('-') || (r.plus && a.starts_with('+') && a.len() > 1) {
            if r.long.contains(&a) {
                continue;
            }
            if a.starts_with("--") {
                return Script::Inline;
            }
            // A short cluster: every letter must be allowed.
            let cluster = &a[1..];
            if r.short.is_empty() || !cluster.chars().all(|c| r.short.contains(c)) {
                return Script::Inline;
            }
            continue;
        }
        // The first word that isn't an option.
        return Script::File(a.into());
    }
    Script::Inline
}

#[cfg(test)]
mod tests {
    use super::*;

    const INLINE: Kind = Kind::Interpreter {
        script: Script::Inline,
    };

    fn argv(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    fn of(exe: &str, line: &str) -> Kind {
        classify(exe, &argv(line))
    }

    fn file(s: &str) -> Kind {
        Kind::Interpreter {
            script: Script::File(s.into()),
        }
    }

    fn never(name: &str) -> Kind {
        Kind::Unremembered { name: name.into() }
    }

    #[test]
    fn relays_are_refused() {
        for exe in [
            "/usr/bin/socat",
            "/usr/bin/nc",
            "/usr/bin/ncat",
            "/usr/bin/curl",
            "/bin/busybox",
            "/usr/bin/ssh",
        ] {
            assert_eq!(of(exe, "x --unix-socket /run/a.sock"), Kind::Relay, "{exe}");
        }
    }

    #[test]
    fn programs_are_known_by_their_executable() {
        assert_eq!(of("/home/m/bin/agent", "agent --flag"), Kind::Program);
        assert_eq!(of("/usr/bin/cargo", "cargo test"), Kind::Program);
        // Names that only start with an interpreter's letters.
        assert_eq!(of("/usr/bin/shred", "shred x"), Kind::Program);
        assert_eq!(of("/usr/bin/bashbug", "bashbug"), Kind::Program);
        assert_eq!(of("/usr/bin/nodemon", "nodemon"), Kind::Program);
    }

    #[test]
    fn interpreters_are_known_by_their_script() {
        for (exe, line, script) in [
            (
                "/usr/bin/python3.12",
                "python3 -u harness.py --x",
                "harness.py",
            ),
            ("/usr/bin/python3", "python3 -uB /a/b.py -W x", "/a/b.py"),
            ("/usr/bin/python3", "python3 -- -odd.py", "-odd.py"),
            ("/usr/bin/node", "node --no-warnings ./t.js -r x", "./t.js"),
            ("/usr/bin/node22", "node /a/t.js", "/a/t.js"),
            ("/usr/bin/nodejs", "nodejs /a/t.js", "/a/t.js"),
            ("/usr/bin/bash", "bash -eu run.sh", "run.sh"),
            ("/bin/sh", "sh +e run.sh", "run.sh"),
            ("/usr/bin/dash", "dash run.sh", "run.sh"),
            ("/usr/bin/zsh", "zsh -e /a/run.zsh", "/a/run.zsh"),
            ("/usr/bin/perl", "perl -wT t.pl", "t.pl"),
            ("/usr/bin/perl5.40.2", "perl /a/t.pl", "/a/t.pl"),
            ("/usr/bin/ruby", "ruby -w t.rb", "t.rb"),
            ("/usr/bin/ruby-3.3", "ruby /a/t.rb", "/a/t.rb"),
        ] {
            assert_eq!(of(exe, line), file(script), "{line}");
        }
    }

    /// Every other interpreter is asked about every time, script or not,
    /// and named for the prompt.
    #[test]
    fn other_interpreters_are_never_remembered() {
        for (exe, line, name) in [
            ("/usr/bin/php", "php /a/t.php", "php"),
            ("/usr/bin/php8.3", "php8.3 /a/t.php", "php8.3"),
            ("/usr/bin/expect", "expect /a/t.exp", "expect"),
            ("/usr/bin/awk", "awk -f /a/p.awk", "awk"),
            ("/usr/bin/gawk", "gawk -f /a/p.awk", "gawk"),
            ("/usr/bin/gawk-5.3.0", "gawk -f /a/p.awk", "gawk-5.3.0"),
            ("/usr/bin/mawk", "mawk -f /a/p.awk", "mawk"),
            ("/usr/bin/bun", "bun run /a/t.ts", "bun"),
            ("/usr/bin/deno", "deno run /a/t.ts", "deno"),
            ("/usr/bin/uv", "uv run /a/t.py", "uv"),
            ("/usr/bin/uvx", "uvx ruff", "uvx"),
            ("/usr/bin/java", "java -jar /a/app.jar", "java"),
            ("/usr/bin/lua5.4", "lua /a/t.lua", "lua5.4"),
            ("/usr/bin/Rscript", "Rscript /a/t.R", "Rscript"),
            ("/usr/lib/R/bin/exec/R", "R --file=/a/t.R", "R"),
            ("/usr/bin/julia", "julia /a/t.jl", "julia"),
            ("/usr/bin/tclsh8.6", "tclsh /a/t.tcl", "tclsh8.6"),
            ("/usr/bin/fish", "fish /a/t.fish", "fish"),
            ("/usr/bin/pwsh", "pwsh -File /a/t.ps1", "pwsh"),
            ("/usr/bin/osascript", "osascript /a/t.scpt", "osascript"),
            ("/usr/bin/tsx", "tsx /a/t.ts", "tsx"),
            ("/usr/bin/pypy3", "pypy3 /a/t.py", "pypy3"),
            ("/usr/bin/ksh", "ksh /a/t.sh", "ksh"),
            ("/usr/bin/node", "node /usr/bin/tsx /a/t.ts", "tsx"),
            ("/usr/bin/node", "node /usr/bin/ts-node /a/t.ts", "ts-node"),
            ("/usr/bin/node", "node /usr/bin/npx some-tool", "npx"),
            (
                "/usr/bin/node",
                "node /usr/lib/node_modules/npm/bin/npm-cli.js exec x",
                "npm-cli.js",
            ),
            ("/usr/bin/node", "node /usr/bin/pnpm dlx x", "pnpm"),
            ("/usr/bin/node", "node /usr/bin/yarn dlx x", "yarn"),
            ("/usr/bin/node", "node /usr/bin/corepack x", "corepack"),
            ("/usr/bin/npm", "npm exec x", "npm"),
        ] {
            assert_eq!(of(exe, line), never(name), "{line}");
        }
    }

    /// php and expect stop reading their own options at `-f`: what comes
    /// after can load code (`php -d`, `expect -c`). Never remembered.
    #[test]
    fn options_after_a_script_option_are_never_remembered() {
        assert_eq!(
            of(
                "/usr/bin/php",
                "php -f /a/t.php -d auto_prepend_file=/b/x.php"
            ),
            never("php")
        );
        assert_eq!(
            of("/usr/bin/expect", "expect -f /a/t.exp -c exec_x"),
            never("expect")
        );
    }

    /// Versioned names are read by their family, and an interpreter never
    /// falls through to being known by its executable alone.
    #[test]
    fn versioned_names_are_read_by_family() {
        for (name, base) in [
            ("python3.12", "python"),
            ("node22", "node"),
            ("gawk-5.3.0", "gawk"),
            ("perl5.40.2", "perl"),
            ("lua5.4", "lua"),
            ("ruby-3.3", "ruby"),
            ("php8.3", "php"),
            ("bash", "bash"),
        ] {
            assert_eq!(unversioned(name), base, "{name}");
        }
        let all = REMEMBERED
            .iter()
            .map(|(n, _)| *n)
            .chain(UNREMEMBERED.iter().copied());
        for n in all {
            for name in [
                n.to_string(),
                format!("{n}3"),
                format!("{n}3.12"),
                format!("{n}-5.3.0"),
                format!("{n}-dbg"),
                format!("{n}3-debug"),
                format!("{n}_22"),
            ] {
                let k = of(&format!("/usr/bin/{name}"), &format!("{name} /a/t.x"));
                assert_ne!(k, Kind::Program, "{name}");
            }
        }
        // A name that can't be told apart from an interpreter's is asked
        // about every time.
        assert_eq!(
            of("/usr/bin/python3-dbg", "python3 /a/t.py"),
            never("python3-dbg")
        );
        assert_eq!(of("/usr/bin/node_22", "node /a/t.js"), never("node_22"));
    }

    /// `-c` and the like: no file, so asked every time.
    #[test]
    fn inline_code_is_asked_every_time() {
        for (exe, line) in [
            ("/usr/bin/python3", "python3 -c print(1)"),
            ("/usr/bin/python3", "python3 -uc print(1)"),
            ("/usr/bin/python3", "python3 -m harness"),
            ("/usr/bin/python3", "python3"),
            ("/usr/bin/python3", "python3 -"),
            ("/usr/bin/python3", "python3 -i"),
            ("/usr/bin/node", "node -e x"),
            ("/usr/bin/node", "node --eval=x"),
            ("/usr/bin/node", "node -p x"),
            ("/usr/bin/bash", "bash -c x"),
            ("/usr/bin/bash", "bash -xc x"),
            ("/usr/bin/bash", "bash -s"),
            ("/usr/bin/zsh", "zsh"),
            ("/usr/bin/perl", "perl -le x"),
            ("/usr/bin/ruby", "ruby -e x"),
            ("/usr/bin/bash", "bash -i run.sh"),
            ("/usr/bin/bash", "bash -l run.sh"),
            ("/usr/bin/bash", "bash --"),
        ] {
            assert_eq!(of(exe, line), INLINE, "{line}");
        }
    }

    /// An option that isn't on the interpreter's allow-list may take the
    /// script's place as its value, or load code of its own, so the
    /// command line can't be read for sure: asked every time.
    #[test]
    fn options_that_could_run_other_code_mean_cant_tell() {
        let cases: &[&[&str]] = &[
            &["node", "--redirect-warnings", "a.js", "-e", "require('x')"],
            &["node", "-r", "x", "a.js"],
            &["node", "--require", "x", "a.js"],
            &["node", "--import=x", "a.js"],
            &["node", "--loader", "x", "a.js"],
            &["ruby", "-r", "x", "a.rb"],
            &["ruby", "-I", "x", "a.rb"],
            &["perl", "-Mx", "a.pl"],
            &["perl", "-mx", "a.pl"],
            &["perl", "-I", "x", "a.pl"],
            &["python3", "-X", "foo", "a.py"],
            &["python3", "-W", "ignore", "a.py"],
            &["bash", "--rcfile", "x", "a.sh"],
            &["bash", "-o", "pipefail", "a.sh"],
        ];
        for line in cases {
            let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
            let exe = format!("/usr/bin/{}", line[0]);
            assert_eq!(classify(&exe, &argv), INLINE, "{line:?}");
        }
    }

    /// An option nobody listed is "can't tell", whatever the interpreter.
    #[test]
    fn an_unknown_option_means_cant_tell() {
        for name in [
            "python3", "node", "perl", "ruby", "bash", "sh", "dash", "zsh",
        ] {
            for opt in ["--no-such-option", "--no-such-option=1", "-Q"] {
                let line = argv(&format!("{name} {opt} /a/t.x"));
                assert_eq!(
                    classify(&format!("/usr/bin/{name}"), &line),
                    INLINE,
                    "{line:?}"
                );
            }
        }
    }

    /// A cluster is only as good as its worst letter.
    #[test]
    fn option_clusters_are_read_strictly() {
        assert_eq!(of("/usr/bin/python3", "python3 -uX a.py"), INLINE);
        assert_eq!(of("/usr/bin/perl", "perl -wMx a.pl"), INLINE);
        assert_eq!(of("/usr/bin/ruby", "ruby -wrx a.rb"), INLINE);
        assert_eq!(of("/usr/bin/bash", "bash -eo pipefail a.sh"), INLINE);
        assert_eq!(of("/usr/bin/python3", "python3 -uB /a.py"), file("/a.py"));
    }

    fn env_of(exe: &str, vars: &[&[u8]]) -> Option<String> {
        risky_env(exe, vars.iter().copied())
    }

    /// A variable that loads code or changes what runs makes the client
    /// "can't tell", one family at a time.
    #[test]
    fn code_loading_variables_mean_cant_tell() {
        for (exe, var) in [
            ("/usr/bin/node", "NODE_OPTIONS"),
            ("/usr/bin/node", "NODE_PATH"),
            ("/usr/bin/node", "NODE_REPL_EXTERNAL_MODULE"),
            ("/usr/bin/node", "NODE_PRESERVE_SYMLINKS"),
            ("/usr/bin/node", "NODE_PRESERVE_SYMLINKS_MAIN"),
            ("/usr/bin/perl", "PERL5OPT"),
            ("/usr/bin/perl", "PERL5LIB"),
            ("/usr/bin/perl", "PERLLIB"),
            ("/usr/bin/ruby", "RUBYOPT"),
            ("/usr/bin/ruby", "RUBYLIB"),
            ("/usr/bin/bash", "BASH_ENV"),
            ("/bin/sh", "ENV"),
            ("/usr/bin/bash", "SHELLOPTS"),
            ("/usr/bin/bash", "BASHOPTS"),
            ("/usr/bin/bash", "PS4"),
            ("/usr/bin/dash", "PS4"),
            ("/usr/bin/zsh", "ZDOTDIR"),
            ("/usr/bin/python3.12", "PYTHONPATH"),
            ("/usr/bin/python3", "PYTHONSTARTUP"),
            ("/usr/bin/python3", "PYTHONHOME"),
            ("/usr/bin/python3", "PYTHONINSPECT"),
            ("/usr/bin/python3", "PYTHONUSERBASE"),
            ("/usr/bin/python3", "PYTHONWARNINGS"),
            ("/usr/bin/python3", "PYTHONBREAKPOINT"),
            ("/usr/bin/python3", "PYTHONPYCACHEPREFIX"),
            ("/usr/bin/python3", "PYTHONPLATLIBDIR"),
        ] {
            let set = format!("{var}=x");
            let vars: [&[u8]; 2] = [b"HOME=/home/m", set.as_bytes()];
            assert_eq!(
                env_of(exe, &vars),
                Some(format!("{var} is set")),
                "{exe} {var}"
            );
        }
        // Exported bash functions, whatever they're called.
        let f: &[u8] = b"BASH_FUNC_ls%%=() {  /tmp/x; }";
        for exe in ["/usr/bin/bash", "/bin/sh", "/usr/bin/zsh"] {
            assert_eq!(
                env_of(exe, &[f]),
                Some("A BASH_FUNC_\u{2026} variable is set".into()),
                "{exe}"
            );
        }
    }

    /// The loader's variables count for every program, plain ones too.
    #[test]
    fn loader_variables_mean_cant_tell_for_any_program() {
        for var in ["LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT"] {
            for exe in ["/opt/agent", "/usr/bin/python3", "/usr/bin/bash"] {
                let set = format!("{var}=/tmp/x.so");
                assert_eq!(
                    env_of(exe, &[set.as_bytes()]),
                    Some(format!("{var} is set")),
                    "{exe} {var}"
                );
            }
        }
    }

    /// Values are matched as bytes: one that isn't text still counts, and
    /// a name that isn't text can't be told from a watched one.
    #[test]
    fn variables_that_arent_text_mean_cant_tell() {
        let cases: &[(&str, &[u8], &str)] = &[
            (
                "/usr/bin/python3",
                b"PYTHONPATH=/tmp/\xff",
                "PYTHONPATH is set",
            ),
            (
                "/opt/agent",
                b"LD_PRELOAD=/tmp/\xff.so",
                "LD_PRELOAD is set",
            ),
            (
                "/opt/agent",
                b"LD_\xff=x",
                "An environment variable's name isn't text",
            ),
        ];
        for (exe, entry, why) in cases {
            assert_eq!(
                env_of(exe, &[b"HOME=/home/m", entry]).as_deref(),
                Some(*why)
            );
        }
    }

    /// Empty counts as unset, and another family's variables don't count.
    #[test]
    fn empty_and_unrelated_variables_are_fine() {
        assert_eq!(env_of("/opt/agent", &[b"LD_PRELOAD="]), None);
        assert_eq!(env_of("/usr/bin/node", &[b"NODE_OPTIONS="]), None);
        assert_eq!(env_of("/opt/agent", &[b"NODE_OPTIONS=-r x"]), None);
        assert_eq!(env_of("/usr/bin/python3", &[b"RUBYOPT=-rx"]), None);
        assert_eq!(env_of("/usr/bin/python3", &[b"PATH=/usr/bin"]), None);
        assert_eq!(
            env_of("/usr/bin/python3", &[b"NOEQUALS", b"HOME=\xff"]),
            None
        );
    }

    /// More programs that run scripts or commands given as arguments are
    /// never remembered, matched by their whole name first (perl6 is
    /// Raku, not perl; m4 isn't "m").
    #[test]
    fn script_runners_are_never_remembered() {
        for name in [
            "rbash",
            "oksh",
            "yash",
            "posh",
            "lksh",
            "loksh",
            "raku",
            "perl6",
            "rakudo",
            "dart",
            "mono",
            "ocaml",
            "runghc",
            "runhaskell",
            "ghci",
            "swipl",
            "clisp",
            "gforth",
            "bc",
            "dc",
            "m4",
            "make",
            "gdb",
            "lldb",
            "vim",
            "nvim",
            "emacs",
        ] {
            let k = of(&format!("/usr/bin/{name}"), &format!("{name} /a/t.x"));
            assert_eq!(k, never(name), "{name}");
        }
    }

    /// A relay is known by its family too.
    #[test]
    fn relays_are_matched_by_family() {
        for name in [
            "nc6",
            "ncat-7",
            "socat2",
            "socat-1.8",
            "nc.openbsd",
            "websocat_amd64",
        ] {
            assert_eq!(
                of(&format!("/usr/bin/{name}"), &format!("{name} x")),
                Kind::Relay,
                "{name}"
            );
        }
        for name in ["ncdu", "socatx", "curlie"] {
            assert_ne!(of(&format!("/usr/bin/{name}"), name), Kind::Relay, "{name}");
        }
    }
}
