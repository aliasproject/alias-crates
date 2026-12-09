//! The repo's own checks, run as `cargo xtask <task>` (the alias is in
//! `.cargo/config.toml`).
//!
//! `conformity` fails when a crate breaks the workspace's rules (README,
//! "Crate conventions"):
//!
//! - `edition`, `license` and `publish` come from `[workspace.package]`;
//! - `[lints] workspace = true`, and nothing else in `[lints]`;
//! - every dependency is `x.workspace = true`, so each version is written
//!   once, in the root `[workspace.dependencies]`;
//! - a crate under `crates/` has its own `version`, a README.md and a
//!   CHANGELOG.md, and its library root is named after it
//!   (`src/alias_color.rs`, never `src/lib.rs`);
//! - no `mod.rs` anywhere;
//! - every crate folder is listed in `[workspace] members`;
//! - the root's `[workspace.lints]` is the same table as `lints.toml`, the
//!   copy apps take.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use toml::{Table, Value};

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("conformity") => {
            let root = workspace_root();
            let problems = conformity(&root);
            if problems.is_empty() {
                println!("conformity: every crate follows the rules");
                ExitCode::SUCCESS
            } else {
                for p in &problems {
                    eprintln!("{p}");
                }
                eprintln!(
                    "conformity: {} problem(s); see README.md, \"Crate conventions\"",
                    problems.len()
                );
                ExitCode::FAILURE
            }
        }
        _ => {
            eprintln!("usage: cargo xtask conformity");
            ExitCode::from(2)
        }
    }
}

/// The repo root: two folders up from this crate.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root exists")
}

/// Every rule broken in the workspace at `root`, one line each, naming the
/// file. Empty when all is well.
fn conformity(root: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let read = |path: &Path, problems: &mut Vec<String>| -> Option<Table> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| problems.push(format!("{}: can't read: {e}", path.display())))
            .ok()?;
        text.parse::<Table>()
            .map_err(|e| problems.push(format!("{}: not TOML: {e}", path.display())))
            .ok()
    };

    if let (Some(manifest), Some(lints)) = (
        read(&root.join("Cargo.toml"), &mut problems),
        read(&root.join("lints.toml"), &mut problems),
    ) {
        let ours = manifest.get("workspace").and_then(|w| w.get("lints"));
        let theirs = lints.get("workspace").and_then(|w| w.get("lints"));
        if ours.is_none() || ours != theirs {
            problems.push(
                "Cargo.toml: [workspace.lints] differs from lints.toml; change both together"
                    .into(),
            );
        }
    }

    let mut members: Vec<(PathBuf, bool)> = Vec::new();
    let listed: Vec<String> = read(&root.join("Cargo.toml"), &mut Vec::new())
        .and_then(|m| m.get("workspace")?.get("members")?.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if let Ok(entries) = std::fs::read_dir(root.join("crates")) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        dirs.retain(|dir| {
            let has_manifest = dir.join("Cargo.toml").is_file();
            if !has_manifest {
                problems.push(format!(
                    "crates/{}: a folder with no Cargo.toml; make it a crate with script/new-crate, or move it out of crates/",
                    dir.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
            has_manifest
        });
        for dir in &dirs {
            let rel = format!(
                "crates/{}",
                dir.file_name().unwrap_or_default().to_string_lossy()
            );
            if !listed.contains(&rel) {
                problems.push(format!(
                    "{rel}: not in Cargo.toml's [workspace] members, so nothing builds or tests it"
                ));
            }
        }
        members.extend(dirs.into_iter().map(|d| (d, true)));
    }
    members.push((root.join("tooling/xtask"), false));

    for (dir, shared) in &members {
        let path = dir.join("Cargo.toml");
        let Some(manifest) = read(&path, &mut problems) else {
            continue;
        };
        let name = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        problems.extend(
            manifest_problems(&manifest, *shared)
                .into_iter()
                .map(|p| format!("{name}: {p}")),
        );
        if *shared {
            problems.extend(
                crate_file_problems(dir, &manifest)
                    .into_iter()
                    .map(|p| format!("{name}: {p}")),
            );
            let folder = dir.file_name().unwrap_or_default().to_string_lossy();
            if let Some(p) = name_problem(&manifest, &folder) {
                problems.push(format!("{name}: {p}"));
            }
        }
    }

    for top in ["crates", "tooling"] {
        for file in mod_rs_files(&root.join(top)) {
            problems.push(format!(
                "{}: name the module's file after it (`foo.rs` next to `foo/`), not mod.rs",
                file.strip_prefix(root).unwrap_or(&file).display()
            ));
        }
    }
    problems
}

/// The rules a member's `Cargo.toml` can break on its own. `shared` is true
/// for the crates apps depend on (`crates/*`), false for tooling.
fn manifest_problems(manifest: &Table, shared: bool) -> Vec<String> {
    let mut problems = Vec::new();
    let package = manifest.get("package").and_then(Value::as_table);
    for key in ["edition", "license", "publish"] {
        if !is_workspace(package.and_then(|p| p.get(key))) {
            problems.push(format!("[package] {key} must be `{key}.workspace = true`"));
        }
    }
    if shared
        && package
            .and_then(|p| p.get("version"))
            .and_then(Value::as_str)
            .is_none()
    {
        problems.push(
            "[package] needs its own version: each crate is versioned and tagged on its own".into(),
        );
    }

    let lints = manifest.get("lints").and_then(Value::as_table);
    let only_workspace = lints
        .is_some_and(|l| l.len() == 1 && l.get("workspace").and_then(Value::as_bool) == Some(true));
    if !only_workspace {
        problems.push("[lints] must be exactly `workspace = true`".into());
    }

    let mut tables: Vec<(String, &Table)> = Vec::new();
    for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = manifest.get(kind).and_then(Value::as_table) {
            tables.push((kind.to_string(), t));
        }
    }
    if let Some(targets) = manifest.get("target").and_then(Value::as_table) {
        for (cfg, target) in targets {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = target.get(kind).and_then(Value::as_table) {
                    tables.push((format!("target.'{cfg}'.{kind}"), t));
                }
            }
        }
    }
    for (kind, table) in tables {
        for (dep, spec) in table {
            if !is_workspace(Some(spec)) {
                problems.push(format!("[{kind}] {dep}: declare it in the root [workspace.dependencies] and write `{dep}.workspace = true`"));
            }
        }
    }
    problems
}

