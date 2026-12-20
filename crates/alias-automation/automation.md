# Automation

An agent or a test can use an app as a person does, through a Unix socket: read the screen tree, run actions by name, send input, take screenshots and read the app's state. This is the protocol (version 1), how programs are let in, and what each app has to do. `my-app` stands for the app throughout.

`schema/v1/` has the messages as JSON Schemas, and a test checks every example here against them.

**What it protects against.** The socket starts from "what if the wrong program finds it?": a stray script, a relay, another user. It isn't a wall against hostile code that already runs as the user.

## The socket

- **Where:** `$XDG_RUNTIME_DIR/<app>-<pid>.sock`, one per running instance. There's no network listener.
- **When:** bound when the app calls `Server::start`, which should be after the first frame, so start-up doesn't pay for it. It's made only when `$XDG_RUNTIME_DIR` is this user's and mode 0700. The socket is 0600: bound under a temporary name, made 0600, then renamed into place without replacing anything (`RENAME_NOREPLACE`). A socket another instance listens on at the same path (one in another pid namespace, say) is never replaced: automation stays off for this run. On exit the socket is removed only if the file at its path is still the one bound, by device and inode.
- **Stale sockets:** a socket left by an instance that was killed is removed when the next instance binds: only files named as the app's, that are sockets and owned by this user, and only when a connect to them is refused. One that accepts belongs to a live instance and is left alone; that instance drops the check's connection without asking anyone.
- **Who may connect:** only this user (`SO_PEERCRED`'s uid). Another user's connection is closed without a word.
- **Off by default.** A normal run binds the socket only when the config (below) says `enabled = true`; a missing file or line means no socket at all. An app's setting for it writes that line, and takes a person's input only. A test session (`--headless --config <scratch>`) is on unless its scratch config says `enabled = false`.
- **Cost:** none while idle. The listener and its clients sit in one epoll set, whose fd the app adds to its own event loop, and wake it only when a client does something. The one timer (prompt arming, identity and waiting deadlines, accept back-off) is set only while one of those is pending.
- **Identity off the UI thread:** who a new client is gets read from `/proc`, which can block, so a short-lived worker thread per new connection reads it (at most 4, counted with the clients). The client waits, unanswered, until then; if it takes over 3 seconds it's refused. A peer that hangs up before it's identified isn't asked about; one that only half-closes is.

## First connection

The first time a program connects, the app asks **"Allow <program> to control My App?"**. Only a person can answer, with the keyboard or the pointer. The app draws the prompt, and its side of the rules is this: focus starts on Deny; Tab or the arrows move between Deny and Allow, Enter or Space answers, Escape denies. Input from automation never reaches the prompt, or anything behind it while it's up.

- **Arming delay:** for a time the app sets (`Options::prompt_arming`; use 500 ms) after the prompt appears, every key and pointer event to it is ignored, so a click or key meant for what was there before can't answer it. After that, a press counts only on the button a pointer motion moved onto, and only a release on that same button, with the same mouse button, answers.
- **What the prompt shows:** the program's name and paths, or for inline code the command line. Invisible characters (controls, bidi overrides, zero-width characters, line separators) are taken out, and a visible mark (U+FFFD) shows where. A long command line shows its start and its end with its length, for example `python3 -c: 412 characters: \`import socket…app.drive()\``, and the detail wraps over up to four lines, keeping the first and last; it's never cut to its start alone.

How a program is known:

- **Executable:** its path, device and inode, read through a pidfd at connect time (`SO_PEERPIDFD`), so a reused pid can't stand in for it, and a binary replaced by a new file is asked about again. An in-place edit keeps the inode and isn't noticed. On a kernel without `SO_PEERPIDFD` (before 6.5) the fallback is `pidfd_open` on the pid `SO_PEERCRED` reports; the pid could have been reused in between, so an identity read that way is never remembered: the person is asked every time. Without `pidfd_open` either (before 5.3), the client is refused.
- **Interpreters and shells whose scripts are remembered:** python (`python3`, `python3.12`…), node (and `nodejs`), perl, ruby, bash, sh, dash and zsh. Their identity is the interpreter plus the script its command line names, both by path, device and inode. The prompt names the script. Approving one script never approves the interpreter.
- **Every other interpreter is asked every time,** never remembered and never pre-approved, script or not. Their command lines have too many ways to load other code to be read for sure (`php -f t.php -d auto_prepend_file=…`, `expect -f t.exp -c …`, `java -cp`, `deno --preload`). That covers pypy, ipython, uv and uvx, pipx, tsx and ts-node, deno, bun, npx, npm, pnpm, yarn, corepack, fish, ksh, mksh, ash, csh, tcsh, elvish, nu, xonsh, pwsh, php, expect, tclsh, wish, awk, gawk, mawk, nawk, lua, luajit, R, Rscript, julia, java, jshell, kotlin, groovy, scala, dotnet, guile, racket, sbcl, escript, elixir, gjs, qjs, osascript, rbash, oksh, loksh, yash, posh, lksh, raku, perl6, rakudo, dart, mono, ocaml, runghc, runhaskell, ghci, swipl, clisp and gforth, programs that run scripts or commands given as arguments (bc, dc, m4, make, gdb, lldb, vim, nvim, emacs), node running npx, npm, pnpm, yarn, corepack, tsx or ts-node, and any name that starts like an interpreter's and goes on with something other than a letter (`python3-dbg`, `node_22`). A trailing version is ignored (`gawk-5.3.0`, `php8.3`, `node22`), after the whole name is checked (so `perl6` is Raku, not perl). The prompt says why: "php scripts can't be remembered, so you'll be asked each time."
- **Absolute paths only:** a script is remembered only when the command line names it by an absolute path. A relative path depends on a working directory the process can change, so it's asked about every time, and the prompt says to run it by its absolute path to have it remembered. A path under `/dev/fd`, `/proc` or `/dev/stdin` names an open file, not a file on disk: asked every time.
- **Read once, checked twice:** the executable and command line are read, then the environment and the script, then the executable and command line again. If they changed (the process exec'd) or the process is gone, the connection is refused.
- **Options are allow-listed:** for each remembered interpreter only the options known to take no value and to load no code are passed over (`python3 -u`, `node --no-warnings`, `bash -e`…). Any other option, including an unknown one or one in a cluster, may take the script's place or load code of its own (`node -r`, `ruby -r`, `perl -M`, `python3 -X`, `bash --rcfile`), so the client is asked about every time and never remembered. So is `-o pipefail`, which takes a value. `--` ends the options, and the script is the word after it.
- **The environment is checked too:** the environment is read with the executable and command line, before they're read again, and matched as bytes. If a variable that loads code or changes what runs is set to anything but empty (whether or not its value is valid UTF-8), or a variable's name isn't valid UTF-8, the client is asked every time, never remembered and never pre-approved, and the prompt says why ("NODE_OPTIONS is set, so you'll be asked each time."). For every program: `LD_PRELOAD`, `LD_LIBRARY_PATH`, `LD_AUDIT`. Per interpreter: node `NODE_OPTIONS`, `NODE_PATH`, `NODE_REPL_EXTERNAL_MODULE`, `NODE_PRESERVE_SYMLINKS`, `NODE_PRESERVE_SYMLINKS_MAIN` (node has no loader variable of its own: loaders and preloads come through `NODE_OPTIONS`); perl `PERL5OPT`, `PERL5LIB`, `PERLLIB`; ruby `RUBYOPT`, `RUBYLIB`; the sh family `BASH_ENV`, `ENV`, `BASH_FUNC_*` (exported functions), `SHELLOPTS`, `BASHOPTS`, `PS4`, `ZDOTDIR`; python `PYTHONPATH`, `PYTHONSTARTUP`, `PYTHONHOME`, `PYTHONINSPECT`, `PYTHONUSERBASE`, `PYTHONWARNINGS`, `PYTHONBREAKPOINT`, `PYTHONPYCACHEPREFIX`, `PYTHONPLATLIBDIR`. An environment that can't be read (or is over 256 KiB) counts the same. `cargo test` sets `LD_LIBRARY_PATH`, so a harness run under it is asked every time; run it with that variable unset to have it remembered or pre-approved.
- **Out of scope:** `HOME` and what lives under it. User site-packages, `~/.zshenv` and other rc files are the user's own files, and code that can write them already runs as the user. None of the remembered interpreters reads code from the working directory when it runs a script named by an absolute path: python puts the script's folder on its path, not the working directory; node resolves modules from the script's folder; bash, sh and dash read no startup file when running a script (`BASH_ENV` and `ENV` are checked); zsh reads `.zshenv` from `ZDOTDIR` or the home folder (`ZDOTDIR` is checked); perl dropped `.` from `@INC` in 5.26; ruby loads nothing from it unless told to (`RUBYOPT`, checked).
- **A deleted executable** (replaced or removed since the process started) is asked about every time, never remembered. Its name without " (deleted)" still decides whether it's a relay, so a deleted nc is still refused.
- **Another filesystem view:** a process in another mount namespace, or under another root (`/proc/<pid>/root` isn't this process's root by device and inode), names paths that aren't the files read here. It's asked about every time, and so is one whose namespace or root can't be read.
- **Best effort:** the environment, option, namespace and deleted-executable checks are hardening against surprises, such as a harness run with `NODE_OPTIONS` set, not a wall against code already running as the user. Such code can change its own environment after it starts, preload a library and then clear the variable, or exec a remembered script with its own arguments, and none of that is in scope.
- **No script file** (`-c`, `-e`, `-m`, stdin, a REPL, or a command line too long to read whole): asked every time, never remembered. The prompt shows the command line and says so.
- **Relays** (socat, nc, ncat, netcat, curl, websocat, ssh, systemd-socket-proxyd, busybox, toybox) are refused: they would pass the socket on to callers nobody can see. Names are matched on the executable's file name, by family too (`nc6`, `ncat-7`, `socat2`).
- **The app's own command line tool** (a client whose executable has the app's name, such as `my-app ctl …`) does what any caller tells it, so it's asked about every time. A headless run may pre-approve it.
- A program a person denies isn't asked about again until the app restarts. One Deny answers every client waiting with the same command line.
- **Three denials pause requests:** after 3 denials in a run, every client that isn't already approved is refused without a prompt until the app restarts, with the reason in its `refused` state. The pause is logged once, and the badge says so. Approved programs still connect.

This guards against programs the user didn't expect. It is not a wall against hostile code already running as the user, which can edit an approved file in place, attach to an approved process, or copy a relay, or the app itself, under a new name.

Until a person answers, a client gets only `{"state":"waiting","version":1}`: nothing it sends is read. An answer applies only to the prompt it was given on: if that client leaves before the answer is applied, the answer is dropped, never passed to the next client's prompt. Key repeat covers only Tab and the arrow keys, which only move focus on the prompt, so a held key can never answer it.

## The config: `$XDG_CONFIG_HOME/<app>/automation.toml`

A strict subset of TOML, read when the socket is bound. The app only appends to it, after a person allows a program, so edits and comments stay. The socket never writes it.

```toml
enabled = true                  # on; false: off. Missing: off, except in a test session

[[approved]]                    # appended by the app; delete the block to revoke
program = "/usr/bin/python3.12"
device = 66306
inode = 1311943
script = "/path/to/agent.py"   # interpreters only
script_device = 66306
script_inode = 1442001
```

Revoking a program: delete its `[[approved]]` block. The file is limited to 1 MiB and 256 entries.

`enabled` fails closed: any line naming it, anywhere in the file (after a block too), that isn't `enabled = true` turns automation off. `enabled = true` turns it on only at the top of the file, before the first table; inside a table it's reported and ignored. A value that can't be read (`enabled = maybe`, `enabled false`) is reported on stderr and also turns it off.

## Test sessions

```sh
my-app --headless --config /path/to/scratch.toml
```

- The config is a scratch one that exists. It's refused when it resolves to the real config by any route: its path, `..`, a symlink or a hard link, checked against `$XDG_CONFIG_HOME`, `$HOME/.config` and the passwd home's `.config`.
- In this mode the app never asks: a client whose path is listed in a `[[preapproved]]` block is let in, every other one is refused. The path is the executable's, or for an interpreter its script's (by path only, since test binaries are rebuilt). Inline code can't be pre-approved. Nothing is written to the config.
- The real config never pre-approves: `[[preapproved]]` is read only in this mode.

```toml
[[preapproved]]
path = "/path/to/harness"
```

**The clock:** `ALIAS_FAKE_NOW=2026-12-08T18:50:00Z` starts a headless run with the wall clock stopped there (the app calls `clock::fix_from_env`), and the `clock` request moves it. It sets only the time of day: delays and time-outs run as usual. The app reads the time of day from `clock::now` everywhere, so nothing slips past a test.

Run it inside a nested `weston --backend=headless` with a scratch `HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME` and `XDG_RUNTIME_DIR`, so nothing touches the desktop or the real files. `testing::session` (feature `test-support`) does exactly that, and `tests/session.rs` is the worked example.

## The protocol

One JSON object per line each way, UTF-8, `\n`-terminated (a trailing `\r` is ignored). A client reads its state first, then calls `ping`, and sends only what `caps` lists. The app refuses a request or key it doesn't know. A client ignores keys it doesn't know in an answer, so answers can gain them within a version.

```json
{"state":"approved","version":1}
{"id":1,"cmd":"ping"}
{"id":1,"ok":true,"version":1,"state":"approved","app":"my-app","app_version":"1.2.3","caps":["actions","run","tree","screenshot","input","settle","state"],"headless":false}
{"id":2,"cmd":"run","action":"page.open","arg":7}
{"id":2,"ok":true,"ran":true}
{"id":3,"cmd":"run","action":"page.burn"}
{"id":3,"ok":false,"error":"no action \"page.burn\""}
```

### State messages

Sent by the app, unasked, when a client's state changes.

| Message | Meaning |
|---|---|
| `{"state":"approved","version":1}` | Requests are answered from now on. |
| `{"state":"waiting","version":1}` | The prompt is up (or queued behind another client's). Nothing is read until it's answered. |
| `{"state":"denied","version":1}` | A person said no. The connection closes. |
| `{"state":"refused","version":1,"reason":"too many clients"}` | Refused without asking: a relay, a 5th client, a program denied earlier in this run, requests paused after 3 denials, not pre-approved in a headless run, the peer couldn't be identified (or not within 3 s), or automation stopped because its log can't be written. The connection closes. |

### Requests

Every request is an object with `"cmd"` and, optionally, `"id"`: a whole number echoed in the answer. Unknown keys are refused.

| `cmd` | Other keys | What it does |
|---|---|---|
| `ping` | | The protocol's `version`, the `app`, its `app_version`, whether it's a `headless` run, and what it can be asked, `caps`: `actions`, `run`, `tree`, `screenshot`, `input` (every input request below), `settle`, `state` if the app has it, and `clock` in a headless run. |
| `actions` | | Every action: its `name`, whether it takes an index (`arg`), and whether it works yet (`available`). |
| `run` | `action`, `arg` (a whole number, for an action that takes one) | Runs an action by name, through the same list keyboard shortcuts and clicks use. `ran` is false when it isn't available now. |
| `state` | | What the app is doing, in one short object (`state`) that follows the app's own `schema`. Nothing secret or typed is in it. |
| `clock` | `set`, a UTC time like `"2026-12-08T18:50:00Z"` (that form only), or `advance_ms`, a whole number up to ten years | Stops the wall clock at that time, or that much later than it is now. Answers with its new time, `now`. Only in a headless run. |
| `settle` | `timeout_ms`, a whole number up to 60000 (default 5000) | Answers once the app has drawn its last change and finished the work it started, or once that time has passed: `settled` says which, and `waited_ms` how long it took. Use it between steps instead of sleeping. Nothing more from this client is read until it's answered, so answers stay in order; a client that hangs up meanwhile is dropped, and what it sent after `settle` isn't run. Not logged: it reads and changes nothing. |
| `tree` | | The screen tree (below). |
| `screenshot` | `format`: `"rgba"` (default) or `"png"` | The app's own drawing (below). |
| `move` | `x`, `y` | Pointer motion. |
| `press`, `release` | `x`, `y`, `button`: `"left"` (default), `"right"`, `"middle"`; `press` also takes `count` | A button. `count` (1, the default, to 3) is the press's click count, as a person's second or third press of a double or triple click has it. |
| `click` | `x`, `y`, `button`, `count` | A move, then a press and a release `count` times (1, the default, to 3), the presses counting up: 2 is a double click, 3 a triple click. |
| `scroll` | `x`, `y`, `dy` | Scrolling in logical pixels; positive moves the content up. |
| `leave` | | The pointer leaves the window. |
| `key` | `key`, `mods` | One key press. `key` is `Tab`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `Enter`, `Space`, `Escape`, `Backspace`, `Delete`, or one character (letters in either case are the letter's key, and `" "` is Space). `mods` is a list of `"ctrl"`, `"shift"`, `"alt"`, `"logo"`. |
| `text` | `text` (up to 4096 characters) | A key press per character: capitals are Shift and the letter, `\n` is Enter, `\t` is Tab, space is Space; other control characters type nothing. |

Positions are logical pixels from the window's top left, the same units as the tree's bounds. Input goes through the handling a person's input gets, marked as coming from automation, and answers with the actions it set off, `ran`. Input that the app passes on to another machine (a remote desktop, a terminal) sets off none, and the log only counts it.

```json
{"id":4,"cmd":"click","x":120.5,"y":80,"count":2}
{"id":4,"ok":true,"ran":[]}
{"id":5,"cmd":"key","key":"n","mods":["ctrl"]}
{"id":5,"ok":true,"ran":["page.next"]}
{"id":6,"cmd":"text","text":"Hello"}
{"id":6,"ok":true,"ran":[]}
{"id":7,"cmd":"actions"}
{"id":7,"ok":true,"actions":[{"name":"page.next","arg":false,"available":true},{"name":"page.open","arg":true,"available":true}]}
{"id":8,"cmd":"state"}
{"id":8,"ok":true,"schema":"my-app.state/1","state":{"pages":7,"now":"2026-12-08T18:50:00Z"}}
{"id":9,"cmd":"clock","advance_ms":60000}
{"id":9,"ok":true,"now":"2026-12-08T18:51:00Z"}
{"id":12,"cmd":"settle","timeout_ms":2000}
{"id":12,"ok":true,"settled":true,"waited_ms":18}
```

While the approval prompt is up, `run` and every input request are refused. Reading (`tree`, `screenshot`, `actions`, `ping`, `state`) still works. A refused request leaves the connection open.

### The screen tree

Parents come before their children. Each node:

| Key | |
|---|---|
| `role` | `window`, `navigation`, `main`, `heading`, `text`, `button`, `list`, `listitem`, `dialog`, `status`, `textfield` (its label is its name, its `value` what's typed in it), `password`, `checkbox`, `remotedesktop` (another machine's picture; keys go there while it has focus) |
| `label` | Its accessible name. Blank for a password field or any secret node, always. |
| `bounds` | `[x, y, w, h]` in logical pixels. |
| `visible`, `focusable`, `focused`, `current`, `enabled` | As the accessibility layer sees them. `enabled` is whether its action can run. |
| `hardware_only` | Only a person can press it: the approval prompt, and anything else that grants access. |
| `secret` | Its text is a secret (a password field): its label is blank, and screenshots paint it over. |
| `value` | A text field's text. Never on a password field or any secret node. |
| `caret` | A focused text field's caret, in characters from the start (0 is before the first). A password field's too: a place among its marks. |
| `selection` | A focused text field's selection, `[start, end]` in characters, when there is one; the caret is at one end. |
| `action`, `arg` | The action it runs, by name, and its argument. |
| `checked` | Whether a check box is ticked. |
| `parent` | The parent's index. |

```json
{"id":10,"cmd":"tree"}
{"id":10,"ok":true,"nodes":[{"role":"window","label":"My App","bounds":[0,0,1280,800],"visible":true,"focusable":false,"focused":false,"current":false,"enabled":true,"hardware_only":false,"secret":false},{"role":"button","label":"Next page","bounds":[12,40,120,32],"visible":true,"focusable":true,"focused":false,"current":false,"enabled":true,"hardware_only":false,"secret":false,"action":"page.next","parent":0}]}
```

It's the same tree the app's accessibility layer serves, and it's built only when asked for.

### Screenshots

A JSON line, then exactly `bytes` bytes:

```json
{"id":11,"cmd":"screenshot","format":"png"}
{"id":11,"ok":true,"format":"png","width":1280,"height":800,"scale":1,"bytes":4096944}
```

- `rgba`: 8 bits a channel, rows packed, top row first. `width` and `height` are buffer pixels: logical size × `scale`.
- `png`: an RGBA PNG with uncompressed deflate, about as large as raw.

It's the app drawn whole into a new buffer at that moment, so it doesn't depend on which buffer the compositor holds. Password fields are painted over.

## Limits

Every buffer is bounded and every socket is non-blocking, so a slow or hostile client can't stall the UI or grow its memory without limit:

| Limit | Value | Past it |
|---|---|---|
| Clients at once, approved or waiting | 4 | Refused at once. |
| Clients waiting for approval at once | 2, so 2 places stay free for approved programs | Refused at once. |
| Waiting behind another client's prompt | 30 s | Refused. The client being asked about waits as long as the person takes. |
| No progress writing queued answers | 30 s | Closed. The deadline is set only while answers are held up by a full socket, so an idle client sets no timer. |
| A request line, newline included | 64 KiB | An error, then the connection closes. |
| Read from one client per wake | 64 KiB | The rest is read on the next wake, after other sources. |
| Connections accepted per wake | 16 | The rest on the next wake. |
| Queued answers per client | 1 MiB | The client's requests aren't read until it reads its answers. One screenshot can sit on top, so a client holds at most 1 MiB plus one screenshot (33 MB at 3840×2160). |
| Typed text per request | 4096 characters | An error. |
| JSON nesting | 8 levels | An error. |
| Keys per JSON object | 64 | An error. |
| Identity workers | 4, counted with the clients | Refused at once. |
| Identity read time | 3 s | Refused; the worker keeps its place until it ends. |

JSON is read strictly: no leading zeros, a digit after any point and in any exponent, and `\u` takes exactly four hex digits.

Answering a screenshot briefly holds two images (the drawn buffer and its RGBA copy, then the RGBA copy and its PNG; the PNG's stored blocks are written straight into it, with no other buffer), so with every client's screenshot queued the peak is about five images (165 MB at 3840×2160).

After an accept error (out of file descriptors, say) the listener leaves the epoll set for 250 ms, or until a client closes, so it can't spin the loop. A client that half-closes (shuts down writing) after sending its requests gets its state line and every answer, whether it half-closed while being identified, while waiting for approval or once approved: only a full hang-up counts as gone.

## The log

`$XDG_STATE_HOME/<app>/automation.log` (else `~/.local/state/…`), 0600: one JSON object per line, for each connection, approval, denial, refusal, disconnection, action, gesture, read and refused request:

```json
{"time":"2026-12-08T18:50:00Z","pid":4242,"client":"/usr/bin/python3.12 /path/to/agent.py","event":"run","message":"ran page.next","action":"page.next","ran":true}
```

`time` is UTC, `pid` the instance that wrote it, `client` the client's paths, and `message` what happened in words. `event` is one of `connected`, `approved` (`remembered`: whether this yes was stored), `denied`, `refused` (`times`, for a count of the ones left out), `disconnected`, `run` (`action`, `ran`), `input` (`action` and `ran`, if it set one off), `session_input` (`events`), `read` (`what`), `clock` (`now`, the time it was set to), `paused` and `request_refused`. When it would pass 1 MiB it moves to `automation.log.1`, replacing the one before.

- **Several instances:** each line is written whole to a file opened for appending (O_APPEND). Only one instance rotates at a time: it holds an advisory `flock` on the log while it does, and another that finds the lock held skips rotating. An instance whose file was rotated by another writes its next line to the new file.

- **Passwords:** focus is checked before every key. Keys into a password field are logged only as a count: no characters, no key names. What's typed into any other field is logged. What goes to another machine the app shows (`session_input`) is only counted, since the app can't tell a password there. Text that tabs into one logs what was typed before the tab, then a count.
- **One entry, one line:** controls, line and paragraph separators (U+2028, U+2029) and format characters such as bidi controls are written as `\u{…}`.
- **Refusals are rate-limited:** one line per refused peer per second, then a count of the ones left out. A peer's entry is dropped once it's a minute old, and its count written, at the next refusal from anyone, or when the app exits. There's no timer for it, so it never wakes an idle app.
- **Fails closed:** if the log can't be written, automation stops for the run: every client is closed, the socket is removed so new connections are refused, and stderr says why. With nowhere for the log at all, the socket isn't started.

## The badge

While an approved client is attached, the app says so on screen ("Automation connected") and in a `status` node in the tree. Once requests are paused after 3 denials, it says that too.

## What each app does

- **Implements `host::Host`:** its actions, tree, drawing and state, where input goes, the approval prompt and the badge. The module's documentation has the safety rules that are the app's side.
- **Starts the server after its first frame,** adds `Server::fd` to its event loop, calls `ready` when it's readable and `tick` after a person's input, and drops the server once `stopped`.
- **Says when it has settled** (`Host::settled`), if it draws later than it changes or does work in the background. While `Server::settling` is true it draws its next frame, and calls `tick` after each frame and when pending work ends. An app that leaves `settled` at its default is always settled, and `settle` answers at once.
- **Refuses automation's input** on every control that grants access, and lists no action that grants it.
- **Reads the time of day** from `clock::now`.
