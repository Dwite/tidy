//! Glue between `tidy-core` and the fake SpringBoard for the payload tests.
//!
//! The sim imports nothing from core. This file is the only place that connects a `SimDevice` to
//! core types: it feeds the sim's raw bytes to core's decoders and the framed payload back.
#![allow(dead_code)]

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{
    Grid, HelperList, Inventory, Layout, PageUuid, RawInventory, RawMessage, RawReply, Rejection,
    Session, Source, Udid, Validated, Validator, WireFlags, WirePayload, WriteContext,
    build_payload, decode_inventory, validate,
};
use tidy_sim::{LookupOptions, SbState, SetNote, SetOutcome, SetResult, SimDevice, Slot};

/// `state` with each widget-like item on a page of its own, after the page it was on. K8 refuses
/// a page with a widget beside any other item, since no phone has shown when SpringBoard moves
/// widgets (P25). The other items keep their cells and pins.
pub fn widgets_alone(mut state: SbState) -> SbState {
    let mut pages = Vec::new();
    for mut page in std::mem::take(&mut state.pages) {
        let (widgets, rest): (Vec<Slot>, Vec<Slot>) =
            page.slots.into_iter().partition(|s| s.icon.is_widget());
        page.slots = rest;
        page.pins
            .retain(|id, _| page.slots.iter().any(|s| &s.icon.id == id));
        if !page.slots.is_empty() {
            pages.push(page);
        }
        for w in widgets {
            pages.push(tidy_sim::fixture::packed_page(&mut state, vec![w.icon]));
        }
    }
    state.pages = pages;
    state
}

/// A reply from the XML text of a test fixture. Replies are binary only (`RawReply`), so the
/// XML's events are written as a binary plist first, key order and repeated keys kept. Never
/// for device bytes.
pub fn xml_reply(xml: &str) -> RawReply {
    use plist::stream::{BinaryWriter, Writer, XmlReader};
    let mut out = Vec::new();
    let mut w = BinaryWriter::new(&mut out);
    for e in XmlReader::new(std::io::Cursor::new(xml.as_bytes())) {
        w.write(e.expect("test XML reads")).expect("binary write");
    }
    drop(w);
    RawReply::parse(Bytes::from(out)).expect("test plist parses")
}

/// A protocol message (an inventory) from XML text, through the strict XML check.
pub fn xml_message(xml: &str) -> RawMessage {
    RawMessage::parse(Bytes::from(xml.to_owned())).expect("test XML is strict")
}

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
    let (session, _) = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .expect("the sim state decodes");
    Read { reply, session }
}

/// The inventory a write needs: placeholders shown, as `Lookup` with `ShowPlaceholders`.
pub fn inventory(dev: &SimDevice) -> Inventory {
    inventory_with(dev, &HelperList::default())
}

pub fn inventory_with(dev: &SimDevice, helpers: &HelperList) -> Inventory {
    let bytes = dev.lookup(&LookupOptions::for_write());
    let raw = RawMessage::parse(Bytes::from(bytes)).expect("the sim writes plists");
    let raw = RawInventory::new(raw.clone(), &raw).expect("the sim inventory is complete");
    decode_inventory(&raw, helpers).expect("the sim inventory decodes")
}

pub fn plan(
    src: &Read,
    inv: &Inventory,
    target: &Layout,
    flags: WireFlags,
) -> Result<Validated, Rejection> {
    plan_on(src, inv, target, flags, &Grid::default())
}

/// The grid the sim reports in `getHomeScreenIconMetrics`, parsed as a phone's would be.
pub fn metrics_grid(dev: &SimDevice) -> Grid {
    let reply = RawReply::parse(Bytes::from(dev.metrics())).expect("the sim writes plists");
    Grid::from_metrics(&tidy_core::RawMetrics::new(reply)).expect("the sim's metrics parse")
}

/// [`plan`] against `grid`, as a write to a phone checks against the grid its metrics give.
pub fn plan_on(
    src: &Read,
    inv: &Inventory,
    target: &Layout,
    flags: WireFlags,
    grid: &Grid,
) -> Result<Validated, Rejection> {
    let udid = udid();
    validate(
        target,
        &WriteContext {
            source: Source::of(&udid, &src.session),
            inventory: inv,
            grid,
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
        source: Source::of(&udid, &src.session),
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

/// `target` is refused, and only because a page does not place provably (K8,
/// `Violation::PlacementUnknown`): a refusal the agreement tests accept, since tidy cannot know
/// how the phone places that page.
pub fn refused_for_placement(
    src: &Read,
    inv: &Inventory,
    target: &Layout,
    flags: WireFlags,
) -> bool {
    plan(src, inv, target, flags).is_err_and(|r| {
        r.violations()
            .iter()
            .all(|v| matches!(v, tidy_core::Violation::PlacementUnknown(_)))
    })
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
    )
}

/// The one date change a write makes (`DatePrecision::Seconds`): the `iconModDate` of an
/// app-like item, in a dock, page or folder list, cut to a whole second. Widgets, widget-like
/// items and every other date stay as read.
pub fn cut_icon_dates(v: &mut Value) {
    match v {
        Value::Array(items) => items.iter_mut().for_each(cut_icon_dates),
        Value::Dictionary(d) => {
            let s =
                |d: &Dictionary, k: &str| d.get(k).and_then(Value::as_string).map(str::to_owned);
            if s(d, "listType").as_deref() == Some("folder") {
                if let Some(lists) = d.get_mut("iconLists") {
                    cut_icon_dates(lists);
                }
                return;
            }
            let widgety = d.contains_key("elementType")
                || d.contains_key("gridSize")
                || d.contains_key("elements")
                || matches!(s(d, "iconType").as_deref(), Some("custom" | "widget"));
            let has_id = d.contains_key("displayIdentifier") || d.contains_key("bundleIdentifier");
            if !widgety
                && has_id
                && let Some(Value::Date(date)) = d.get_mut("iconModDate")
            {
                let mut x = Value::Date(*date);
                tidy_core::normalize_dates(&mut x);
                if let Value::Date(cut) = x {
                    *date = cut;
                }
            }
        }
        _ => {}
    }
}

pub fn dict_of(v: &Value) -> &Dictionary {
    v.as_dictionary().expect("a dictionary")
}
