//! Regression tests for the third review of the write path (PR 11). Each fails on e089d00: a
//! write the phone changes is refused, or (finding 1) a real phone's own layout is no longer
//! refused. All ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use plist::{Date, Dictionary, Value};
use sim_kit::{Read, plan, udid, uuids};
use tidy_core::{
    DEVICE_MAX_PAGES, Grid, HelperList, Inventory, KeepRule, RawError, RawInventory, RawReply,
    Session, Source, Violation, WireFlags, WriteContext, build_payload, decode_inventory, validate,
};
use tidy_sim::{Quirks, SetNote, SetOutcome, SimDevice};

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

fn read_of(reply: RawReply) -> Read {
    read_on(reply, Grid::default())
}

fn read_on(reply: RawReply, grid: Grid) -> Read {
    let session = Session::read(&reply, Arc::new(grid), &tidy_core::Looks::new())
        .unwrap()
        .0;
    Read { reply, session }
}

/// One `Lookup` entry, as Installation Proxy sends it.
struct Entry<'a> {
    id: &'a str,
    kind: &'a str,
    /// `IsPlaceholder` and `IsDemotedApp`.
    demoted: bool,
}

fn inventory_of(entries: &[Entry<'_>]) -> Inventory {
    let mut body = String::new();
    for e in entries {
        let _ = write!(
            body,
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>CFBundleDisplayName</key><string>Fake</string>\
             <key>ApplicationType</key><string>{kind}</string>{flags}</dict>",
            id = e.id,
            kind = e.kind,
            flags = if e.demoted {
                "<key>IsPlaceholder</key><true/><key>IsDemotedApp</key><true/>"
            } else {
                ""
            },
        );
    }
    let raw = xml_message(&format!(
        "<dict><key>Status</key><string>Complete</string>\
         <key>LookupResult</key><dict>{body}</dict></dict>"
    ));
    decode_inventory(
        &RawInventory::new(raw.clone(), &raw).unwrap(),
        &HelperList::default(),
    )
    .unwrap()
}

fn user_inventory(ids: &[&str]) -> Inventory {
    let entries: Vec<Entry<'_>> = ids
        .iter()
        .map(|id| Entry {
            id,
            kind: "User",
            demoted: false,
        })
        .collect();
    inventory_of(&entries)
}

fn app(id: &str) -> String {
    format!(
        "<dict><key>bundleIdentifier</key><string>{id}</string>\
         <key>displayIdentifier</key><string>{id}</string></dict>"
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

fn violations(src: &Read, inv: &Inventory) -> Vec<Violation> {
    plan(src, inv, src.layout(), WireFlags::default())
        .err()
        .map(tidy_core::Rejection::into_violations)
        .unwrap_or_default()
}

fn binary(v: &Value) -> Bytes {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    Bytes::from(out)
}

/// The icon state as a request frame, without tidy's checks: what a write that skipped them
/// would send.
fn frame(state: &Value) -> Bytes {
    tidy_core::frame_set_icon_state(state, tidy_core::PlistFormat::Xml).unwrap()
}

/// Send `state` to `dev` as it is. The notes of the applied write.
fn send_raw(dev: &mut SimDevice, state: &Value) -> Vec<SetNote> {
    match dev.set_icon_state(&frame(state)).outcome {
        SetOutcome::Applied(notes) => notes,
        SetOutcome::Rejected(why) => panic!("the sim rejected the state: {why:?}"),
    }
}

// ---- 1: liveness on a real phone's shapes -----------------------------------------------------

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

/// `iconModDate` number `n`: whole seconds for the first two, a fraction for the others.
fn icon_date(n: usize) -> Value {
    let whole = UNIX_EPOCH + Duration::from_secs(1_780_000_000 + 1_000 * n as u64);
    let at = if n < 2 {
        whole
    } else {
        whole + Duration::from_millis(125 + (n as u64 % 7) * 125)
    };
    Value::Date(Date::from(at))
}

/// The ids and shapes of a real phone's read (round 3, finding 1), all fake. Binary plist in
/// list form, no `formatVersion`: a 4-slot dock and 4 pages; 13 folders (12 of 1 page, 1 of
/// 2), at most 9 items per folder page; 104 app dictionaries; 22 offloaded
/// `{displayIdentifier, displayName}` items, all in folders; 2 Safari-like web apps
/// `{bundleIdentifier, displayIdentifier, iconLists: [], iconType: "app"}` and 1 web clip; no
/// widgets; 103 of the 105 `iconModDate` values fractional.
struct RealShape {
    reply: RawReply,
    apps: Vec<String>,
    offloaded: Vec<String>,
    web: Vec<String>,
}

const BROWSER: &str = "x.sys.browser";

fn real_shape() -> RealShape {
    let mut apps = Vec::new();
    // App `n` has date `n`; the web clip has the last one.
    let app = |apps: &mut Vec<String>| {
        let n = apps.len();
        let id = format!("x.app.{n:03}");
        apps.push(id.clone());
        dict(vec![
            ("bundleIdentifier", s(&id)),
            ("bundleVersion", s("1")),
            ("displayIdentifier", s(&id)),
            ("displayName", s("Fake")),
            ("iconModDate", icon_date(n)),
        ])
    };
    let mut offloaded = Vec::new();
    let demoted = |offloaded: &mut Vec<String>| {
        let id = format!("x.off.{:02}", offloaded.len());
        offloaded.push(id.clone());
        dict(vec![
            ("displayIdentifier", s(&id)),
            ("displayName", s("Fake")),
        ])
    };
    let dock: Vec<Value> = (0..4).map(|_| app(&mut apps)).collect();

    // 13 folders, 72 items: 50 apps and 22 offloaded icons. Folder 0 has 2 pages (9 + 3).
    let mut folders = Vec::new();
    let mut left_off = 22;
    for f in 0..13 {
        let sizes: &[usize] = if f == 0 { &[9, 3] } else { &[5] };
        let mut pages = Vec::new();
        for &n in sizes {
            let mut page = Vec::new();
            for i in 0..n {
                if left_off > 0 && i % 2 == 1 {
                    left_off -= 1;
                    page.push(demoted(&mut offloaded));
                } else {
                    page.push(app(&mut apps));
                }
            }
            pages.push(Value::Array(page));
        }
        folders.push(dict(vec![
            ("displayName", s("Fake")),
            ("iconLists", Value::Array(pages)),
            ("listType", s("folder")),
        ]));
    }
    // Fill the remaining offloaded icons into the last folders' odd slots: 22 in all.
    assert_eq!(left_off, 0, "the folders hold all 22 offloaded icons");

    let web: Vec<String> = vec!["x.webapp.1".into(), "x.webapp.2".into(), "x.clip.1".into()];
    let web_app = |id: &str| {
        dict(vec![
            ("bundleIdentifier", s(BROWSER)),
            ("displayIdentifier", s(id)),
            ("iconLists", Value::Array(vec![])),
            ("iconType", s("app")),
        ])
    };
    let clip = dict(vec![
        ("displayIdentifier", s(&web[2])),
        ("displayName", s("Fake")),
        ("iconModDate", icon_date(104)),
        ("webClipURL", s("https://example.invalid/")),
    ]);

    // 66 page items: 50 apps, 13 folders, 3 web items, on pages of 20, 20, 16 and 10.
    let mut loose: Vec<Value> = Vec::new();
    loose.push(web_app(&web[0]));
    loose.extend((0..10).map(|_| app(&mut apps)));
    loose.push(web_app(&web[1]));
    loose.extend(folders.drain(..7));
    loose.extend((0..20).map(|_| app(&mut apps)));
    loose.push(clip);
    loose.append(&mut folders);
    loose.extend((0..20).map(|_| app(&mut apps)));
    assert_eq!(loose.len(), 66);
    let mut pages = Vec::new();
    let mut rest = loose.into_iter();
    for n in [20, 20, 16, 10] {
        pages.push(Value::Array(rest.by_ref().take(n).collect()));
    }
    assert_eq!(apps.len(), 104);
    assert_eq!(offloaded.len(), 22);
    // 104 apps and the web clip: 105 dates, 2 of them whole seconds.

    let mut lists = vec![Value::Array(dock)];
    lists.extend(pages);
    let reply = RawReply::parse(binary(&Value::Array(lists))).unwrap();
    RealShape {
        reply,
        apps,
        offloaded,
        web,
    }
}

/// 435 apps: 239 System, 196 User, 70 of them `IsPlaceholder` and `IsDemotedApp`. Every app on
/// the screen is listed. With `web_listed`, 3 off-screen User apps make way for the display
/// ids of the web items, which the `Lookup` then lists too.
fn real_inventory(shape: &RealShape, web_listed: bool) -> Inventory {
    let mut entries: Vec<(String, &str, bool)> = Vec::new();
    for id in &shape.apps {
        entries.push((id.clone(), "User", false));
    }
    for id in &shape.offloaded {
        entries.push((id.clone(), "User", true));
    }
    entries.push((BROWSER.to_owned(), "System", false));
    let mut n = 0;
    while entries.iter().filter(|e| e.1 == "System").count() < 239 {
        // 48 of the System apps are demoted too: 22 + 48 = 70.
        let demoted = n < 48;
        entries.push((format!("x.sys.{n:03}"), "System", demoted));
        n += 1;
    }
    let mut n = 0;
    while entries.len() < 435 {
        entries.push((format!("x.user.{n:03}"), "User", false));
        n += 1;
    }
    if web_listed {
        for (slot, id) in shape.web.iter().enumerate() {
            entries[435 - 1 - slot] = (id.clone(), "User", false);
        }
    }
    assert_eq!(entries.len(), 435);
    assert_eq!(entries.iter().filter(|e| e.1 == "System").count(), 239);
    assert_eq!(entries.iter().filter(|e| e.2).count(), 70);
    let list: Vec<Entry<'_>> = entries
        .iter()
        .map(|(id, kind, demoted)| Entry {
            id,
            kind,
            demoted: *demoted,
        })
        .collect();
    inventory_of(&list)
}

/// Finding 1: a same-layout round trip of a read shaped like a real phone is accepted, with or
/// without the web items' display ids in the `Lookup`. On e089d00 the listed web ids went into
/// `ignored` although they are on the screen, and the self-check refused the payload
/// (`SelfCheck(Ignored)`).
#[test]
fn r3_f1_a_real_phone_round_trip_is_accepted() {
    let shape = real_shape();
    assert!(shape.reply.bytes().starts_with(b"bplist00"));
    for web_listed in [false, true] {
        let src = read_of(shape.reply.clone());
        assert!(src.layout().read_only().is_none());
        assert!(src.layout().pages().iter().all(|p| p.lock().is_none()));
        let inv = real_inventory(&shape, web_listed);
        let v = plan(&src, &inv, src.layout(), WireFlags::default())
            .unwrap_or_else(|r| panic!("web listed {web_listed}: {r}"));
        let built = build_payload(&v, &inv, &mut uuids())
            .unwrap_or_else(|e| panic!("web listed {web_listed}: {e}"));
        let ignored: Vec<&str> = built
            .ignored()
            .iter()
            .map(tidy_core::DisplayId::as_str)
            .collect();
        // An id on the wire is never in `ignored`.
        for id in shape.apps.iter().chain(&shape.offloaded).chain(&shape.web) {
            assert!(!ignored.contains(&id.as_str()), "{id} is on the screen");
        }
        // The web apps' owner is a separate app, not on the screen: it stays in `ignored`.
        assert!(ignored.contains(&BROWSER));
        assert_eq!(ignored.len(), 435 - 126 - if web_listed { 3 } else { 0 });
        // The read carries no pin and the draft adds none: the payload goes out unpinned, and
        // the phone reflows as it does for any write (round 5, finding 2).
        let state = built.state().as_dictionary().unwrap();
        assert!(built.page_uuids().is_empty(), "web listed {web_listed}");
        assert!(!state.contains_key("listUniqueIdentifiers"));
        assert!(!state.contains_key("listMetadata"));
    }
}

// ---- 2: placement provable on every page ------------------------------------------------------

/// Finding 2a: a locked page with 25 installed apps passed, and the sim spilled the 25th onto a
/// new page. Its placement is not provable (K8).
#[test]
fn r3_f2_a_locked_page_over_the_grid_is_refused() {
    let ids: Vec<String> = (0..25).map(|i| format!("x.p{i:02}")).collect();
    let page: Vec<String> = ids.iter().map(|id| app(id)).collect();
    let src = read_of(state(&[], &[vec![app("x.one")], page]));
    assert!(src.layout().pages()[1].lock().is_some());
    let mut all: Vec<&str> = ids.iter().map(String::as_str).collect();
    all.push("x.one");
    let inv = user_inventory(&all);
    assert_eq!(
        violations(&src, &inv),
        [Violation::LockedPageUnsendable(
            src.layout().pages()[1].key()
        )]
    );
}

/// Finding 2b: a locked page with a bare app id passed, and the id came back as a dictionary.
/// A bare string is refused everywhere (K1). No sim profile keeps one as a string.
#[test]
fn r3_f2_a_bare_string_is_refused_everywhere() {
    let src = read_of(state(
        &[],
        &[
            vec![app("x.one")],
            vec![app("x.two"), "<string>x.bare</string>".to_owned()],
        ],
    ));
    let inv = user_inventory(&["x.one", "x.two", "x.bare"]);
    assert_eq!(
        violations(&src, &inv),
        [Violation::LockedPageUnsendable(
            src.layout().pages()[1].key()
        )]
    );
    // What the sim does with one, on every profile: it reads back as a dictionary.
    for (name, quirks) in Quirks::profiles() {
        let mut dev = SimDevice::new(tidy_sim::fixture::demo(), quirks);
        let mut v = Value::from_reader(std::io::Cursor::new(dev.get_icon_state())).unwrap();
        let lists = v.as_array_mut().unwrap();
        let page = lists[3].as_array_mut().unwrap();
        let id = page[0]
            .as_dictionary()
            .unwrap()
            .get("bundleIdentifier")
            .unwrap()
            .clone();
        page[0] = id;
        send_raw(&mut dev, &v);
        let back = Value::from_reader(std::io::Cursor::new(dev.get_icon_state())).unwrap();
        let strings = back
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|l| l.as_array().unwrap())
            .filter(|x| x.as_string().is_some())
            .count();
        assert_eq!(strings, 0, "{name} kept a bare string");
    }
}

fn stack(id: &str, element: &str) -> String {
    format!(
        "<dict><key>displayIdentifier</key><string>{id}</string>\
         <key>elements</key><array><dict><key>uniqueIdentifier</key><string>{element}</string>\
         </dict></array><key>gridSize</key><string>medium</string>\
         <key>iconType</key><string>custom</string></dict>"
    )
}

/// Finding 2c: an unpinned page with two stacks and 20 cells in use passed, and the iOS 27.0
/// sim reordered it (P25). Refused (K8).
#[test]
fn r3_f2_a_full_page_the_sim_reorders_is_refused() {
    let items = vec![
        stack("6F1C0000-0000-4000-8000-0000000000D1", "SIM-E1"),
        stack("6F1C0000-0000-4000-8000-0000000000D2", "SIM-E2"),
        app("x.a"),
        app("x.b"),
        app("x.c"),
        app("x.d"),
    ];
    let reply = state(&[], &[items]);
    let src = read_of(reply.clone());
    assert!(src.layout().pages()[0].lock().is_none());
    let inv = user_inventory(&["x.a", "x.b", "x.c", "x.d"]);
    assert_eq!(
        violations(&src, &inv),
        [Violation::PlacementUnknown(src.layout().pages()[0].key())]
    );
    // The hazard: the same page, sent to the iOS 27.0 sim, reads back reordered.
    let mut sim = tidy_sim::SbState::empty();
    for id in ["x.a", "x.b", "x.c", "x.d"] {
        sim.install(tidy_sim::App::user(id, "Fake"));
    }
    let mut dev = SimDevice::new(sim, Quirks::ios27_0());
    let notes = send_raw(&mut dev, reply.value());
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::WidgetsReflowed { .. })),
        "{notes:?}"
    );
}

