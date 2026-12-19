//! The automation log: one line per thing automation did
//! (`crate::log` decides what a line says), appended
//! to `$XDG_STATE_HOME/<app>/automation.log`. When it would pass
//! `MAX_LOG` it's moved to `automation.log.1`, replacing the one before, so
//! the two together stay under twice that.
//!
//! **Fails closed:** a log that can't be written stops automation for the
//! run (server.rs closes every client and the socket), and says so on
//! stderr. Nothing automation does goes unrecorded.
//!
//! **Refusals are rate-limited** per peer: one line a second, then a count
//! of the ones left out, so a client reconnecting in a loop can't flood
//! the log or rotate the record of what it did away. Entries older than
//! `REFUSAL_EXPIRY` are dropped, their counts written, at the next refusal;
//! counts still pending are written when the log closes (on exit). There
//! is deliberately no timer for this, so an idle app never wakes.
//!
//! **Several instances can share the file:** each line has the writing
//! instance's pid and is written whole to a file opened with
//! O_APPEND. Only one instance rotates at a time: it holds an advisory
//! `flock` on the log while it does, and an instance that finds it held
//! skips rotating. Before each line the file is checked to still be the
//! one at the path, so after another instance rotates, lines go to the new
//! file, not the old one.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::log::{self, Entry};

/// The most one log file holds.
pub const MAX_LOG: u64 = 1 << 20;

/// How often one peer's refusals get a line.
const REFUSAL_EVERY: Duration = Duration::from_secs(1);
/// Peers whose refusals are tracked; more share one entry.
const REFUSAL_PEERS: usize = 64;
/// A peer's refusal entry this old is dropped, with the count of the ones
/// left out written, at the next refusal (no timer).
const REFUSAL_EXPIRY: Duration = Duration::from_secs(60);

pub struct Log {
    /// Named in what's printed on stderr.
    app: &'static str,
    path: Option<PathBuf>,
    file: Option<File>,
    /// A write failed: automation must stop.
    failed: bool,
    /// Per peer: when its last refusal was written, and how many were left
    /// out since.
    refusals: HashMap<String, (Instant, u64)>,
}

impl Log {
    pub fn new(app: &'static str, path: Option<PathBuf>) -> Log {
        Log {
            app,
            path,
            file: None,
            failed: false,
            refusals: HashMap::new(),
        }
    }

    /// A write failed; automation must stop serving.
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// Logs a refused connection, at most once a second per peer; the
    /// ones left out are counted on the next line written for it, or when
    /// its entry expires.
    pub fn refused(&mut self, client: &str, why: &str) {
        self.refused_at(client, why, Instant::now());
    }

    fn refused_at(&mut self, client: &str, why: &str, now: Instant) {
        self.expire(now);
        let key = if self.refusals.len() >= REFUSAL_PEERS && !self.refusals.contains_key(client) {
            self.refusals
                .retain(|_, (at, n)| now.duration_since(*at) < REFUSAL_EVERY || *n > 0);
            if self.refusals.len() >= REFUSAL_PEERS {
                "(many peers)"
            } else {
                client
            }
        } else {
            client
        };
        if let Some((at, n)) = self.refusals.get_mut(key) {
            if now.duration_since(*at) < REFUSAL_EVERY {
                *n += 1;
                return;
            }
            let left_out = std::mem::take(n);
            *at = now;
            if left_out > 0 {
                self.write(key, &Entry::RefusedAgain(left_out));
            }
        } else {
            self.refusals.insert(key.to_string(), (now, 0));
        }
        self.write(key, &Entry::Refused(why));
    }

    /// Drops the refusal entries whose last line is `REFUSAL_EXPIRY` old,
    /// writing the count of the ones left out first.
    fn expire(&mut self, now: Instant) {
        let old: Vec<(String, u64)> = self
            .refusals
            .iter()
            .filter(|(_, (at, _))| now.duration_since(*at) >= REFUSAL_EXPIRY)
            .map(|(k, (_, n))| (k.clone(), *n))
            .collect();
        for (key, left_out) in old {
            self.refusals.remove(&key);
            if left_out > 0 {
                self.write(&key, &Entry::RefusedAgain(left_out));
            }
        }
    }

