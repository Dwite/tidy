//! Regression tests for the reviews of the write path (PR 11). Each fails on the reviewed head
//! (`f*` round 1, `r2_*` round 2): a write that moves, duplicates, drops or alters data the user
//! did not change is refused. All ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

#[path = "common/dates.rs"]
mod dates;

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::{Date, Dictionary, Value};
use proptest::prelude::*;
use sim_kit::{Read, plan, udid, uuids};
use tidy_core::{
    Container, DisplayId, FrameError, Grid, HelperList, Inventory, InventoryError, ItemId,
    KeepRule, Layout, PayloadError, Place, PlistFormat, RawError, RawInventory, RawReply, Session,
    Source, Tile, Violation, WireFlags, build_payload, decode_inventory, frame_set_icon_state,
    validate,
};

// ---- fixtures ---------------------------------------------------------------------------------

fn xml(body: &str) -> RawReply {
    sim_kit::xml_reply(&doc(body))
}

fn doc(body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>")
}

/// An inventory message from XML: `RawInventory` takes a protocol message, XML or binary.
fn xml_message(body: &str) -> tidy_core::RawMessage {
    sim_kit::xml_message(&doc(body))
}

/// An app as a real read shows it: fractional `iconModDate`.
fn app(id: &str) -> String {
    format!(
        "<dict><key>bundleIdentifier</key><string>{id}</string>\
         <key>bundleVersion</key><string>1</string>\
         <key>displayIdentifier</key><string>{id}</string>\
         <key>displayName</key><string>Fake</string>\
         <key>iconModDate</key><date>2026-09-01T10:00:01.375Z</date></dict>"
    )
}

/// `[dock, page, ...]`, each item already XML.
fn state(dock: &[String], pages: &[Vec<String>]) -> RawReply {
    let list = |items: &[String]| format!("<array>{}</array>", items.concat());
    let mut body = format!("<array>{}", list(dock));
    for p in pages {
        body.push_str(&list(p));
    }
    body.push_str("</array>");
    xml(&body)
}

fn inventory(ids: &[&str]) -> Inventory {
    typed_inventory(&ids.iter().map(|id| (*id, "User")).collect::<Vec<_>>()).unwrap()
}

/// An inventory of `(id, ApplicationType)` entries, as `decode_inventory` takes it.
fn typed_inventory(apps: &[(&str, &str)]) -> Result<Inventory, InventoryError> {
    let entries = apps.iter().fold(String::new(), |mut out, (id, kind)| {
        let _ = write!(
            out,
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>CFBundleDisplayName</key><string>Fake</string>\
             <key>ApplicationType</key><string>{kind}</string></dict>"
        );
        out
    });
    let raw = xml_message(&format!(
        "<dict><key>Status</key><string>Complete</string>\
         <key>LookupResult</key><dict>{entries}</dict></dict>"
    ));
    decode_inventory(
        &RawInventory::new(raw.clone(), &raw).unwrap(),
        &HelperList::default(),
    )
}

fn read_of(reply: RawReply) -> Read {
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
    Read { reply, session }
}

fn violations(src: &Read, inv: &Inventory, target: &Layout) -> Vec<Violation> {
    plan(src, inv, target, WireFlags::default())
        .err()
        .map(tidy_core::Rejection::into_violations)
        .unwrap_or_default()
}

fn page_place(l: &Layout, page: usize, index: usize) -> Place {
    Place {
        container: Container::Page(l.pages()[page].key()),
        index,
    }
}

fn iconlists(p: &tidy_core::WirePayload) -> &[Value] {
    p.state()
        .as_dictionary()
        .unwrap()
        .get("iconLists")
        .unwrap()
        .as_array()
        .unwrap()
}

const IDS: [&str; 6] = ["x.dock", "x.one", "x.two", "x.three", "x.bare", "x.lib"];

// ---- 2: locked pages --------------------------------------------------------------------------

