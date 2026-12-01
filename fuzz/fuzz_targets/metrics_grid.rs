//! Bytes to a metrics `Grid`: no panic, and a grid only within the documented limits.
//!
//! Run: `cargo +nightly fuzz run metrics_grid` from the repo root.

#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use tidy_core::{DEVICE_MAX_PAGES, DecodeLimits, Grid, RawMetrics, RawReply};

fuzz_target!(|data: &[u8]| {
    let limits = DecodeLimits {
        max_bytes: 1 << 16,
        ..DecodeLimits::default()
    };
    let Ok(reply) = RawReply::parse_with(Bytes::copy_from_slice(data), &limits) else {
        return;
    };
    if let Ok(g) = Grid::from_metrics(&RawMetrics::new(reply)) {
        assert!(g.cols >= 1 && g.rows >= 1 && g.cells() <= 32);
        assert!((1..=32).contains(&g.dock_slots));
        assert!((1..=32).contains(&g.folder_page_slots));
        assert!((1..=DEVICE_MAX_PAGES).contains(&g.max_pages));
    }
});
