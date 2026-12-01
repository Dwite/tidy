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
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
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

/// PR 11 follow-up: `pin_metadata` made every page id before it charged them. A request over
/// the limit at a pin key now stops before the first id is made: the id source is never called.
#[test]
fn pin_metadata_makes_no_page_id_before_the_charge() {
    let _one = one_at_a_time();
    let id = format!("x.{}", "p".repeat(6 * MIB));
    let item = dict(vec![
        ("bundleIdentifier", s(&id)),
        ("displayIdentifier", s(&id)),
    ]);
    let src = read_of(vec![
        vec![item],
        vec![dict(vec![
            ("bundleIdentifier", s("x.two")),
            ("displayIdentifier", s("x.two")),
        ])],
    ]);
    let dev = phone_with(&[&id, "x.two"]);
    let inv = inventory(&dev);
    let pinned = ItemId::Display(DisplayId::parse(&id).unwrap());
    let target = src.layout().pin(&pinned, Cell::new(5).unwrap()).unwrap();
    let v = plan(&src, &inv, &target, WireFlags::default()).unwrap();
    let mut made = 0;
    let mut ids = uuids();
    let r = build_payload(&v, &inv, &mut || {
        made += 1;
        ids()
    });
    assert_eq!(
        r.unwrap_err(),
        PayloadError::Frame(FrameError::OverLimit { max: 16 * MIB })
    );
    assert_eq!(made, 0, "page ids made before the budget refused");
    // The same layout with a short id builds, and takes one id per page.
    let ok = read_of(vec![
        vec![dict(vec![
            ("bundleIdentifier", s("x.one")),
            ("displayIdentifier", s("x.one")),
        ])],
        vec![dict(vec![
            ("bundleIdentifier", s("x.two")),
            ("displayIdentifier", s("x.two")),
        ])],
    ]);
    let dev = phone_with(&["x.one", "x.two"]);
    let inv = inventory(&dev);
    let one = ItemId::Display(DisplayId::parse("x.one").unwrap());
    let target = ok.layout().pin(&one, Cell::new(5).unwrap()).unwrap();
    let v = plan(&ok, &inv, &target, WireFlags::default()).unwrap();
    let mut made = 0;
    let mut ids = uuids();
    build_payload(&v, &inv, &mut || {
        made += 1;
        ids()
    })
    .unwrap();
    assert_eq!(made, 2);
}

/// A folder whose read gave `displayName` as a Boolean, so the name is not the model's.
fn boolean_named_folder() -> Value {
    dict(vec![
        ("displayName", Value::Boolean(true)),
        (
            "iconLists",
            Value::Array(vec![Value::Array(vec![dict(vec![
                ("bundleIdentifier", s("x.child")),
                ("displayIdentifier", s("x.child")),
            ])])]),
        ),
        ("listType", s("folder")),
    ])
}

fn renamed(src: &Read, name: &str) -> tidy_core::Layout {
    let tidy_core::Tile::Folder(f) = src.layout().pages()[0].tiles().last().unwrap() else {
        panic!("the folder is last on page 1");
    };
    src.layout().rename_folder(f.key(), name).unwrap()
}

/// Round 5, finding 4, the encoder: a renamed folder whose read had a Boolean `displayName`.
/// The name replaces that key, and on a8304c3 only the Boolean was charged: the 15 MiB name was
/// copied into the folder, then the request was refused. A 2 MiB app before it brings the
/// request over the limit at the name, before the copy.
#[test]
fn r5_f4_a_replacement_folder_name_is_charged_before_the_copy() {
    let _one = one_at_a_time();
    let big = dict(vec![
        ("bundleIdentifier", s("x.big")),
        ("displayIdentifier", s("x.big")),
        ("x-note", s(&"n".repeat(2 * MIB))),
    ]);
    let src = read_of(vec![vec![big, boolean_named_folder()]]);
    let dev = phone_with(&["x.big", "x.child"]);
    let inv = inventory(&dev);
    let target = renamed(&src, &"f".repeat(15 * MIB));
    let v = plan(&src, &inv, &target, WireFlags::default()).unwrap();
    let (r, bytes) = allocated_by(|| build_payload(&v, &inv, &mut uuids()));
    assert_eq!(
        r.unwrap_err(),
        PayloadError::Frame(FrameError::OverLimit { max: 16 * MIB })
    );
    // The 2 MiB app is copied once it is charged. The name is not.
    assert!(bytes < 6 * MIB, "build_payload allocated {bytes} bytes");
}

/// Round 5, finding 4, validation: a folder renamed to a name over the write limit is refused
/// before validation builds the folder in its wire form. On a8304c3 validation copied the 17 MiB
/// name, and `build_payload` refused it only later.
#[test]
fn r5_f4_validation_refuses_a_folder_name_over_the_limit_before_the_copy() {
    let _one = one_at_a_time();
    let src = read_of(vec![vec![boolean_named_folder()]]);
    let dev = phone_with(&["x.child"]);
    let inv = inventory(&dev);
    let target = renamed(&src, &"f".repeat(17 * MIB));
    let (r, bytes) = allocated_by(|| plan(&src, &inv, &target, WireFlags::default()));
    let v = r.unwrap_err().into_violations();
    assert!(
        v.iter()
            .any(|x| matches!(x, tidy_core::Violation::OverWriteLimit(_))),
        "{v:?}"
    );
    assert!(bytes < 2 * MIB, "validation allocated {bytes} bytes");
}