// ---- 3: every widget has its own id -----------------------------------------------------------

/// Finding 3: an id-less small widget followed by a small widget with id `widget:1` passed. The
/// sim named the first `widget:1` and dropped the second. Every widget-like item needs an
/// explicit, non-empty, unique id (K6).
#[test]
fn r3_f3_a_widget_without_an_id_is_refused() {
    let id_less = "<dict><key>elementType</key><string>widget</string>\
                   <key>iconType</key><string>custom</string>\
                   <key>gridSize</key><string>small</string></dict>"
        .to_owned();
    let named = "<dict><key>displayIdentifier</key><string>widget:1</string>\
                 <key>elementType</key><string>widget</string>\
                 <key>iconType</key><string>custom</string>\
                 <key>gridSize</key><string>small</string></dict>"
        .to_owned();
    let reply = state(&[], &[vec![id_less, named, app("x.one")]]);
    let src = read_of(reply.clone());
    let inv = user_inventory(&["x.one"]);
    let v = violations(&src, &inv);
    assert!(
        v.iter().any(|x| matches!(
            x,
            Violation::NotKept {
                rule: KeepRule::WidgetId,
                ..
            }
        )),
        "{v:?}"
    );
    // The hazard: the sim drops the named widget as a duplicate.
    let mut sim = tidy_sim::SbState::empty();
    sim.install(tidy_sim::App::user("x.one", "Fake"));
    let mut dev = SimDevice::new(sim, Quirks::ios27_2());
    let notes = send_raw(&mut dev, reply.value());
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::DuplicateDropped(id) if id == "widget:1")),
        "{notes:?}"
    );
}

