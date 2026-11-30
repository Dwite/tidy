//! Round 4, finding 6: the encoder charges the write budget before it copies or allocates, so a
//! request over the write limits stops before the copy. A counting allocator measures what
//! `build_payload` allocates. Its own binary: the allocator is global. All ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::alloc::System;
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use sim_kit::{Read, inventory, plan, uuids};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use tidy_core::{
    Cell, DisplayId, FrameError, Grid, ItemId, PayloadError, RawReply, Session, WireFlags,
    build_payload,
};
use tidy_sim::{App, Quirks, SbState, SimDevice};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Bytes `f` allocates, freed or not. The tests of this binary hold [`one_at_a_time`], so no
/// other test allocates meanwhile.
fn allocated_by<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let region = Region::new(GLOBAL);
    let r = f();
    (r, region.change().bytes_allocated)
}

static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    ONE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const MIB: usize = 1024 * 1024;

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn dict(pairs: Vec<(&str, Value)>) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert(k.to_owned(), v);
    }
    Value::Dictionary(d)
}

fn read_of(pages: Vec<Vec<Value>>) -> Read {
    let mut lists = vec![Value::Array(vec![])];
    lists.extend(pages.into_iter().map(Value::Array));
    let mut out = Vec::new();
    Value::Array(lists).to_writer_binary(&mut out).unwrap();
    let reply = RawReply::parse(Bytes::from(out)).unwrap();
    let session = Session::read(&reply, Arc::new(Grid::default())).unwrap().0;
    Read { reply, session }
}

fn phone_with(apps: &[&str]) -> SimDevice {
    let mut state = SbState::empty();
    for id in apps {
        state.install(App::user(id, "Fake"));
    }
    SimDevice::new(state, Quirks::ideal())
}

/// A configured single widget whose 9 MiB selection fits the 16 MiB write limit once, not
/// twice: the encoder adds it again as `uniqueIdentifier` (P12). On 96c6de9 it cloned the
/// widget and the selection, 18 MiB, and charged them after.
#[test]
fn r4_f6_the_added_unique_identifier_is_charged_before_the_copy() {
    let _one = one_at_a_time();
    let selection = "s".repeat(9 * MIB);
    let widget = dict(vec![
        (
            "displayIdentifier",
            s("6F1C0000-0000-4000-8000-0000000000E1"),
        ),
        ("elementType", s("widget")),
        ("gridSize", s("small")),
        ("iconType", s("custom")),
        ("userSelectedElementIdentifier", s(&selection)),
    ]);
    let src = read_of(vec![vec![widget]]);
    let dev = phone_with(&["x.one"]);
    let inv = inventory(&dev);
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let (r, bytes) = allocated_by(|| build_payload(&v, &inv, &mut uuids()));
    assert_eq!(
        r.unwrap_err(),
        PayloadError::Frame(FrameError::OverLimit { max: 16 * MIB })
    );
    assert!(bytes < 2 * MIB, "build_payload allocated {bytes} bytes");
}

/// A pinned app whose 6 MiB id goes out twice in the item and once as a pin key: 18 MiB, over
/// the 16 MiB limit at the pin. On 96c6de9 the pin key was copied before it was charged.
#[test]
fn r4_f6_pin_metadata_is_charged_before_it_is_built() {
    let _one = one_at_a_time();
    let id = format!("x.{}", "p".repeat(6 * MIB));
    let item = dict(vec![
        ("bundleIdentifier", s(&id)),
        ("displayIdentifier", s(&id)),
    ]);
    let src = read_of(vec![vec![item]]);
    let dev = phone_with(&[&id]);
    let inv = inventory(&dev);
    let pinned = ItemId::Display(DisplayId::parse(&id).unwrap());
    let target = src.layout().pin(&pinned, Cell::new(5).unwrap()).unwrap();
    let v = plan(&src, &inv, &target, WireFlags::default()).unwrap();
    let (r, bytes) = allocated_by(|| build_payload(&v, &inv, &mut uuids()));
    assert_eq!(
        r.unwrap_err(),
        PayloadError::Frame(FrameError::OverLimit { max: 16 * MIB })
    );
    // The item itself is copied once it is charged: 12 MiB. The pin key is not.
    assert!(bytes < 15 * MIB, "build_payload allocated {bytes} bytes");
}
