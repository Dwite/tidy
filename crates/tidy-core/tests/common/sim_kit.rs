//! Glue between `tidy-core` and the fake SpringBoard for the payload tests.
//!
//! The sim imports nothing from core. This file is the only place that connects a `SimDevice` to
//! core types: it feeds the sim's raw bytes to core's decoders and the framed payload back.
#![allow(dead_code)]

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{
    Grid, HelperList, Inventory, Layout, PageUuid, RawInventory, RawReply, Rejection, Session,
    Source, Udid, Validated, Validator, WireFlags, WirePayload, WriteContext, build_payload,
    decode_inventory, validate,
};
use tidy_sim::{LookupOptions, SetNote, SetOutcome, SetResult, SimDevice};

pub fn udid() -> Udid {
    Udid::parse(tidy_sim::FAKE_UDID).expect("the fake UDID parses")
}

/// One read of the sim: the bytes and the session decoded from them.
pub struct Read {
    pub reply: RawReply,
    pub session: Session,
}

impl Read {
    pub fn layout(&self) -> &Layout {
        self.session.base()
    }
}

pub fn read(dev: &mut SimDevice) -> Read {
    let reply = RawReply::parse(Bytes::from(dev.get_icon_state())).expect("the sim writes plists");
    let (session, _) =
        Session::read(&reply, Arc::new(Grid::default())).expect("the sim state decodes");
    Read { reply, session }
}

/// The inventory a write needs: placeholders shown, as `Lookup` with `ShowPlaceholders`.
pub fn inventory(dev: &SimDevice) -> Inventory {
    inventory_with(dev, &HelperList::default())
}

pub fn inventory_with(dev: &SimDevice, helpers: &HelperList) -> Inventory {
    let bytes = dev.lookup(&LookupOptions::for_write());
    let raw = RawReply::parse(Bytes::from(bytes)).expect("the sim writes plists");
    decode_inventory(&RawInventory::new(raw), helpers).expect("the sim inventory decodes")
}

pub fn plan(
    src: &Read,
    inv: &Inventory,
    target: &Layout,
    flags: WireFlags,
) -> Result<Validated, Rejection> {
    let udid = udid();
    let grid = Grid::default();
    validate(
        target,
        &WriteContext {
            source: Source {
                udid: &udid,
                reply: &src.reply,
                layout: src.layout(),
            },
            inventory: inv,
            grid: &grid,
            flags: &flags,
        },
    )
}

/// Run `f` with a [`Validator`] for a write from `src`, as an editor holds one between edits.
pub fn with_validator<R>(
    src: &Read,
    inv: &Inventory,
    flags: WireFlags,
    f: impl FnOnce(&mut Validator<'_>) -> R,
) -> R {
    let udid = udid();
    let grid = Grid::default();
    let mut v = Validator::new(WriteContext {
        source: Source {
            udid: &udid,
            reply: &src.reply,
            layout: src.layout(),
        },
        inventory: inv,
        grid: &grid,
        flags: &flags,
    });
    f(&mut v)
}

/// A page id source: counts up, uppercase, fake.
pub fn uuids() -> impl FnMut() -> PageUuid {
    let mut n = 0u64;
    move || {
        n += 1;
        PageUuid::parse(&format!("0000AAAA-0000-4000-8000-{n:012X}")).expect("a valid UUID")
    }
}

/// Validate `target` against `src` and build its payload.
pub fn payload(
    src: &Read,
    inv: &Inventory,
    target: &Layout,
    flags: WireFlags,
) -> Result<WirePayload, String> {
    let v = plan(src, inv, target, flags).map_err(|r| r.to_string())?;
    build_payload(&v, inv, &mut uuids()).map_err(|e| e.to_string())
}

/// Send the payload to the sim. Returns the notes of an applied write.
pub fn send(dev: &mut SimDevice, p: &WirePayload) -> Vec<SetNote> {
    let SetResult { outcome, .. } = dev.set_icon_state(p.framed());
    match outcome {
        SetOutcome::Applied(notes) => notes,
        SetOutcome::Rejected(why) => panic!("the sim rejected the payload: {why:?}"),
    }
}

/// Notes that mean the payload did something SpringBoard punishes. A correct payload on any
/// profile produces none of them.
pub fn is_failure(note: &SetNote) -> bool {
    !matches!(
        note,
        SetNote::GapsClosed { .. }
            | SetNote::EmptyPageDropped
            | SetNote::HiddenPagesRevealed(_)
            | SetNote::StackSelectionReset(_)
            | SetNote::WidgetsReflowed { .. }
    )
}

pub fn dict_of(v: &Value) -> &Dictionary {
    v.as_dictionary().expect("a dictionary")
}
