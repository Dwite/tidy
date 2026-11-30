//! Bytes to `Layout`: no panic, no stack overflow, bounded work (G2).
//!
//! Run: `cargo +nightly fuzz run raw_reply_decode` from the repo root.

#![no_main]

use std::sync::Arc;

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use tidy_core::{DecodeLimits, Grid, Looks, RawMessage, RawReply, Session};

fuzz_target!(|data: &[u8]| {
    // A small cap keeps one run fast. The depth and node caps are the defaults.
    let limits = DecodeLimits {
        max_bytes: 1 << 20,
        ..DecodeLimits::default()
    };
    // A protocol message may be XML: its strict checks must not panic either.
    let _ = RawMessage::parse_with(Bytes::copy_from_slice(data), &limits);
    let Ok(reply) = RawReply::parse_with(Bytes::copy_from_slice(data), &limits) else {
        return;
    };
    let grid = Arc::new(Grid::default());
    let looks = Looks::new();
    let read = |r: &RawReply| {
        Session::read(r, grid.clone(), &looks).map(|(s, notes)| (s.layout().clone(), notes))
    };
    let first = Session::read(&reply, grid.clone(), &looks);
    // Decode is deterministic. `Layout` equality compares raw dictionaries with
    // `RawDict::same_repr`, so a retained NaN compares equal to itself.
    assert_eq!(
        first.as_ref().map(|(s, notes)| (s.layout(), notes)),
        read(&reply).as_ref().map(|(l, notes)| (l, notes))
    );
    // Re-reading against its own result must not panic either.
    if let Ok((mut session, _)) = first {
        let _ = session.reread(&reply, grid);
    }
});