/// Page 2 holds a bare string, so it is locked. Adding the same app from the library would put
/// it on the screen twice, and SpringBoard keeps one: maybe the new one.
#[test]
fn f2_an_app_on_a_locked_page_cannot_come_from_the_library_again() {
    let src = read_of(state(
        &[app("x.dock")],
        &[
            vec![app("x.one")],
            vec![app("x.two"), "<string>x.bare</string>".to_owned()],
        ],
    ));
    let inv = inventory(&IDS);
    let base = src.layout();
    assert!(base.pages()[1].lock().is_some());
    let icon = inv.library_icon("x.bare").unwrap();
    let target = base.from_library(icon, page_place(base, 0, 0)).unwrap();
    let v = violations(&src, &inv, &target);
    assert!(
        v.iter()
            .any(|x| matches!(x, Violation::DuplicateId(d) if d.as_str() == "x.bare")),
        "{v:?}"
    );
    // Round 3: the bare string reads back as a dictionary (K1), so the locked page cannot go
    // out as read, whatever the edit.
    let icon = inv.library_icon("x.lib").unwrap();
    let other = base.from_library(icon, page_place(base, 0, 0)).unwrap();
    assert_eq!(
        violations(&src, &inv, &other),
        [Violation::LockedPageUnsendable(base.pages()[1].key())]
    );
}

/// A legacy folder (`iconType: folder`) on a locked page would go out as read, and SpringBoard
/// drops such a folder with its apps (P5). No write is possible.
#[test]
fn f2_a_locked_page_with_a_legacy_folder_is_refused() {
    let legacy = format!(
        "<dict><key>displayName</key><string>Fake</string><key>iconType</key>\
         <string>folder</string><key>iconLists</key><array><array>{}</array></array></dict>",
        app("x.three")
    );
    let src = read_of(state(
        &[app("x.dock")],
        &[
            vec![app("x.one")],
            vec![app("x.two"), "<string>x.bare</string>".to_owned(), legacy],
        ],
    ));
    let inv = inventory(&IDS);
    let base = src.layout();
    let key = base.pages()[1].key();
    assert!(base.pages()[1].lock().is_some());
    assert_eq!(
        violations(&src, &inv, base),
        [Violation::LockedPageUnsendable(key)]
    );
}

// ---- 3: one read --------------------------------------------------------------------------------

