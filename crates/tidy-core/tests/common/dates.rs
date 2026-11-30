//! Binary plist dates against the step of `SystemTime` on the platform that runs the test.
//!
//! `RawReply::parse` accepts a binary date only when its f64 seconds survive f64 → `SystemTime` →
//! f64. `SystemTime` steps 1 ns on macOS and Linux and 100 ns on Windows, where std cuts a
//! `Duration` down to whole FILETIME intervals. Near 7.5e8 s an f64 steps about 119 ns, so many
//! dates with a fraction read back on macOS and are refused on Windows. A test that builds
//! arbitrary fractional dates uses [`date_round_trips`] to know which outcome is right here.
//!
//! Also compiled into the unit tests of `src/raw.rs` (through `#[path]`).
#![allow(dead_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use plist::Value;

/// The step of `SystemTime` here, in nanoseconds: 1 on macOS and Linux, 100 on Windows.
pub fn system_time_tick() -> u32 {
    let base = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    (1..=1_000_000_000u32)
        .find(|&n| base + Duration::from_nanos(n.into()) != base)
        .expect("SystemTime moves within a second")
}

/// True if a binary date of `secs` (seconds from 2001-01-01) reads back where `SystemTime` steps
/// `tick` ns: the seconds become a `Duration`, which is cut down to whole ticks (as std does on
/// Windows) and turned back into the same f64 bits. Valid for dates `SystemTime` can hold (Windows:
/// none before 1601).
pub fn date_round_trips(secs: f64, tick: u32) -> bool {
    let Ok(d) = Duration::try_from_secs_f64(secs.abs()) else {
        return false;
    };
    let kept = Duration::new(d.as_secs(), d.subsec_nanos() - d.subsec_nanos() % tick);
    let back = if secs < 0.0 {
        -kept.as_secs_f64()
    } else {
        kept.as_secs_f64()
    };
    back.to_bits() == secs.to_bits()
}

/// A date `secs` s and `n`/128 s after the Unix epoch. A 1/128 s step is exact in an f64 (the
/// binary wire) and a whole number of 100 ns ticks, so the date reads back on every platform.
pub fn portable_date(secs: u64, n: u64) -> Value {
    let frac = u32::try_from(n % 128).expect("under 128") * 7_812_500;
    Value::Date((SystemTime::UNIX_EPOCH + Duration::new(secs, frac)).into())
}
