//! Bytes to `Inventory`: no panic, and `Ok` only for a reply with a User or System app (G7).
//!
//! Run: `cargo +nightly fuzz run inventory_decode` from the repo root.

#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use tidy_core::{DecodeLimits, HelperList, RawInventory, RawMessage, decode_inventory};

fuzz_target!(|data: &[u8]| {
    let limits = DecodeLimits {
        max_bytes: 1 << 20,
        ..DecodeLimits::default()
    };
    let Ok(reply) = RawMessage::parse_with(Bytes::copy_from_slice(data), &limits) else {
        return;
    };
    let Ok(raw) = RawInventory::new(reply.clone(), &reply) else {
        return;
    };
    let helpers = HelperList::default();
    let first = decode_inventory(&raw, &helpers);
    if let Ok(inv) = &first {
        assert!(inv.home_eligible(true).next().is_some());
    }
    // Decode is deterministic, and the stamp is a function of the content.
    assert_eq!(first, decode_inventory(&raw, &helpers));
});