/// True for `{ workspace = true, ... }` with nothing that picks a version
/// or a source of its own. Features and `optional` are allowed.
fn is_workspace(value: Option<&Value>) -> bool {
    let Some(table) = value.and_then(Value::as_table) else {
        return false;
    };
    let own_source = ["version", "git", "path", "branch", "tag", "rev", "registry"]
        .iter()
        .any(|k| table.contains_key(*k));
    table.get("workspace").and_then(Value::as_bool) == Some(true) && !own_source
}

/// The files a shared crate must have, and its library root's name.
fn crate_file_problems(dir: &Path, manifest: &Table) -> Vec<String> {
    let mut problems = Vec::new();
    for file in ["README.md", "CHANGELOG.md"] {
        if !dir.join(file).is_file() {
            problems.push(format!("needs a {file}"));
        }
    }
    let Some(name) = manifest
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
    else {
        problems.push("[package] needs a name".into());
        return problems;
    };
    let want = format!("src/{}.rs", name.replace('-', "_"));
    if dir.join("src/lib.rs").exists() {
        problems.push(format!(
            "rename src/lib.rs to {want}, and set `[lib] path = \"{want}\"`"
        ));
    }
    match manifest
        .get("lib")
        .and_then(|l| l.get("path"))
        .and_then(Value::as_str)
    {
        Some(path) if path == want => {
            if !dir.join(&want).is_file() {
                problems.push(format!("[lib] path is {want}, which doesn't exist"));
            }
        }
        Some(path) => problems.push(format!(
            "[lib] path is {path}; name the library root after the crate: {want}"
        )),
        None => problems.push(format!(
            "needs `[lib] path = \"{want}\"`: every shared crate is a library named after itself"
        )),
    }
    problems
}

/// A shared crate's name must be its folder's, so its tag
/// (`<name>-v<version>`) and its folder match.
fn name_problem(manifest: &Table, folder: &str) -> Option<String> {
    let name = manifest
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)?;
    (name != folder).then(|| {
        format!("[package] name is \"{name}\"; name the crate after its folder, crates/{folder}")
    })
}

