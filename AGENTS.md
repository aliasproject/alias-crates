# Working in alias-crates

Read README.md first: its "Rules" and "Crate conventions" sections apply to every change. In short:

- This repo is public. Never add a secret, a private product's name, or one product's own logic. Shared private code belongs in `alias-crates-private`.
- No UI toolkit (GPUI, Qt) in any crate.
- New crate: `script/new-crate alias-<name>`. Library root `src/<crate_name>.rs`, no `mod.rs`, no `src/lib.rs`.
- New dependency: add it once to the root `[workspace.dependencies]`, then `x.workspace = true` in the crate.
- Every crate: `[lints] workspace = true`, a README.md and a CHANGELOG.md. Add a CHANGELOG line with every change.
- Test fakes go behind the crate's `test-support` feature.
- Tests never read the live desktop: pass paths in, or point `HOME` and the XDG variables at a scratch folder. Never override `XDG_RUNTIME_DIR` for a GUI.
- Don't read the time with `SystemTime::now` or wait with `std::thread::sleep` (clippy.toml bans both). Allow one only on the item that needs it, with a comment saying why.

Before pushing, run what CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo xtask conformity
cargo shear
cargo deny check
```

Tags (`<crate>-v<version>`) are made after a release PR merges, never on a branch.