/// A source is the bytes and the decode of one read. After a re-read, both are the new read's,
/// and the locked page goes out of the new bytes.
///
/// Round 3: a bare string is refused (K1), so the page is locked another way: the session
/// decodes with a folder page of 2 slots, and the phone's grid now has the default 9, so the
/// page is locked in the model and still in the form SpringBoard keeps.
#[test]
fn f3_a_source_is_bound_to_one_read() {
    let locked = |last: &str| {
        state(
            &[app("x.dock")],
            &[
                vec![app("x.one")],
                vec![
                    app("x.two"),
                    folder(
                        "",
                        &format!(
                            "<array>{}{}{}</array>",
                            app("x.lib"),
                            app("x.bare"),
                            app(last)
                        ),
                    ),
                ],
            ],
        )
    };
    let narrow = Arc::new(Grid {
        folder_page_slots: 2,
        ..Grid::default()
    });
    let a = locked("x.three");
    let b = locked("x.four");
    let mut session = Session::read(&a, narrow.clone(), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let u = udid();
    assert_eq!(Source::of(&u, &session).reply(), &a);
    session.reread(&b, narrow).unwrap();
    assert!(session.base().pages()[1].lock().is_some());
    let source = Source::of(&u, &session);
    assert_eq!(source.reply(), &b);
    assert!(std::ptr::eq(source.layout(), session.base()));

    let src = Read {
        reply: b.clone(),
        session,
    };
    let inv = inventory(&["x.dock", "x.one", "x.two", "x.lib", "x.bare", "x.four"]);
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    assert_eq!(iconlists(&built)[1], b.value().as_array().unwrap()[2]);
}

// ---- 4: opaque items keep their dates and their place -----------------------------------------

fn predictions() -> String {
    "<dict><key>displayIdentifier</key><string>x.predictions</string>\
     <key>elementType</key><string>appPredictions</string>\
     <key>gridSize</key><string>medium</string>\
     <key>futureDate</key><date>2026-09-01T10:00:02.625Z</date></dict>"
        .to_owned()
}

#[test]
fn f4_an_opaque_item_keeps_its_fractional_date() {
    // A widget-like item has a page of its own (K8).
    let src = read_of(state(
        &[app("x.dock")],
        &[vec![predictions()], vec![app("x.one"), app("x.two")]],
    ));
    let inv = inventory(&IDS);
    assert!(matches!(
        src.layout().pages()[0].tiles()[0],
        Tile::Opaque(_)
    ));
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    let page = iconlists(&built)[0].as_array().unwrap();
    let apps = iconlists(&built)[1].as_array().unwrap();
    let read = src.reply.value().as_array().unwrap()[1].as_array().unwrap();
    // The opaque item is byte for byte the read's, date included.
    assert_eq!(page[0], read[0]);
    let date = |v: &Value, k: &str| v.as_dictionary().unwrap().get(k).cloned().unwrap();
    assert_eq!(
        date(&page[0], "futureDate"),
        Value::Date(Date::from_xml_format("2026-09-01T10:00:02.625Z").unwrap())
    );
    // Only the modeled `iconModDate` of an app is cut.
    assert_eq!(
        date(&apps[0], "iconModDate"),
        Value::Date(Date::from_xml_format("2026-09-01T10:00:01Z").unwrap())
    );
}

#[test]
fn f4_an_opaque_item_cannot_be_dropped_or_moved() {
    let src = read_of(state(
        &[app("x.dock")],
        &[vec![predictions()], vec![app("x.one"), app("x.two")]],
    ));
    let inv = inventory(&IDS);
    let base = src.layout();

    // Dropped through the checked constructor: the layout is valid, the write is not.
    let dropped = Layout::new(
        base.grid().clone(),
        Arc::new(base.dock().to_vec()),
        vec![base.pages()[1].clone()],
    )
    .unwrap();
    let v = violations(&src, &inv, &dropped);
    assert!(
        v.iter().any(|x| matches!(x, Violation::OpaqueMoved(_))),
        "{v:?}"
    );

    // Moved: an app before it pushes it down a row.
    let icon = inv.library_icon("x.lib").unwrap();
    let moved = base.from_library(icon, page_place(base, 0, 0)).unwrap();
    let v = violations(&src, &inv, &moved);
    assert!(
        v.iter().any(|x| matches!(x, Violation::OpaqueMoved(_))),
        "{v:?}"
    );

    // An app on another page leaves it in place.
    let icon = inv.library_icon("x.lib").unwrap();
    let after = base.from_library(icon, page_place(base, 1, 2)).unwrap();
    assert_eq!(violations(&src, &inv, &after), []);
}

/// An opaque item of its own page, whose display id is `id`.
fn opaque_named(id: &str) -> String {
    predictions().replace("x.predictions", id)
}

#[test]
fn f4_the_lost_opaque_items_come_in_one_fixed_order() {
    // Same-length ids: an order by the length-only `Debug` of an id would keep the map's order.
    let ids = ["x.p3", "x.p0", "x.p5", "x.p1", "x.p4", "x.p2"];
    let mut pages: Vec<Vec<String>> = ids.iter().map(|id| vec![opaque_named(id)]).collect();
    pages.push(vec![app("x.one"), app("x.two")]);
    let src = read_of(state(&[app("x.dock")], &pages));
    let inv = inventory(&IDS);
    let base = src.layout();
    let dropped = Layout::new(
        base.grid().clone(),
        Arc::new(base.dock().to_vec()),
        vec![base.pages()[ids.len()].clone()],
    )
    .unwrap();
    let mut want: Vec<ItemId> = ids
        .iter()
        .map(|id| ItemId::Display(DisplayId::parse(id).unwrap()))
        .collect();
    want.sort();
    // Every run builds a new map with a new hash seed.
    for run in 0..32 {
        let got: Vec<ItemId> = violations(&src, &inv, &dropped)
            .into_iter()
            .filter_map(|v| match v {
                Violation::OpaqueMoved(id) => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(got, want, "run {run}");
    }
}

// ---- 5: one placement rule ----------------------------------------------------------------------

/// `[app, medium widget, app]`: first fit puts the last app at cell 1, the order-preserving rule a
/// read implies at cell 12. Tidy cannot know which the phone uses, so it refuses the page.
#[test]
fn f5_a_page_the_two_placement_rules_disagree_on_is_refused() {
    let widget = "<dict><key>elementType</key><string>widget</string>\
                  <key>iconType</key><string>custom</string>\
                  <key>displayIdentifier</key><string>5E7C0000-0000-4000-8000-000000000001</string>\
                  <key>gridSize</key><string>medium</string></dict>";
    let src = read_of(state(
        &[app("x.dock")],
        &[vec![app("x.one"), widget.to_owned(), app("x.two")]],
    ));
    let inv = inventory(&IDS);
    let key = src.layout().pages()[0].key();
    let cells = tidy_core::place_page(
        &Grid::default(),
        src.layout().pages()[0].tiles(),
        &tidy_core::Pins::default(),
    )
    .unwrap();
    assert_eq!(cells.iter().map(|c| c.get()).collect::<Vec<_>>(), [0, 4, 1]);
    assert_eq!(
        violations(&src, &inv, src.layout()),
        [Violation::PlacementUnknown(key)]
    );
}

// ---- 6: dates a plist cannot print --------------------------------------------------------------

fn binary(v: &Value) -> Bytes {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    Bytes::from(out)
}

fn dated_state(d: Date) -> Value {
    let mut icon = Dictionary::new();
    icon.insert("bundleIdentifier".into(), "x.one".into());
    icon.insert("displayIdentifier".into(), "x.one".into());
    icon.insert("iconModDate".into(), Value::Date(d));
    icon.insert("x-seen".into(), Value::Date(d));
    Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(vec![Value::Dictionary(icon)]),
    ])
}

/// 0000-01-01T00:00:00Z, in seconds before the Unix epoch.
const YEAR_ZERO: u64 = 62_167_219_200;
/// 9999-12-31T23:59:59Z, in seconds after the Unix epoch.
const LAST_SECOND: u64 = 253_402_300_799;

/// `secs` seconds before the Unix epoch, or `None` where `SystemTime` cannot hold it (Windows
/// starts at 1601, so neither tidy nor the plist crate can meet such a date there).
fn before_epoch(secs: u64) -> Option<Date> {
    UNIX_EPOCH
        .checked_sub(Duration::from_secs(secs))
        .map(Date::from)
}

#[test]
fn f6_a_date_before_year_zero_is_a_typed_error() {
    let (Some(before), Some(first)) = (before_epoch(YEAR_ZERO + 1), before_epoch(YEAR_ZERO)) else {
        return;
    };
    let bytes = binary(&dated_state(before));
    assert_eq!(RawReply::parse(bytes), Err(RawError::DateOutOfRange));
    assert_eq!(
        frame_set_icon_state(&Value::Date(before), PlistFormat::Xml),
        Err(FrameError::DateOutOfRange)
    );
    assert!(RawReply::parse(binary(&dated_state(first))).is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Any date a binary plist can carry: decode, validate and build never panic.
    #[test]
    fn f6_no_date_panics(secs in -400_000_000_000i64..400_000_000_000i64, nanos in 0u32..1_000_000_000) {
        let magnitude = Duration::new(secs.unsigned_abs(), nanos);
        let t = if secs < 0 { UNIX_EPOCH.checked_sub(magnitude) } else { UNIX_EPOCH.checked_add(magnitude) };
        let Some(t) = t else { return Ok(()) };
        // Round 2: a date the parse refuses is refused as out of range, never as a plist error.
        let in_range = match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d < Duration::from_secs(LAST_SECOND + 1),
            Err(e) => e.duration() <= Duration::from_secs(YEAR_ZERO),
        };
        let parsed = RawReply::parse(binary(&dated_state(Date::from(t))));
        let reply = match parsed {
            Ok(reply) => {
                prop_assert!(in_range, "{secs}");
                reply
            }
            // Where `SystemTime` steps more than 1 ns (Windows), a fraction it cannot hold is
            // refused before the range check (see `common/dates.rs`). With 1 ns steps, never.
            Err(RawError::NonCanonicalDate) => {
                // The seconds since 2001 the writer put in the binary date, as `plist` computes them.
                // 2001-01-01T00:00:00Z.
                let plist_epoch = UNIX_EPOCH + Duration::from_hours(271_752);
                let written = match t.duration_since(plist_epoch) {
                    Ok(d) => d.as_secs_f64(),
                    Err(e) => -e.duration().as_secs_f64(),
                };
                let tick = dates::system_time_tick();
                prop_assert!(tick != 1 && !dates::date_round_trips(written, tick), "{secs}");
                return Ok(());
            }
            Err(e) => {
                prop_assert_eq!(e, RawError::DateOutOfRange);
                // In range and still refused only within a second of where `SystemTime` ends.
                let floor = magnitude.checked_add(Duration::from_secs(1)).and_then(|m| UNIX_EPOCH.checked_sub(m));
                prop_assert!(!in_range || (secs < 0 && floor.is_none()), "{secs}");
                return Ok(());
            }
        };
        let src = read_of(reply);
        let inv = inventory(&["x.one"]);
        for format in [PlistFormat::Xml, PlistFormat::Binary] {
            let flags = WireFlags { plist_format: format, ..WireFlags::default() };
            if let Ok(v) = plan(&src, &inv, src.layout(), flags) {
                let _ = build_payload(&v, &inv, &mut uuids());
            }
        }
        let _ = frame_set_icon_state(&Value::Date(Date::from(t)), PlistFormat::Xml);
        let _ = SystemTime::from(Date::from(t));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Round 2: XML dates near both ends of the range, with any offset. The parse never panics;
    /// a date it takes is in range, a date it refuses for its range is `DateOutOfRange`.
    /// Round 3: the date element also comes with an attribute holding a quoted `/>` (the
    /// bypass of the hand scanner), or after a comment, CDATA or a processing instruction that
    /// holds a `<date>` of its own.
    #[test]
    fn r2_f5_no_xml_date_panics(
        wrap in 0..6usize,
        // Half the cases sit on the first or last day of the range, where an offset crosses it.
        (year, month, day) in prop_oneof![
            Just((9999u16, 12u8, 31u8)),
            Just((0, 1, 1)),
            (
                prop::sample::select(vec![0u16, 1, 1600, 1601, 9998, 9999]),
                prop::sample::select(vec![1u8, 2, 12]),
                prop::sample::select(vec![1u8, 28, 31]),
            ),
            (
                prop::sample::select(vec![0u16, 1, 1600, 1601, 9998, 9999]),
                prop::sample::select(vec![1u8, 2, 12]),
                prop::sample::select(vec![1u8, 28, 31]),
            ),
        ],
        (hour, minute, second) in (0u8..24, 0u8..60, 0u8..61),
        fraction in prop::option::of(0u32..1000),
        offset in prop::option::of((any::<bool>(), 0u8..24, 0u8..60)),
    ) {
        let mut text = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
        if let Some(f) = fraction {
            let _ = write!(text, ".{f:03}");
        }
        match offset {
            None => text.push('Z'),
            Some((minus, h, m)) => {
                let _ = write!(text, "{}{h:02}:{m:02}", if minus { '-' } else { '+' });
            }
        }
        let element = match wrap {
            0 => format!("<date>{text}</date>"),
            1 => format!("<date a=\"/>\">{text}</date>"),
            2 => format!("<date a='/>' b=\"x\">{text}</date>"),
            3 => format!("<!-- <date>{text}</date> --><date>{text}</date>"),
            4 => format!("<![CDATA[<date>]]><date>{text}</date>"),
            _ => format!("<?x <date/> ?><date>{text}</date>"),
        };
        // A reply is binary only; the XML path is the strict message parse.
        prop_assert_eq!(RawReply::parse(xml_element(&element)), Err(RawError::NotBinary));
        match tidy_core::RawMessage::parse(xml_element(&element)) {
            Ok(reply) => {
                let mut dates = Vec::new();
                collect_dates(reply.value(), &mut dates);
                for d in dates {
                    let ok = match SystemTime::from(d).duration_since(UNIX_EPOCH) {
                        Ok(after) => after < Duration::from_secs(LAST_SECOND + 1),
                        Err(e) => e.duration() <= Duration::from_secs(YEAR_ZERO),
                    };
                    prop_assert!(ok, "{text}");
                }
            }
            // Out of range, a date outside the strict form (a leap second, a day the month
            // does not have), or a wrapper the strict grammar refuses.
            Err(e) => prop_assert!(
                matches!(
                    e,
                    RawError::DateOutOfRange
                        | RawError::XmlDate
                        | RawError::XmlCdata
                        | RawError::XmlForm(_)
                ),
                "{text}: {e:?}"
            ),
        }
    }
}

fn collect_dates(v: &Value, out: &mut Vec<Date>) {
    match v {
        Value::Date(d) => out.push(*d),
        Value::Array(a) => a.iter().for_each(|x| collect_dates(x, out)),
        Value::Dictionary(d) => d.values().for_each(|x| collect_dates(x, out)),
        _ => {}
    }
}

// ---- 7: size and depth ----------------------------------------------------------------------

/// An opaque item whose `blob` key points 16 times at one 1.1 MiB data object: under 2 MiB as
/// a binary plist, over 16 MiB as a value.
fn shared_blob_state() -> Value {
    let blob = Value::Data(vec![0x5A; 1_100_000]);
    let mut item = Dictionary::new();
    item.insert("displayIdentifier".into(), "x.predictions".into());
    item.insert("elementType".into(), "appPredictions".into());
    item.insert("gridSize".into(), "medium".into());
    item.insert("blob".into(), Value::Array(vec![blob; 16]));
    let mut one = Dictionary::new();
    one.insert("bundleIdentifier".into(), "x.one".into());
    one.insert("displayIdentifier".into(), "x.one".into());
    Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(vec![Value::Dictionary(item)]),
        Value::Array(vec![Value::Dictionary(one)]),
    ])
}

