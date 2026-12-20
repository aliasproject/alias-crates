# alias-automation

Lets an agent or a test use an app as a person does, through a local socket: read the screen tree, run actions by name, send input, take screenshots and read the app's state. It's off unless a person or a test session turns it on, only the same user's programs can connect, and automation can never grant itself access.

[automation.md](automation.md) is the protocol, the safety rules and what each app has to do. `schema/v1/` has the messages as JSON Schemas.

| Part | What's in it | Feature |
|---|---|---|
| The core | The messages and their JSON, who a client is from its command line, the approvals file, the log's lines, screenshots, the screen tree, the test clock. No dependencies, on any platform. | |
| `server` | The Linux socket: who is on the other end (through a pidfd), approvals, limits, the log file. Needs `rustix`. | `server` |
| `testing` | A stand-in app, and a throwaway session with its own home and a headless Weston. | `test-support` |

The app keeps its own actions, screen tree, drawing, approval prompt and badge, and hands them over through `host::Host`. No UI toolkit is needed or assumed.

## Use

```toml
[dependencies]
alias-automation = { git = "https://github.com/aliasproject/alias-crates", tag = "alias-automation-v0.2.0", features = ["server"] }

[dev-dependencies]
alias-automation = { git = "https://github.com/aliasproject/alias-crates", tag = "alias-automation-v0.2.0", features = ["server", "test-support"] }
```

Implement `host::Host`, then after the first frame:

```rust,ignore
let mut server = Server::start(&Options {
    app: "my-app",
    title: "My App",
    version: env!("CARGO_PKG_VERSION"),
    headless,
    config,
    prompt_arming: Duration::from_millis(500),
})?;
// In the event loop: wait on server.fd(), then
server.ready(&mut host);
// After a person's input, which may have answered the prompt, and while
// server.settling(), after each frame and when pending work ends:
server.tick(&mut host);
```

`tests/session.rs` is a whole example: an app, a headless session, and a client driving it.

## Tests

```sh
cargo test -p alias-automation --all-features
```

The session tests need `weston`. Without it they say so and pass, unless `ALIAS_NEED_WESTON` is set, as in CI.
