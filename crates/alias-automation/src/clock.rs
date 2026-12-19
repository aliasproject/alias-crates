//! The wall clock, which a test session (`--headless`) can fix at a time:
//! `ALIAS_FAKE_NOW` at the start, the socket's `clock` request after that
//! (`automation.md`, "Test sessions"). An app reads the time of day here
//! wherever it shows or writes one, and bans `SystemTime::now` elsewhere
//! with Clippy, so nothing slips past a test's fixed clock.
//! Delays and time-outs use `Instant`, which nothing changes.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::UNIX_EPOCH;

use crate::log::time;
use crate::protocol::Clock;

/// What `ALIAS_FAKE_NOW` is called.
pub const FAKE_NOW: &str = "ALIAS_FAKE_NOW";

/// No fixed time: the real one.
const REAL: u64 = u64::MAX;

/// Milliseconds since 1970.
static FIXED: AtomicU64 = AtomicU64::new(REAL);

/// Seconds since 1970, UTC.
pub fn now() -> u64 {
    now_ms() / 1000
}

fn now_ms() -> u64 {
    match FIXED.load(Relaxed) {
        REAL => real(),
        t => t,
    }
}

#[allow(clippy::disallowed_methods)] // The clock seam: the one real read of the time.
fn real() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Where `set` puts the clock, in milliseconds since 1970: never past the
/// last time that can be written, the end of 9999.
pub fn target(set: Clock) -> u64 {
    const LAST: u64 = 253_402_300_799;
    match set {
        Clock::Set(secs) => secs * 1000,
        Clock::Advance(ms) => now_ms() + ms,
    }
    .min(LAST * 1000)
}

/// Stops the clock at a `target`. Only a headless run may call it.
pub fn fix(ms: u64) {
    FIXED.store(ms, Relaxed);
}

/// Stops the clock at `ALIAS_FAKE_NOW`, if it's set.
pub fn fix_from_env() -> Result<(), String> {
    let Some(v) = std::env::var_os(FAKE_NOW) else {
        return Ok(());
    };
    let secs = v.to_str().and_then(time);
    let secs = secs.ok_or_else(|| format!("{FAKE_NOW} isn't a time like 2026-12-08T18:50:00Z"))?;
    fix(target(Clock::Set(secs)));
    Ok(())
}