#[test]
fn f7_shared_references_count_at_their_expanded_size() {
    let bytes = binary(&shared_blob_state());
    assert!(bytes.len() < 2 * 1024 * 1024, "{}", bytes.len());
    let limits = tidy_core::DecodeLimits {
        max_bytes: 16 * 1024 * 1024,
        ..tidy_core::DecodeLimits::default()
    };
    assert_eq!(
        RawReply::parse_with(bytes.clone(), &limits).unwrap_err(),
        RawError::ExpandsTooLarge {
            max: 16 * 1024 * 1024
        }
    );

    // Within the read limits, the write limit still refuses it, before a frame is buffered.
    let src = read_of(RawReply::parse(bytes).unwrap());
    let inv = inventory(&["x.one"]);
    for format in [PlistFormat::Xml, PlistFormat::Binary] {
        let flags = WireFlags {
            plist_format: format,
            ..WireFlags::default()
        };
        let v = plan(&src, &inv, src.layout(), flags).unwrap();
        assert_eq!(
            build_payload(&v, &inv, &mut uuids()).unwrap_err(),
            PayloadError::Frame(FrameError::OverLimit {
                max: 16 * 1024 * 1024
            })
        );
    }
}

#[test]
fn f7_a_request_deeper_than_the_write_limit_is_refused() {
    let nest = format!("{}{}", "<array>".repeat(32), "</array>".repeat(32));
    let item = format!(
        "<dict><key>displayIdentifier</key><string>x.predictions</string>\
         <key>elementType</key><string>appPredictions</string>\
         <key>gridSize</key><string>medium</string><key>nest</key>{nest}</dict>"
    );
    let src = read_of(state(&[], &[vec![item], vec![app("x.one")]]));
    let inv = inventory(&["x.one"]);
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    assert_eq!(
        build_payload(&v, &inv, &mut uuids()).unwrap_err(),
        PayloadError::Frame(FrameError::TooDeep { max: 32 })
    );
    // The fake SpringBoard refuses the same nesting: the limits match.
    let mut req = Dictionary::new();
    req.insert("command".into(), "setIconState".into());
    req.insert("iconState".into(), src.reply.value().clone());
    let mut d = tidy_sim::SimDevice::new(tidy_sim::fixture::demo(), tidy_sim::Quirks::ideal());
    let mut bytes = Vec::new();
    Value::Dictionary(req).to_writer_xml(&mut bytes).unwrap();
    assert!(matches!(
        d.set_icon_state(&bytes).outcome,
        tidy_sim::SetOutcome::Rejected(tidy_sim::Reject::TooDeep)
    ));
}

