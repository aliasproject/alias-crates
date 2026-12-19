//! Where an app's automation files are, and reading them:
//! `$XDG_CONFIG_HOME/<app>/automation.toml` and
//! `$XDG_STATE_HOME/<app>/automation.log`.

use std::io::Read;
use std::path::{Path, PathBuf};

/// The most of the config that's read: far more than any list of
/// programs, and a bound on what a stray file can cost.
const MAX_CONFIG: u64 = 1 << 20;

const CONFIG: &str = "automation.toml";

/// `$XDG_CONFIG_HOME`, else `~/.config`.
fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
}

/// The app's automation settings and approvals.
pub fn config_path(app: &str) -> Option<PathBuf> {
    config_home().map(|c| c.join(app).join(CONFIG))
}

/// The app's automation log: under `$XDG_STATE_HOME`, else
/// `~/.local/state`.
pub fn log_path(app: &str) -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state"))
        })
        .map(|s| s.join(app).join("automation.log"))
}

/// This user's home folder from /etc/passwd, which a changed `$HOME`
/// doesn't move.
fn passwd_home() -> Option<PathBuf> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let text = read_capped(Path::new("/etc/passwd"), MAX_CONFIG).ok()??;
    text.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() >= 7 && f[2] == uid).then(|| PathBuf::from(f[5]))
    })
}

/// Every place the app's real config could be: from `$XDG_CONFIG_HOME`,
/// from `$HOME`, and from the passwd home.
pub fn real_config_paths(app: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = config_path(app).into_iter().collect();
    if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        v.push(PathBuf::from(h).join(".config").join(app).join(CONFIG));
    }
    if let Some(h) = passwd_home() {
        v.push(h.join(".config").join(app).join(CONFIG));
    }
    v
}

/// A path with its folder resolved (symlinks and `..`), whether or not the
/// file itself exists yet.
fn resolved(p: &Path) -> Option<PathBuf> {
    if let Ok(r) = std::fs::canonicalize(p) {
        return Some(r);
    }
    let parent = std::fs::canonicalize(p.parent()?).ok()?;
    Some(parent.join(p.file_name()?))
}

/// `--headless --config PATH`: the scratch config must exist and must not
/// be the real config by any route (a symlink, `..`, a hard link).
pub fn check_scratch_config(scratch: &Path, real: &[PathBuf]) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    let s = std::fs::canonicalize(scratch)
        .map_err(|e| format!("--config {}: {e}", scratch.display()))?;
    let meta = std::fs::metadata(&s).map_err(|e| format!("--config {}: {e}", s.display()))?;
    if !meta.is_file() {
        return Err(format!("--config {} isn't a file", s.display()));
    }
    for r in real {
        let same_path = resolved(r).is_some_and(|r| r == s);
        let same_file =
            std::fs::metadata(r).is_ok_and(|m| m.dev() == meta.dev() && m.ino() == meta.ino());
        if same_path || same_file {
            return Err(format!(
                "--config {} is the real automation config; a headless run needs a scratch one",
                scratch.display()
            ));
        }
    }
    Ok(s)
}

/// The config's text, or None when it's missing. Over 1 MiB is an error.
pub fn read_config(path: &Path) -> Result<Option<String>, String> {
    match read_capped(path, MAX_CONFIG) {
        Ok(Some(t)) => Ok(Some(t)),
        Ok(None) => Err(format!("{} is over 1 MiB", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// A UTF-8 file's text, or None when it's longer than `max` bytes. Reads
/// at most one byte past `max`, whatever the file claims its size is.
fn read_capped(path: &Path, max: u64) -> std::io::Result<Option<String>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_over_the_cap_are_refused() {
        let dir = std::env::temp_dir().join(format!("my-app-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.toml");
        std::fs::write(&path, "x".repeat(10)).unwrap();
        assert_eq!(
            read_capped(&path, 10).unwrap().as_deref(),
            Some("xxxxxxxxxx")
        );
        assert_eq!(read_capped(&path, 9).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scratch_config_that_is_the_real_one_is_refused() {
        let dir = std::env::temp_dir().join(format!("my-app-scratch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home/.config/my-app")).unwrap();
        let real = dir.join("home/.config/my-app/automation.toml");
        std::fs::write(&real, "enabled = true\n").unwrap();
        let scratch = dir.join("scratch.toml");
        std::fs::write(&scratch, "").unwrap();
        let reals = vec![real.clone()];
        assert!(check_scratch_config(&scratch, &reals).is_ok());
        // The same file by its own path, by `..`, by a symlink and by a
        // hard link.
        assert!(check_scratch_config(&real, &reals).is_err());
        let dotted = dir.join("home/.config/my-app/../my-app/automation.toml");
        assert!(check_scratch_config(&dotted, &reals).is_err());
        let link = dir.join("link.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(check_scratch_config(&link, &reals).is_err());
        let hard = dir.join("hard.toml");
        std::fs::hard_link(&real, &hard).unwrap();
        assert!(check_scratch_config(&hard, &reals).is_err());
        // A missing scratch config is an error too.
        assert!(check_scratch_config(&dir.join("none.toml"), &reals).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