/// Every `mod.rs` under `dir`, skipping build output.
fn mod_rs_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && entry.file_name() != "target" {
            found.extend(mod_rs_files(&path));
        } else if kind.is_file() && entry.file_name() == "mod.rs" {
            found.push(path);
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Table {
        text.parse().unwrap()
    }

    const GOOD: &str = r#"
[package]
name = "alias-example"
version = "0.1.0"
edition.workspace = true
license.workspace = true
publish.workspace = true

[lib]
path = "src/alias_example.rs"

[dependencies]
toml = { workspace = true, features = ["display"] }

[dev-dependencies]
serde.workspace = true

[target.'cfg(unix)'.dependencies]
rustix = { workspace = true, optional = true }

[lints]
workspace = true
"#;

    #[test]
    fn a_crate_that_follows_the_rules_passes() {
        assert_eq!(manifest_problems(&parse(GOOD), true), Vec::<String>::new());
    }

    #[test]
    fn its_own_version_of_a_dependency_fails() {
        let text = GOOD
            .replace("serde.workspace = true", "serde = \"1\"")
            .replace(
                "rustix = { workspace = true, optional = true }",
                "rustix = { workspace = true, version = \"1\" }",
            );
        let problems = manifest_problems(&parse(&text), true);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems[0].contains("[dev-dependencies] serde"),
            "{problems:?}"
        );
        assert!(
            problems[1].contains("target.'cfg(unix)'.dependencies] rustix"),
            "{problems:?}"
        );
    }

    #[test]
    fn package_fields_and_lints_come_from_the_workspace() {
        let text = GOOD
            .replace("edition.workspace = true", "edition = \"2021\"")
            .replace(
                "[lints]\nworkspace = true",
                "[lints.clippy]\ntodo = \"allow\"",
            );
        let problems = manifest_problems(&parse(&text), true);
        assert!(
            problems.iter().any(|p| p.contains("edition")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("[lints]")),
            "{problems:?}"
        );
    }

    #[test]
    fn a_shared_crate_needs_its_own_version_and_tooling_doesnt() {
        let text = GOOD.replace("version = \"0.1.0\"\n", "");
        assert!(
            manifest_problems(&parse(&text), true)
                .iter()
                .any(|p| p.contains("version"))
        );
        assert_eq!(
            manifest_problems(&parse(&text), false),
            Vec::<String>::new()
        );
    }

    /// A scratch folder under the system's temporary folder, removed when
    /// dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("xtask-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_library_root_is_named_after_the_crate() {
        let s = Scratch::new("libroot");
        s.write("README.md", "");
        s.write("CHANGELOG.md", "");
        s.write("src/alias_example.rs", "");
        assert_eq!(
            crate_file_problems(&s.0, &parse(GOOD)),
            Vec::<String>::new()
        );

        s.write("src/lib.rs", "");
        let problems = crate_file_problems(
            &s.0,
            &parse(&GOOD.replace("src/alias_example.rs", "src/lib.rs")),
        );
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems.iter().all(|p| p.contains("src/alias_example.rs")),
            "{problems:?}"
        );
    }

    #[test]
    fn a_crate_is_named_after_its_folder() {
        assert_eq!(name_problem(&parse(GOOD), "alias-example"), None);
        assert!(
            name_problem(&parse(GOOD), "alias-sample")
                .is_some_and(|p| p.contains("crates/alias-sample"))
        );
    }

    #[test]
    fn a_folder_without_a_manifest_is_reported() {
        let s = Scratch::new("nomanifest");
        s.write("Cargo.toml", "[workspace]\nmembers = []\n");
        s.write("lints.toml", "");
        s.write("crates/alias-stray/src/alias_stray.rs", "");
        let problems = conformity(&s.0);
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("crates/alias-stray: a folder with no Cargo.toml")),
            "{problems:?}"
        );
    }

    #[test]
    fn a_crate_needs_a_readme_and_a_changelog() {
        let s = Scratch::new("files");
        s.write("src/alias_example.rs", "");
        let problems = crate_file_problems(&s.0, &parse(GOOD));
        assert_eq!(problems, ["needs a README.md", "needs a CHANGELOG.md"]);
    }

    #[test]
    fn mod_rs_is_found_but_not_in_build_output() {
        let s = Scratch::new("modrs");
        s.write("crates/a/src/x/mod.rs", "");
        s.write("crates/a/target/debug/mod.rs", "");
        s.write("crates/a/src/y.rs", "");
        assert_eq!(mod_rs_files(&s.0), [s.0.join("crates/a/src/x/mod.rs")]);
    }

    /// The repo itself passes: run as a test too, so `cargo test` alone
    /// catches a broken rule.
    #[test]
    fn this_workspace_conforms() {
        assert_eq!(conformity(&workspace_root()), Vec::<String>::new());
    }
}