// ---- 8: redacted Debug ----------------------------------------------------------------------

#[test]
fn f8_debug_never_prints_names_or_ids() {
    let secret = "com.example.secret";
    let src = read_of(state(&[app(secret)], &[vec![app("x.one")]]));
    let inv = inventory(&[secret, "x.one"]);
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    let u = udid();
    let source = Source::of(&u, &src.session);
    // Round 2: no hash prefix either, and the inventory prints counts only.
    let hex = |b: &[u8]| format!("{:02x}{:02x}", b[0], b[1]);
    let (hash, stamp) = (hex(built.hash()), hex(inv.stamp().as_bytes()));
    for text in [
        format!("{v:?}"),
        format!("{built:?}"),
        format!("{source:?}"),
        format!("{inv:?}"),
    ] {
        assert!(!text.contains(secret), "{text}");
        assert!(!text.contains("Fake"), "{text}");
        assert!(!text.contains(&hash) && !text.contains(&stamp), "{text}");
        assert!(text.len() < 400, "{text}");
    }
    let _ = validate;
}

// ---- round 2 ----------------------------------------------------------------------------------

/// The violations of the unchanged source, which must refuse.
fn refused(src: &Read, inv: &Inventory) -> Vec<Violation> {
    let v = violations(src, inv, src.layout());
    assert!(!v.is_empty(), "the unchanged source validated");
    v
}