    fn open(&mut self) -> std::io::Result<&mut File> {
        let path = self.path.as_ref().ok_or(std::io::ErrorKind::NotFound)?;
        // Another instance rotated it: the file open here is the old one.
        if let Some(f) = &self.file
            && !same_file(f, path)
        {
            self.file = None;
        }
        if self.file.is_none() {
            if let Some(dir) = path.parent() {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)?;
            }
            self.file = Some(
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(path)?,
            );
        }
        Ok(self.file.as_mut().expect("opened above"))
    }

    /// Appends one entry. A log that can't be written is reported once,
    /// and `failed` turns true: the server stops automation.
    pub fn write(&mut self, client: &str, entry: &Entry) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let line = log::line(crate::clock::now(), std::process::id(), client, entry);
        let result = (|| {
            let len = self.open()?.metadata()?.len();
            if len > 0 && len + line.len() as u64 > MAX_LOG {
                rotate(self.open()?, &path)?;
                self.file = None;
            }
            self.open()?.write_all(line.as_bytes())
        })();
        if let Err(e) = result {
            eprintln!(
                "{}: can't write the automation log {}: {e}; automation is stopped for this run",
                self.app,
                path.display()
            );
            self.path = None;
            self.file = None;
            self.failed = true;
        }
    }
}

impl Drop for Log {
    /// The counts of refusals left out are written before the log closes.
    fn drop(&mut self) {
        let pending: Vec<(String, u64)> = self
            .refusals
            .drain()
            .filter(|(_, (_, n))| *n > 0)
            .map(|(k, (_, n))| (k, n))
            .collect();
        for (key, left_out) in pending {
            self.write(&key, &Entry::RefusedAgain(left_out));
        }
    }
}