// ---- 4: the page cap ----------------------------------------------------------------------------

/// Finding 4: with `Grid::max_pages = 16`, 16 one-app pages passed, and the iOS 27.2 sim dropped
/// the last page. A write carries at most `DEVICE_MAX_PAGES` (15) pages, whatever the grid says.
#[test]
fn r3_f4_a_grid_of_sixteen_pages_still_writes_fifteen() {
    let grid = Grid {
        max_pages: 16,
        ..Grid::default()
    };
    let ids: Vec<String> = (0..16).map(|i| format!("x.p{i:02}")).collect();
    let pages: Vec<Vec<String>> = ids.iter().map(|id| vec![app(id)]).collect();
    let reply = state(&[], &pages);
    let src = read_on(reply.clone(), grid.clone());
    assert_eq!(src.layout().pages().len(), 16);
    let all: Vec<&str> = ids.iter().map(String::as_str).collect();
    let inv = user_inventory(&all);
    let u = udid();
    let r = validate(
        src.layout(),
        &WriteContext {
            source: Source::of(&u, &src.session),
            inventory: &inv,
            grid: &grid,
            flags: &WireFlags::default(),
        },
    )
    .unwrap_err();
    assert_eq!(
        r.violations(),
        [Violation::TooManyPages {
            found: 16,
            max: DEVICE_MAX_PAGES
        }]
    );
    // The hazard: the sim keeps 15.
    let mut sim = tidy_sim::SbState::empty();
    for id in &ids {
        sim.install(tidy_sim::App::user(id, "Fake"));
    }
    let mut dev = SimDevice::new(sim, Quirks::ios27_2());
    let notes = send_raw(&mut dev, reply.value());
    assert!(notes.contains(&SetNote::PagesDropped(1)), "{notes:?}");
}