fn not_kept(v: &[Violation], rule: KeepRule) -> bool {
    v.iter()
        .any(|x| matches!(x, Violation::NotKept { rule: r, .. } if *r == rule))
}

/// 1: a source that already repeats an id cannot repeat it in the write. SpringBoard keeps one
/// copy (the sim: `DuplicateDropped`).
#[test]
fn r2_f1_a_repeated_id_is_refused_whatever_the_source_had() {
    let src = read_of(state(
        &[],
        &[vec![app("x.one"), app("x.two")], vec![app("x.one")]],
    ));
    let inv = inventory(&["x.one", "x.two"]);
    let v = refused(&src, &inv);
    assert!(
        v.iter()
            .any(|x| matches!(x, Violation::DuplicateId(d) if d.as_str() == "x.one")),
        "{v:?}"
    );
    // A bare string on a locked page and a dictionary on a page are the same id.
    let src = read_of(state(
        &[],
        &[
            vec![app("x.one")],
            vec![app("x.two"), "<string>x.one</string>".to_owned()],
        ],
    ));
    let v = refused(&src, &inv);
    assert!(
        v.iter().any(|x| matches!(x, Violation::DuplicateId(_))),
        "{v:?}"
    );
}

/// 2: an app of the source that the inventory lookup no longer lists, and an item with no id,
/// are refused. SpringBoard drops both (`UnknownAppDropped`, `MalformedItemDropped`).
#[test]
fn r2_f2_an_item_of_the_source_that_would_vanish_is_refused() {
    let src = read_of(state(&[app("x.dock")], &[vec![app("x.one"), app("x.two")]]));
    // Removed between the layout read and the lookup.
    let inv = inventory(&["x.dock", "x.one"]);
    assert_eq!(
        refused(&src, &inv),
        [Violation::NotInstalled(
            tidy_core::DisplayId::parse("x.two").unwrap()
        )]
    );

    let no_id = "<dict><key>displayName</key><string>Fake</string>\
                 <key>x-tidy</key><integer>1</integer></dict>"
        .to_owned();
    let src = read_of(state(&[], &[vec![app("x.one"), no_id]]));
    let inv = inventory(&["x.one"]);
    let v = refused(&src, &inv);
    assert!(not_kept(&v, KeepRule::ItemId), "{v:?}");

    // An id key of the wrong type is no usable id either.
    let bad_key = "<dict><key>bundleIdentifier</key><string>x.two</string>\
                   <key>displayIdentifier</key><integer>2</integer></dict>"
        .to_owned();
    let src = read_of(state(&[], &[vec![app("x.one"), bad_key]]));
    let inv = inventory(&["x.one", "x.two"]);
    let v = refused(&src, &inv);
    assert!(not_kept(&v, KeepRule::ItemId), "{v:?}");
}