/// Whether `f` is the file at `path` now.
fn same_file(f: &File, path: &Path) -> bool {
    match (f.metadata(), fs::metadata(path)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// Moves the full log at `path` (open as `f`) to `.log.1`, unless another
/// instance is rotating it now or already has.
fn rotate(f: &File, path: &Path) -> std::io::Result<()> {
    use rustix::fs::{FlockOperation, flock};
    match flock(f, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        // Another instance is rotating it.
        Err(rustix::io::Errno::WOULDBLOCK) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    // Rotated already, while the lock was being taken.
    let result = if same_file(f, path) {
        fs::rename(path, path.with_extension("log.1"))
    } else {
        Ok(())
    };
    let _ = flock(f, FlockOperation::Unlock);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_is_bounded() {
        let dir = std::env::temp_dir().join(format!("ar-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("state/my-app/automation.log");
        let mut log = Log::new("my-app", Some(path.clone()));
        let long = "x".repeat(150);
        for _ in 0..20_000 {
            log.write(&long, &Entry::Connected);
        }
        let now = fs::metadata(&path).unwrap().len();
        let old = fs::metadata(path.with_extension("log.1")).unwrap().len();
        assert!(now <= MAX_LOG && old <= MAX_LOG, "{now} {old}");
        let last = "\"event\":\"connected\",\"message\":\"connected\"}\n";
        assert!(fs::read_to_string(&path).unwrap().ends_with(last));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_log_that_cant_be_written_fails() {
        let dir = std::env::temp_dir().join(format!("ar-log-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // A file where its folder should be: fails even as root.
        fs::write(dir.join("state"), "").unwrap();
        let mut log = Log::new("my-app", Some(dir.join("state/automation.log")));
        assert!(!log.failed());
        log.write("agent", &Entry::Connected);
        assert!(log.failed());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A peer refused in a loop gets one line a second, then a count.
    #[test]
    fn refusals_are_rate_limited() {
        let dir = std::env::temp_dir().join(format!("ar-log-rate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("automation.log");
        let mut log = Log::new("my-app", Some(path.clone()));
        let t0 = Instant::now();
        for _ in 0..500 {
            log.refused_at("pid 42", "denied earlier in this run", t0);
        }
        log.refused_at("pid 43", "too many clients", t0);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        let t1 = t0 + REFUSAL_EVERY;
        log.refused_at("pid 42", "denied earlier in this run", t1);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 4, "{text}");
        assert!(text.contains("refused 499 more times"), "{text}");
        // Many peers share one entry past the limit.
        for i in 0..1000 {
            log.refused_at(&format!("pid {}", 1000 + i), "x", t1);
        }
        let lines = fs::read_to_string(&path).unwrap().lines().count();
        assert!(lines <= 4 + REFUSAL_PEERS + 1, "{lines}");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A refused peer's entry expires a minute after its last line, and
    /// the count of the ones left out is written then.
    #[test]
    fn refusal_entries_expire_with_their_count() {
        let dir = std::env::temp_dir().join(format!("ar-log-expire-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("automation.log");
        let mut log = Log::new("my-app", Some(path.clone()));
        let t0 = Instant::now();
        for _ in 0..5 {
            log.refused_at("pid 42", "too many clients", t0);
        }
        assert!(log.refusals.contains_key("pid 42"));
        log.refused_at("pid 43", "too many clients", t0 + REFUSAL_EXPIRY);
        assert!(!log.refusals.contains_key("pid 42"), "expired");
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.lines()
                .any(|l| l.contains("pid 42") && l.contains("refused 4 more times")),
            "{text}"
        );
        // Counts still pending are written when the log closes.
        log.refused_at("pid 43", "too many clients", t0 + REFUSAL_EXPIRY);
        drop(log);
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.lines()
                .any(|l| l.contains("pid 43") && l.contains("refused 1 more times")),
            "{text}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Each line names the instance that wrote it.
    #[test]
    fn lines_carry_the_pid() {
        let dir = std::env::temp_dir().join(format!("ar-log-pid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("automation.log");
        let mut log = Log::new("my-app", Some(path.clone()));
        log.write("agent", &Entry::Connected);
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(&format!(
                "\"pid\":{},\"client\":\"agent\"",
                std::process::id()
            )),
            "{text}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Only one instance rotates: one that finds the lock held skips it,
    /// and one whose file another rotated writes to the new file.
    #[test]
    fn only_one_instance_rotates() {
        use rustix::fs::{FlockOperation, flock};
        let dir = std::env::temp_dir().join(format!("ar-log-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("automation.log");
        let old = path.with_extension("log.1");
        fs::write(&path, vec![b'x'; MAX_LOG as usize]).unwrap();
        // Another instance is rotating: the lock is held.
        let other = File::open(&path).unwrap();
        flock(&other, FlockOperation::LockExclusive).unwrap();
        let mut a = Log::new("my-app", Some(path.clone()));
        a.write("a", &Entry::Connected);
        assert!(!old.exists(), "skipped while the lock is held");
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("\"client\":\"a\",\"event\":\"connected\"")
        );
        flock(&other, FlockOperation::Unlock).unwrap();
        drop(other);
        // B rotates the full log; A's next line goes to the new file,
        // not the old one A still has open, and A doesn't rotate again.
        let mut b = Log::new("my-app", Some(path.clone()));
        b.write("b", &Entry::Connected);
        assert!(old.exists(), "rotated");
        a.write("a", &Entry::Disconnected);
        let now = fs::read_to_string(&path).unwrap();
        assert!(
            now.contains("\"client\":\"b\",\"event\":\"connected\"")
                && now.contains("\"client\":\"a\",\"event\":\"disconnected\""),
            "{now}"
        );
        assert!(now.len() < 1000, "one rotation only");
        assert!(!fs::read_to_string(&old).unwrap().contains("disconnected"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
