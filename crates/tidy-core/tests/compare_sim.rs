//! `compare` against readbacks made by the fake SpringBoard (`tidy-sim`), on every quirk profile.
//!
//! The sim imports nothing from core, so these are real bytes through the real decoder. The
//! payload builder is PR 6, so the payloads here are built by hand, the way a correct client (and
//! a deliberately wrong one) would build them. Synthetic data only.
#![allow(clippy::many_single_char_names)]

use std::collections::BTreeSet;
use std::io::Cursor;
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{
    BundleId, Grid, Layout, PitfallHint, RawReply, ReadbackPolicy, Session, Tolerance, Verdict,
    WriteFacts, compare,
};
use tidy_sim::fixture::demo;
use tidy_sim::{LookupOptions, Quirks, SimDevice};

type Lists = Vec<Vec<Dictionary>>;

fn lists_of(bytes: &[u8]) -> Lists {
    Value::from_reader(Cursor::new(bytes))
        .expect("the sim sends a plist")
        .into_array()
        .expect("a v2 read is a list")
        .into_iter()
        .map(|l| {
            l.into_array()
                .expect("a list")
                .into_iter()
                .map(|i| i.into_dictionary().expect("a dictionary"))
                .collect()
        })
        .collect()
}

fn reply_of(lists: &Lists) -> RawReply {
    let value = Value::Array(
        lists
            .iter()
            .map(|l| Value::Array(l.iter().cloned().map(Value::Dictionary).collect()))
            .collect(),
    );
    let mut out = Vec::new();
    value.to_writer_xml(&mut out).unwrap();
    RawReply::parse(Bytes::from(out)).unwrap()
}

fn decode(reply: &RawReply) -> Layout {
    Session::read(reply, Arc::new(Grid::default()))
        .expect("decodes")
        .0
        .layout()
        .clone()
}

fn text(d: &Dictionary, key: &str) -> Option<String> {
    d.get(key).and_then(Value::as_string).map(str::to_owned)
}

fn is_folder(d: &Dictionary) -> bool {
    text(d, "listType").as_deref() == Some("folder")
}

fn is_widget(d: &Dictionary) -> bool {
    d.contains_key("elementType")
        || text(d, "iconType").as_deref() == Some("custom")
        || d.contains_key("elements")
}

fn is_web(d: &Dictionary) -> bool {
    d.contains_key("webClipURL")
        || matches!((text(d, "displayIdentifier"), text(d, "bundleIdentifier")),
            (Some(a), Some(b)) if a != b)
}

/// A plain app: not a folder, widget or web item, and it has a bundle id.
fn is_plain_app(d: &Dictionary) -> bool {
    !is_folder(d) && !is_widget(d) && !is_web(d) && d.contains_key("bundleIdentifier")
}

fn on_screen_apps(lists: &Lists) -> BTreeSet<String> {
    fn walk(d: &Dictionary, out: &mut BTreeSet<String>) {
        if is_folder(d) {
            for c in d
                .get("iconLists")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(Value::as_dictionary)
            {
                walk(c, out);
            }
        } else if !is_widget(d)
            && !is_web(d)
            && let Some(id) = text(d, "displayIdentifier").or_else(|| text(d, "bundleIdentifier"))
        {
            out.insert(id);
        }
    }
    let mut out = BTreeSet::new();
    lists.iter().flatten().for_each(|d| walk(d, &mut out));
    out
}

/// `(home-eligible ids, every installed id)` from a `ShowPlaceholders` lookup.
fn inventory(dev: &SimDevice) -> (Vec<String>, Vec<String>) {
    let reply = Value::from_reader(Cursor::new(dev.lookup(&LookupOptions::for_write())))
        .unwrap()
        .into_dictionary()
        .unwrap();
    let result = reply
        .get("LookupResult")
        .and_then(Value::as_dictionary)
        .unwrap();
    let mut eligible = Vec::new();
    let mut all = Vec::new();
    for (id, v) in result {
        all.push(id.clone());
        let kind = v
            .as_dictionary()
            .and_then(|d| text(d, "ApplicationType"))
            .unwrap_or_default();
        if kind == "User" || kind == "System" {
            eligible.push(id.clone());
        }
    }
    (eligible, all)
}