fn folder(extra: &str, pages: &str) -> String {
    format!(
        "<dict><key>displayName</key><string>Fake</string>{extra}\
         <key>iconLists</key><array>{pages}</array>\
         <key>listType</key><string>folder</string></dict>"
    )
}

/// 3a: a folder with an empty page goes out as read on a locked page, and SpringBoard drops the
/// empty page (`EmptyFolderDropped` for the page). Refused.
#[test]
fn r2_f3_a_locked_folder_with_an_empty_page_is_refused() {
    let f = folder("", &format!("<array/><array>{}</array>", app("x.child")));
    let src = read_of(state(&[], &[vec![app("x.one")], vec![app("x.two"), f]]));
    let base = src.layout();
    assert!(base.pages()[1].lock().is_some());
    let inv = inventory(&["x.one", "x.two", "x.child"]);
    assert_eq!(
        refused(&src, &inv),
        [Violation::LockedPageUnsendable(base.pages()[1].key())]
    );
}

/// 3b: a modeled folder keeps an `iconType` that is not `folder` in its model, and the write
/// refuses it: the phone's handling of an unknown value is not known, and dropping the key is
/// data loss. Only `iconType: folder` is cut (P5).
#[test]
fn r2_f3_a_folder_with_an_unknown_icon_type_keeps_it_and_is_refused() {
    let f = folder(
        "<key>iconType</key><string>future</string>",
        &format!("<array>{}{}</array>", app("x.child"), app("x.child2")),
    );
    let src = read_of(state(&[], &[vec![app("x.one"), f]]));
    let base = src.layout();
    assert!(base.pages()[0].lock().is_none());
    let Tile::Folder(fo) = &base.pages()[0].tiles()[1] else {
        panic!("a folder")
    };
    assert_eq!(fo.rest().get_str("iconType"), Some("future"));
    let inv = inventory(&["x.one", "x.child", "x.child2"]);
    let v = refused(&src, &inv);
    assert!(not_kept(&v, KeepRule::FolderIconType), "{v:?}");

    // The legacy marker is still cut and the folder goes out with `listType` (P5).
    let f = folder(
        "<key>iconType</key><string>folder</string>",
        &format!("<array>{}{}</array>", app("x.child"), app("x.child2")),
    );
    let src = read_of(state(&[], &[vec![app("x.one"), f]]));
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    let out = iconlists(&built)[0].as_array().unwrap()[1]
        .as_dictionary()
        .unwrap();
    assert!(!out.contains_key("iconType"));
}