// ---- 6: the XML date pre-check ------------------------------------------------------------------

fn dated(element: &str) -> Bytes {
    Bytes::from(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><array><array/>\
         <array><dict><key>bundleIdentifier</key><string>x.one</string>\
         <key>displayIdentifier</key><string>x.one</string>\
         <key>iconModDate</key>{element}</dict></array></array></plist>"
    ))
}

/// Finding 6: `<date a="/>">` ended the hand scanner's tag at the quoted `/>`, so it skipped
/// the date, and `plist` panicked on a date past year 9999 in UTC. A reply is binary only now,
/// and an XML message passes the strict grammar first: an attribute, comment, CDATA section or
/// processing instruction is refused before `plist` reads a date, and a bare late date is
/// `DateOutOfRange`. None panics.
#[test]
fn r3_f6_a_date_behind_an_attribute_is_checked() {
    let late = "9999-12-31T23:30:00-01:00";
    for (element, want) in [
        (
            format!("<date a=\"/>\">{late}</date>"),
            RawError::XmlForm("an attribute"),
        ),
        (
            format!("<date a='/>'>{late}</date>"),
            RawError::XmlForm("an attribute"),
        ),
        (
            format!("<!-- <date> --><date>{late}</date>"),
            RawError::XmlForm("a comment"),
        ),
        (
            format!("<![CDATA[ <date/> ]]><date>{late}</date>"),
            RawError::XmlCdata,
        ),
        (
            format!("<?x <date/> ?><date>{late}</date>"),
            RawError::XmlForm("a processing instruction"),
        ),
        (format!("<date>{late}</date>"), RawError::DateOutOfRange),
        (
            "<date><![CDATA[2026-09-01T10:00:01Z]]></date>".to_owned(),
            RawError::XmlCdata,
        ),
        (
            "<date><!-- x -->2026-09-01T10:00:01Z</date>".to_owned(),
            RawError::XmlForm("a comment"),
        ),
    ] {
        assert_eq!(RawReply::parse(dated(&element)), Err(RawError::NotBinary));
        assert_eq!(
            tidy_core::RawMessage::parse(dated(&element)).unwrap_err(),
            want,
            "{element}"
        );
    }
    assert!(tidy_core::RawMessage::parse(dated("<date>2026-09-01T10:00:01Z</date>")).is_ok());
}