/// The P12 fix a correct client makes: a configured single widget gets its id from the selection.
fn fix_widget_id(d: &Dictionary) -> Dictionary {
    let mut d = d.clone();
    if is_widget(&d)
        && !d.contains_key("elements")
        && !d.contains_key("uniqueIdentifier")
        && let Some(sel) = text(&d, "userSelectedElementIdentifier")
    {
        d.insert("uniqueIdentifier".into(), sel.into());
    }
    d
}

struct Write {
    sent_ignored: Vec<String>,
    installed: Vec<String>,
}

/// Send `lists` as a write. `ignored` is the safe list unless `drop_ignored` asks for none.
fn send(dev: &mut SimDevice, lists: &Lists, drop_ignored: bool) -> Write {
    let on_screen = on_screen_apps(lists);
    let (eligible, installed) = inventory(dev);
    let ignored: Vec<String> = if drop_ignored {
        Vec::new()
    } else {
        let mut v: Vec<String> = eligible
            .into_iter()
            .filter(|id| !on_screen.contains(id))
            .collect();
        v.sort();
        v
    };
    let values = |items: &[Dictionary]| {
        Value::Array(
            items
                .iter()
                .map(|d| Value::Dictionary(fix_widget_id(d)))
                .collect(),
        )
    };
    let mut payload = Dictionary::new();
    payload.insert("buttonBar".into(), values(&lists[0]));
    payload.insert(
        "iconLists".into(),
        Value::Array(lists[1..].iter().map(|p| values(p)).collect()),
    );
    payload.insert(
        "ignored".into(),
        Value::Array(ignored.iter().cloned().map(Value::String).collect()),
    );
    let mut req = Dictionary::new();
    req.insert("command".into(), "setIconState".into());
    req.insert("iconState".into(), Value::Dictionary(payload));
    let mut xml = Vec::new();
    Value::Dictionary(req).to_writer_xml(&mut xml).unwrap();
    dev.set_icon_state(&xml);
    Write {
        sent_ignored: ignored,
        installed,
    }
}

fn facts(w: &Write) -> WriteFacts {
    let b = |s: &String| BundleId::parse(s).unwrap();
    WriteFacts::new(w.sent_ignored.iter().map(b), w.installed.iter().map(b))
}

fn read_back(dev: &mut SimDevice) -> RawReply {
    RawReply::parse(Bytes::from(dev.get_icon_state())).unwrap()
}

/// The first page with two plain apps, and their positions.
fn two_apps(lists: &Lists) -> (usize, usize, usize) {
    for (p, page) in lists.iter().enumerate().skip(1) {
        let apps: Vec<usize> = (0..page.len())
            .filter(|&i| is_plain_app(&page[i]))
            .collect();
        if apps.len() >= 2 {
            return (p, apps[0], apps[1]);
        }
    }
    panic!("the demo has a page with two apps");
}

#[test]
fn a_correct_change_matches_on_every_profile() {
    for (name, q) in Quirks::profiles() {
        let mut dev = SimDevice::new(demo(), q);
        let lists = lists_of(&dev.get_icon_state());
        let before = reply_of(&lists);

        let (p, a, b) = two_apps(&lists);
        let mut target = lists.clone();
        target[p].swap(a, b);
        let expect = decode(&reply_of(&target));

        let w = send(&mut dev, &target, false);
        let read = read_back(&mut dev);
        let v = compare(
            &read,
            &expect,
            &before,
            &facts(&w),
            &ReadbackPolicy::default(),
        );
        assert!(v.holds_target(), "{name}: {v:?}");
        if let Verdict::Match { tolerated, .. } = &v {
            for t in tolerated {
                assert!(
                    matches!(
                        t,
                        Tolerance::WidgetsReflowed { .. }
                            | Tolerance::WebClipsAdded(_)
                            | Tolerance::SingleWidgetIdMissing(_)
                            | Tolerance::StackSelectionReset(_)
                    ),
                    "{name}: unexpected tolerance {t:?}"
                );
            }
        }
    }
}

