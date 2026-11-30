//! Bytes to `Layout`: no panic, no stack overflow, bounded work (G2).
//!
//! Run: `cargo +nightly fuzz run raw_reply_decode` from the repo root.

#![no_main]

use std::sync::Arc;

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use tidy_core::{DecodeLimits, Grid, KeyAlloc, RawReply, decode};

fuzz_target!(|data: &[u8]| {
    // A small cap keeps one run fast. The depth and node caps are the defaults.
    let limits = DecodeLimits { max_bytes: 1 << 20, ..DecodeLimits::default() };
    let Ok(reply) = RawReply::parse_with(Bytes::copy_from_slice(data), &limits) else {
        return;
    };
    let grid = Arc::new(Grid::default());
    let first = decode(&reply, grid.clone(), None, &mut KeyAlloc::new());
    // Decode is deterministic. `Layout` equality compares raw dictionaries with
    // `RawDict::same_repr`, so a retained NaN compares equal to itself.
    assert_eq!(first, decode(&reply, grid.clone(), None, &mut KeyAlloc::new()));
    // Re-reading against its own result must not panic either.
    if let Ok((layout, _)) = first {
        let _ = decode(&reply, grid, Some(&layout), &mut KeyAlloc::new());
    }
});