// ---- 8: one table, redacted Debug -------------------------------------------------------------

/// Finding 8a: the device check of a `Lookup` reply and `decode_inventory` read one table of
/// `ApplicationType` values, for membership and for Home Screen eligibility both.
#[test]
fn r3_f8_application_types_come_from_one_table() {
    for name in ["User", "System", "Internal", "Hidden", "Usr", "user", ""] {
        let parsed = tidy_core::AppType::parse(name);
        let raw = xml_message(&format!(
            "<dict><key>Status</key><string>Complete</string><key>LookupResult</key><dict>\
             <key>x.one</key><dict><key>CFBundleIdentifier</key><string>x.one</string>\
             <key>ApplicationType</key><string>User</string></dict>\
             <key>x.two</key><dict><key>CFBundleIdentifier</key><string>x.two</string>\
             <key>ApplicationType</key><string>{name}</string></dict></dict></dict>"
        ));
        let inv = decode_inventory(
            &RawInventory::new(raw.clone(), &raw).unwrap(),
            &HelperList::default(),
        );
        assert_eq!(inv.is_ok(), parsed.is_some(), "{name}");
        if let (Ok(inv), Some(t)) = (inv, parsed) {
            assert_eq!(
                inv.get("x.two").unwrap().is_home_eligible(),
                t.is_home_eligible(),
                "{name}"
            );
            assert_eq!(t.as_str(), name);
        }
    }
    let eligible: Vec<&str> = tidy_core::AppType::known()
        .filter(tidy_core::AppType::is_home_eligible)
        .map(|t| t.as_str())
        .collect();
    assert_eq!(eligible, ["User", "System"]);
}

/// Finding 8b: `Source`, `WriteContext` and `Validated` print counts and sizes only: no UDID
/// fragment, no flags.
#[test]
fn r3_f8_debug_prints_counts_and_sizes_only() {
    let src = read_of(state(&[app("x.dock")], &[vec![app("x.one")]]));
    let inv = user_inventory(&["x.dock", "x.one"]);
    let u = udid();
    let source = Source::of(&u, &src.session);
    let grid = Grid::default();
    let flags = WireFlags::default();
    let cx = WriteContext {
        source,
        inventory: &inv,
        grid: &grid,
        flags: &flags,
    };
    let v = plan(&src, &inv, src.layout(), flags).unwrap();
    let udid_text = [u.to_string(), format!("{u:?}")];
    for text in [format!("{source:?}"), format!("{cx:?}"), format!("{v:?}")] {
        for shown in &udid_text {
            assert!(!text.contains(shown.as_str()), "{text}");
        }
        for word in ["udid", "Udid", "flags", "Xml", "Seconds", "Dict", "Include"] {
            assert!(!text.contains(word), "{word} in {text}");
        }
        assert!(text.len() < 200, "{text}");
    }
}