#[test]
fn a_write_that_never_lands_is_unchanged() {
    for (name, q) in Quirks::profiles() {
        let mut q = q;
        q.apply_delay_reads = 3;
        let mut dev = SimDevice::new(demo(), q);
        let lists = lists_of(&dev.get_icon_state());
        let before = reply_of(&lists);
        let (p, a, b) = two_apps(&lists);
        let mut target = lists.clone();
        target[p].swap(a, b);
        let expect = decode(&reply_of(&target));

        let w = send(&mut dev, &target, false);
        // The first reads after the write still return the old state (P24).
        let early = read_back(&mut dev);
        let v = compare(
            &early,
            &expect,
            &before,
            &facts(&w),
            &ReadbackPolicy::default(),
        );
        assert_eq!(v, Verdict::Unchanged, "{name}");
        // Polling gets there.
        let mut last = v;
        for _ in 0..4 {
            last = compare(
                &read_back(&mut dev),
                &expect,
                &before,
                &facts(&w),
                &ReadbackPolicy::default(),
            );
        }
        assert!(last.holds_target(), "{name}: {last:?}");
    }
}

#[test]
fn a_write_of_the_same_state_is_never_a_mismatch() {
    // A plan that changes nothing. Stray clips and id changes of the phone may show up, and
    // then the read proves nothing (G9). It is never a mismatch.
    for (name, q) in Quirks::profiles() {
        let mut dev = SimDevice::new(demo(), q);
        let lists = lists_of(&dev.get_icon_state());
        let before = reply_of(&lists);
        let w = send(&mut dev, &lists, false);
        let read = read_back(&mut dev);
        let v = compare(
            &read,
            &decode(&before),
            &before,
            &facts(&w),
            &ReadbackPolicy::default(),
        );
        assert!(!matches!(v, Verdict::Mismatch(_)), "{name}: {v:?}");
    }
}

#[test]
fn p02_a_short_ignored_list_is_a_mismatch_with_the_library_hint() {
    // The sim puts apps missing from both the pages and `ignored` on a page (P2). The fake phone
    // does this on the three real profiles.
    for (name, q) in [
        ("ios26_6", Quirks::ios26_6()),
        ("ios27_0", Quirks::ios27_0()),
        ("ios27_2", Quirks::ios27_2()),
    ] {
        let mut dev = SimDevice::new(demo(), q);
        let lists = lists_of(&dev.get_icon_state());
        let before = reply_of(&lists);
        let (p, a, b) = two_apps(&lists);
        let mut target = lists.clone();
        target[p].swap(a, b);
        let expect = decode(&reply_of(&target));

        let w = send(&mut dev, &target, true);
        let read = read_back(&mut dev);
        // The facts name the list that was sent: empty. Every installed app is in the inventory.
        let v = compare(
            &read,
            &expect,
            &before,
            &facts(&w),
            &ReadbackPolicy::default(),
        );
        let Verdict::Mismatch(m) = &v else {
            panic!("{name}: expected a mismatch, got {v:?}");
        };
        assert!(
            m.iter()
                .any(|x| x.hint == Some(PitfallHint::LibraryAppsAppended)),
            "{name}: no library hint in {m:?}"
        );
        assert!(!v.holds_target());
    }
}

#[test]
fn p10_a_web_clip_left_out_comes_back_and_fails() {
    for (name, q) in [
        ("ios26_6", Quirks::ios26_6()),
        ("ios27_0", Quirks::ios27_0()),
    ] {
        let mut dev = SimDevice::new(demo(), q);
        let lists = lists_of(&dev.get_icon_state());
        let before = reply_of(&lists);
        let mut target = lists.clone();
        let clip = target
            .iter_mut()
            .skip(1)
            .find_map(|page| {
                page.iter()
                    .position(|d| d.contains_key("webClipURL"))
                    .map(|i| page.remove(i))
            })
            .expect("the demo has a web clip");
        let id = text(&clip, "displayIdentifier").unwrap();
        let expect = decode(&reply_of(&target));

        let w = send(&mut dev, &target, false);
        let read = read_back(&mut dev);
        let v = compare(
            &read,
            &expect,
            &before,
            &facts(&w),
            &ReadbackPolicy::default(),
        );
        let Verdict::Mismatch(m) = &v else {
            panic!("{name}: the clip {id} came back, expected a mismatch, got {v:?}");
        };
        assert!(
            m.iter()
                .any(|x| x.hint == Some(PitfallHint::WebItemReturned)),
            "{name}: {m:?}"
        );
    }
}