fn widget(unique: &str) -> String {
    format!(
        "<dict><key>displayIdentifier</key><string>x.widget.one</string>\
         <key>elementType</key><string>widget</string>\
         <key>gridSize</key><string>small</string>{unique}\
         <key>userSelectedElementIdentifier</key><string>old-config</string></dict>"
    )
}

/// 4: a configured single widget whose `uniqueIdentifier` is not a non-empty string would go
/// out without a usable one, and SpringBoard gives it a new id: its settings are lost (P12).
#[test]
fn r2_f4_a_malformed_unique_identifier_is_refused() {
    let inv = inventory(&["x.one"]);
    for unique in [
        "<key>uniqueIdentifier</key><false/>",
        "<key>uniqueIdentifier</key><string></string>",
        "<key>uniqueIdentifier</key><integer>3</integer>",
    ] {
        let src = read_of(state(&[], &[vec![widget(unique)], vec![app("x.one")]]));
        let v = refused(&src, &inv);
        assert!(not_kept(&v, KeepRule::WidgetId), "{unique}: {v:?}");
    }
    // No `uniqueIdentifier` at all: the P12 repair adds one, and the write goes.
    let src = read_of(state(&[], &[vec![widget("")], vec![app("x.one")]]));
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    let w = iconlists(&built)[0].as_array().unwrap()[0]
        .as_dictionary()
        .unwrap();
    assert_eq!(
        w.get("uniqueIdentifier").and_then(Value::as_string),
        Some("old-config")
    );
}

fn xml_dated(date: &str) -> Bytes {
    xml_element(&format!("<date>{date}</date>"))
}

/// A read whose app carries `element` as its `iconModDate`.
fn xml_element(element: &str) -> Bytes {
    Bytes::from(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><array><array/>\
         <array><dict><key>bundleIdentifier</key><string>x.one</string>\
         <key>displayIdentifier</key><string>x.one</string>\
         <key>iconModDate</key>{element}</dict></array></array></plist>"
    ))
}

/// 5: an XML date whose offset moves it past year 9999 in UTC panicked inside `plist`. Now a
/// typed error, as is a binary date at year 10000.
#[test]
fn r2_f5_dates_past_the_range_are_typed_errors() {
    let message = |d: &str| tidy_core::RawMessage::parse(xml_dated(d)).map(|_| ());
    assert_eq!(
        message("9999-12-31T23:30:00-01:00"),
        Err(RawError::DateOutOfRange)
    );
    assert_eq!(message("9999-12-31T22:30:00-01:00"), Ok(()));
    let year_10000 = UNIX_EPOCH + Duration::from_secs(LAST_SECOND + 1);
    assert_eq!(
        RawReply::parse(binary(&dated_state(Date::from(year_10000)))),
        Err(RawError::DateOutOfRange)
    );
}

/// 6: core applies the device crate's `ApplicationType` allowlist: one `Usr` entry next to a
/// `User` one fails the whole inventory instead of leaving that app out of `ignored`.
#[test]
fn r2_f6_an_unknown_application_type_fails_the_inventory() {
    assert_eq!(
        typed_inventory(&[("x.one", "User"), ("x.two", "Usr")]).unwrap_err(),
        InventoryError::Malformed("an entry has an unknown ApplicationType")
    );
    for known in tidy_core::AppType::known() {
        assert!(typed_inventory(&[("x.one", "User"), ("x.two", known.as_str())]).is_ok());
    }
}

/// 7: an item over the write limit is refused while the state is assembled. The end-to-end
/// result; the order (before the copy) is the unit test
/// `payload::tests::self_check::the_write_budget_stops_assembly_at_the_item`.
#[test]
fn r2_f7_a_modeled_app_over_the_write_limit_is_refused() {
    let mut icon = Dictionary::new();
    icon.insert("bundleIdentifier".into(), "x.one".into());
    icon.insert("displayIdentifier".into(), "x.one".into());
    icon.insert("x-blob".into(), Value::Data(vec![0x5A; 17 * 1024 * 1024]));
    let state = Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(vec![Value::Dictionary(icon)]),
    ]);
    let src = read_of(RawReply::parse(binary(&state)).unwrap());
    let inv = inventory(&["x.one"]);
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    assert_eq!(
        build_payload(&v, &inv, &mut uuids()).unwrap_err(),
        PayloadError::Frame(FrameError::OverLimit {
            max: 16 * 1024 * 1024
        })
    );
}
