# alias-crates

General-purpose Rust crates shared by Alias Project's apps: one Cargo workspace, one crate per folder under `crates/`, MIT licence.

Each crate here replaces code that several apps had copied, so a fix (a contrast check, the path to the desktop's theme) reaches every app that takes the new tag.

## Crates

- [`alias-automation`](crates/alias-automation): agent control of an app through a local socket.

None released yet. Planned, in order: `design-gen` (the design-token generator), `alias-color` (colour math and WCAG contrast) and `alias-desktop` (finding and watching the system theme, text size, XDG paths).

## Rules

- **Depend on a tag, never a branch.** Each crate is tagged on its own, as `<crate>-v<version>` (`alias-color-v0.1.0`, `design-gen-v2.3.0`). An app's `Cargo.lock` then pins the commit, and moving to a new version is a deliberate change.

  ```toml
  [dependencies]
  alias-color = { git = "https://github.com/aliasproject/alias-crates", tag = "alias-color-v0.1.0" }
  ```

- **General-purpose code only.** Token generation, colour and contrast, theme and text size, paths, agent automation. Nothing here is one product's own logic, names a private product, or holds a secret: OAuth client IDs, keys and tokens stay in each app's own config.
- **Shared private code goes in `alias-crates-private`,** a separate private repo created only when it's first needed. Only private apps may depend on it. A public app never does, or it stops building for anyone else.
- **Toolkit-neutral.** No GPUI, Qt or other UI toolkit in any crate for now. Each app keeps a thin adapter, so an app's toolkit upgrade never waits on this repo.
- **Each app stays buildable alone.** A git dependency plus `Cargo.lock` needs only network access to GitHub. Offline builds run `cargo fetch` first.

## Working on a crate and an app together

Point the app at a local checkout for one command, without committing anything:

```sh
cargo --config 'patch."https://github.com/aliasproject/alias-crates".alias-color.path="../alias-crates/crates/alias-color"' build
```

## Releases

- Versions are semver, per crate. A breaking change before 1.0 bumps the minor version (`0.1` to `0.2`), and its CHANGELOG entry lists what each app must change.
- Every change to a crate adds a line to that crate's `CHANGELOG.md`.
- After a crate's release PR merges, tag the merge commit on `main` and push the tag:

  ```sh
  git tag -a alias-color-v0.1.0 -m "alias-color 0.1.0" <merge-commit>
  git push origin alias-color-v0.1.0
  ```

- Then move each app to the new tag, one PR per app.

## Crate conventions

The same layout in every crate, so people and agents find things in the same place. `cargo xtask conformity` checks them, and CI runs it.

- **Start a crate with `script/new-crate <name>`.** Names are lowercase words joined by hyphens, and start with `alias-` (`alias-color`). `design-gen` keeps the name it already has in every app.
- **The library root is named after the crate:** `[lib] path = "src/alias_color.rs"`, never `src/lib.rs`.
- **No `mod.rs`.** A module `foo` with children is `foo.rs` next to a `foo/` folder.
- **`edition`, `license` and `publish = false` come from `[workspace.package]`** (`edition.workspace = true`). Each crate keeps its own `version`.
- **One version table.** Every third-party dependency is declared once, in the root `[workspace.dependencies]`. Crates write `serde.workspace = true` (adding `features` or `optional` as needed), never a version of their own.
- **Shared lints.** Every crate has `[lints] workspace = true`. The table is in the root `Cargo.toml` and, for apps to copy, in `lints.toml`; the two must match. `clippy.toml` bans `SystemTime::now` (read the time through a clock seam, so tests can fix it) and `std::thread::sleep` (wait on an event instead).
- **A README.md and a CHANGELOG.md** in every crate.
- **Test fakes behind a `test-support` feature,** so release builds never contain them. Apps turn it on in `[dev-dependencies]`.

`tooling/xtask` holds the repo's own checks (`cargo xtask conformity`). It follows the same rules except that it's a binary, never tagged or depended on.

## CI

GitHub-hosted runners (this repo is public, and the home runners take private repositories only): `cargo fmt`, `cargo clippy -D warnings`, `cargo test`, `cargo xtask conformity`, `cargo shear` (unused dependencies) and `cargo deny check` (licences, advisories, sources). Both Clippy and the tests run twice, with each crate's default features and with all of them. Nothing needs a GPU or a desktop: tests that need a display run in a headless Weston, as the runner's ordinary user.

## Licence

MIT. See [LICENSE](LICENSE).
