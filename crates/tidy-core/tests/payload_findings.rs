//! Regression tests for the review of the write path (PR 11). Each fails on the reviewed head:
//! a write that moves, duplicates, drops or alters data the user did not change is refused.
//! All ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::{Date, Dictionary, Value};
use proptest::prelude::*;
use sim_kit::{Read, plan, udid, uuids};
use tidy_core::{
    Container, FrameError, Grid, HelperList, Inventory, Layout, PayloadError, Place, PlistFormat,
    RawError, RawInventory, RawReply, Session, Source, Tile, Violation, WireFlags, build_payload,
    decode_inventory, frame_set_icon_state, validate,
};

// ---- fixtures ---------------------------------------------------------------------------------

fn xml(body: &str) -> RawReply {
    RawReply::parse(Bytes::from(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>"
    )))
    .unwrap()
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
    let entries = ids.iter().fold(String::new(), |mut out, id| {
        let _ = write!(
            out,
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>ApplicationType</key><string>User</string></dict>"
        );
        out
    });
    let raw = xml(&format!(
        "<dict><key>Status</key><string>Complete</string>\
         <key>LookupResult</key><dict>{entries}</dict></dict>"
    ));
    decode_inventory(
        &RawInventory::new(raw.clone(), &raw).unwrap(),
        &HelperList::default(),
    )
    .unwrap()
}

fn read_of(reply: RawReply) -> Read {
    let session = Session::read(&reply, Arc::new(Grid::default())).unwrap().0;
    Read { reply, session }
}

fn violations(src: &Read, inv: &Inventory, target: &Layout) -> Vec<Violation> {
    plan(src, inv, target, WireFlags::default())
        .err()
        .map(tidy_core::Rejection::into_violations)
        .unwrap_or_default()
}

fn page_place(l: &Layout, page: usize, index: u8) -> Place {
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
    // The same edit with an app that is not on the screen is fine.
    let icon = inv.library_icon("x.lib").unwrap();
    let ok = base.from_library(icon, page_place(base, 0, 0)).unwrap();
    assert_eq!(violations(&src, &inv, &ok), []);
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
#[test]
fn f3_a_source_is_bound_to_one_read() {
    let locked = |bare: &str| {
        state(
            &[app("x.dock")],
            &[
                vec![app("x.one")],
                vec![app("x.two"), format!("<string>{bare}</string>")],
            ],
        )
    };
    let a = locked("x.bare");
    let b = locked("x.three");
    let mut session = Session::read(&a, Arc::new(Grid::default())).unwrap().0;
    let u = udid();
    assert_eq!(Source::of(&u, &session).reply(), &a);
    session.reread(&b, Arc::new(Grid::default())).unwrap();
    let source = Source::of(&u, &session);
    assert_eq!(source.reply(), &b);
    assert!(std::ptr::eq(source.layout(), session.base()));

    let src = Read {
        reply: b.clone(),
        session,
    };
    let inv = inventory(&IDS);
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    assert_eq!(iconlists(&built)[1], b.value().as_array().unwrap()[2]);
}

// ---- 4: opaque items keep their dates and their place -----------------------------------------

fn predictions() -> String {
    "<dict><key>elementType</key><string>appPredictions</string>\
     <key>gridSize</key><string>medium</string>\
     <key>futureDate</key><date>2026-09-01T10:00:02.625Z</date></dict>"
        .to_owned()
}

#[test]
fn f4_an_opaque_item_keeps_its_fractional_date() {
    let src = read_of(state(
        &[app("x.dock")],
        &[vec![predictions(), app("x.one"), app("x.two")]],
    ));
    let inv = inventory(&IDS);
    assert!(matches!(
        src.layout().pages()[0].tiles()[0],
        Tile::Opaque(_)
    ));
    let v = plan(&src, &inv, src.layout(), WireFlags::default()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    let page = iconlists(&built)[0].as_array().unwrap();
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
        date(&page[1], "iconModDate"),
        Value::Date(Date::from_xml_format("2026-09-01T10:00:01Z").unwrap())
    );
}

#[test]
fn f4_an_opaque_item_cannot_be_dropped_or_moved() {
    let src = read_of(state(
        &[app("x.dock")],
        &[vec![predictions(), app("x.one"), app("x.two")]],
    ));
    let inv = inventory(&IDS);
    let base = src.layout();
    let p = &base.pages()[0];

    // Dropped through the checked constructor: the layout is valid, the write is not.
    let without =
        tidy_core::Page::new(p.key(), p.tiles()[1..].to_vec(), tidy_core::Pins::default());
    let dropped = Layout::new(
        base.grid().clone(),
        Arc::new(base.dock().to_vec()),
        vec![Arc::new(without)],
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

    // An app after it leaves it in place.
    let icon = inv.library_icon("x.lib").unwrap();
    let after = base.from_library(icon, page_place(base, 0, 3)).unwrap();
    assert_eq!(violations(&src, &inv, &after), []);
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
        let Ok(reply) = RawReply::parse(binary(&dated_state(Date::from(t)))) else { return Ok(()) };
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

// ---- 7: size and depth ----------------------------------------------------------------------

/// An opaque item whose `blob` key points 16 times at one 1.1 MiB data object: under 2 MiB as
/// a binary plist, over 16 MiB as a value.
fn shared_blob_state() -> Value {
    let blob = Value::Data(vec![0x5A; 1_100_000]);
    let mut item = Dictionary::new();
    item.insert("elementType".into(), "appPredictions".into());
    item.insert("gridSize".into(), "medium".into());
    item.insert("blob".into(), Value::Array(vec![blob; 16]));
    let mut one = Dictionary::new();
    one.insert("bundleIdentifier".into(), "x.one".into());
    one.insert("displayIdentifier".into(), "x.one".into());
    Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(vec![Value::Dictionary(item), Value::Dictionary(one)]),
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
        "<dict><key>elementType</key><string>appPredictions</string>\
         <key>gridSize</key><string>medium</string><key>nest</key>{nest}</dict>"
    );
    let src = read_of(state(&[], &[vec![item, app("x.one")]]));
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
    for text in [
        format!("{v:?}"),
        format!("{built:?}"),
        format!("{source:?}"),
    ] {
        assert!(!text.contains(secret), "{text}");
        assert!(!text.contains("Fake"), "{text}");
        assert!(text.len() < 400, "{text}");
    }
    let _ = validate;
}
