//! Helpers for the sim tests. This is the test side of the wire: it parses replies with `plist` and builds
//! payloads by hand, the way a correct client (and a deliberately wrong one) would. It uses nothing from
//! `tidy-core`.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::io::Cursor;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use plist::{Dictionary, Value};
use tidy_sim::{LookupOptions, SetNote, SetOutcome, SetResult, SimDevice};

pub type Lists = Vec<Vec<Dictionary>>;

pub fn parse(bytes: &[u8]) -> Value {
    Value::from_reader(Cursor::new(bytes)).expect("the sim sends a valid plist")
}

/// `getIconState`: index 0 is the dock, the rest are pages.
pub fn read(dev: &mut SimDevice) -> Lists {
    lists_of(&dev.get_icon_state())
}

pub fn lists_of(bytes: &[u8]) -> Lists {
    parse(bytes)
        .into_array()
        .expect("a v2 read is a list")
        .into_iter()
        .map(|l| {
            l.into_array()
                .expect("each entry is a list")
                .into_iter()
                .map(|i| i.into_dictionary().expect("each item is a dictionary"))
                .collect()
        })
        .collect()
}

pub fn text(d: &Dictionary, key: &str) -> Option<String> {
    d.get(key).and_then(Value::as_string).map(str::to_owned)
}

/// `displayIdentifier`, else `bundleIdentifier`, else the folder marker.
pub fn item_id(d: &Dictionary) -> String {
    text(d, "displayIdentifier")
        .or_else(|| text(d, "bundleIdentifier"))
        .unwrap_or_else(|| format!("folder:{}", text(d, "displayName").unwrap_or_default()))
}

pub fn page_ids(lists: &Lists, page: usize) -> Vec<String> {
    lists[page + 1].iter().map(item_id).collect()
}

pub fn all_ids(lists: &Lists) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for item in lists.iter().flatten() {
        collect(item, &mut out);
    }
    out
}

fn collect(item: &Dictionary, out: &mut BTreeSet<String>) {
    out.insert(item_id(item));
    if let Some(Value::Array(pages)) = item.get("iconLists") {
        for child in pages.iter().filter_map(Value::as_array).flatten() {
            if let Some(c) = child.as_dictionary() {
                collect(c, out);
            }
        }
    }
}

pub fn is_folder(d: &Dictionary) -> bool {
    text(d, "listType").as_deref() == Some("folder")
}

pub fn is_stack(d: &Dictionary) -> bool {
    matches!(d.get("elements"), Some(Value::Array(_)))
}

pub fn is_widget(d: &Dictionary) -> bool {
    d.contains_key("elementType") || text(d, "iconType").as_deref() == Some("custom") || is_stack(d)
}

pub fn is_web(d: &Dictionary) -> bool {
    d.contains_key("webClipURL")
        || matches!((text(d, "displayIdentifier"), text(d, "bundleIdentifier")),
            (Some(a), Some(b)) if a != b)
}

/// Ids of app icons (and offloaded icons), recursing into folders. Widgets and web items add nothing.
pub fn app_ids(lists: &Lists) -> BTreeSet<String> {
    fn walk(item: &Dictionary, out: &mut BTreeSet<String>) {
        if is_folder(item) {
            for child in item
                .get("iconLists")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(Value::as_dictionary)
            {
                walk(child, out);
            }
        } else if !is_widget(item) && !is_web(item) {
            out.insert(item_id(item));
        }
    }
    let mut out = BTreeSet::new();
    for item in lists.iter().flatten() {
        walk(item, &mut out);
    }
    out
}

pub struct Installed {
    pub id: String,
    pub kind: String,
    pub placeholder: bool,
    pub demoted: bool,
}

pub fn inventory(dev: &SimDevice, opts: &LookupOptions) -> Vec<Installed> {
    let reply = parse(&dev.lookup(opts))
        .into_dictionary()
        .expect("a Lookup reply is a dictionary");
    assert_eq!(text(&reply, "Status").as_deref(), Some("Complete"));
    let result = reply
        .get("LookupResult")
        .and_then(Value::as_dictionary)
        .expect("LookupResult");
    result
        .iter()
        .map(|(id, v)| {
            let d = v.as_dictionary().expect("an app entry is a dictionary");
            Installed {
                id: id.clone(),
                kind: text(d, "ApplicationType").unwrap_or_default(),
                placeholder: d
                    .get("IsPlaceholder")
                    .and_then(Value::as_boolean)
                    .unwrap_or(false),
                demoted: d
                    .get("IsDemotedApp")
                    .and_then(Value::as_boolean)
                    .unwrap_or(false),
            }
        })
        .collect()
}

/// `ignored` the safe way: every User and System app from a `ShowPlaceholders` lookup that is not on screen.
pub fn ignored_for(dev: &SimDevice, lists: &Lists, opts: &LookupOptions) -> Vec<String> {
    let on_screen = app_ids(lists);
    let mut out: Vec<String> = inventory(dev, opts)
        .into_iter()
        .filter(|a| a.kind == "User" || a.kind == "System")
        .filter(|a| !on_screen.contains(&a.id))
        .map(|a| a.id)
        .collect();
    out.sort();
    out
}

/// The P12 fix: a single configured widget gets `uniqueIdentifier` from `userSelectedElementIdentifier`.
pub fn fix_widget_ids(item: &Dictionary) -> Dictionary {
    let mut d = item.clone();
    let selected = text(&d, "userSelectedElementIdentifier");
    if let (true, Some(sel)) = (
        is_widget(&d) && !is_stack(&d) && !d.contains_key("uniqueIdentifier"),
        selected,
    ) {
        d.insert("uniqueIdentifier".into(), sel.into());
    }
    d
}

pub fn values(items: &[Dictionary]) -> Value {
    Value::Array(items.iter().map(|d| Value::Dictionary(d.clone())).collect())
}

/// The correct payload for the current read: `{buttonBar, iconLists, ignored}`, items as read.
pub fn correct_payload(dev: &mut SimDevice) -> Dictionary {
    let lists = read(dev);
    let ignored = ignored_for(dev, &lists, &LookupOptions::for_write());
    payload_from(&lists, ignored)
}

pub fn payload_from(lists: &Lists, ignored: Vec<String>) -> Dictionary {
    let fixed: Lists = lists
        .iter()
        .map(|l| l.iter().map(fix_widget_ids).collect())
        .collect();
    assemble(&fixed, ignored)
}

/// The payload a client builds when it sends the dictionaries exactly as read (no P12 fix).
pub fn payload_as_read(lists: &Lists, ignored: Vec<String>) -> Dictionary {
    assemble(lists, ignored)
}

fn assemble(fixed: &Lists, ignored: Vec<String>) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("buttonBar".into(), values(&fixed[0]));
    d.insert(
        "iconLists".into(),
        Value::Array(fixed[1..].iter().map(|p| values(p)).collect()),
    );
    d.insert(
        "ignored".into(),
        Value::Array(ignored.into_iter().map(Value::String).collect()),
    );
    d
}

pub fn xml(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    v.to_writer_xml(&mut out).expect("xml write");
    out
}

pub fn binary(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).expect("binary write");
    out
}

/// The wire request `{command: "setIconState", iconState}` around a bare state (dictionary or list form).
/// The sim takes only the request; this is the one place a test turns a bare state into one.
pub fn request(state: Value) -> Value {
    let mut req = Dictionary::new();
    req.insert("command".into(), "setIconState".into());
    req.insert("iconState".into(), state);
    Value::Dictionary(req)
}

/// Send as the whole request `{command, iconState}` in XML, the way the wire carries it.
pub fn send(dev: &mut SimDevice, payload: &Dictionary) -> SetResult {
    dev.set_icon_state(&xml(&request(Value::Dictionary(payload.clone()))))
}

pub fn notes(r: &SetResult) -> &[SetNote] {
    match &r.outcome {
        SetOutcome::Applied(n) => n,
        SetOutcome::Rejected(why) => panic!("the sim rejected the payload: {why:?}"),
    }
}

pub fn has_note(r: &SetResult, pred: impl Fn(&SetNote) -> bool) -> bool {
    notes(r).iter().any(pred)
}

/// Item for a page entry, as a client builds a new app icon.
pub fn app_item(id: &str) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("bundleIdentifier".into(), id.into());
    d.insert("displayIdentifier".into(), id.into());
    d
}

/// The item with `id` anywhere in the lists (top level only).
pub fn find<'a>(lists: &'a Lists, id: &str) -> Option<&'a Dictionary> {
    lists.iter().flatten().find(|d| item_id(d) == id)
}

/// Drop `userSelectedElementIdentifier` from stacks (iOS drops it on a write, P14) so reads compare.
pub fn without_stack_selection(lists: &Lists) -> Lists {
    lists
        .iter()
        .map(|l| {
            l.iter()
                .map(|d| {
                    let mut d = d.clone();
                    if is_stack(&d) {
                        d.remove("userSelectedElementIdentifier");
                    }
                    d
                })
                .collect()
        })
        .collect()
}

/// Apply `f` to every top-level item of the dock and pages of a payload.
pub fn map_items(payload: &mut Dictionary, f: impl Fn(&mut Dictionary)) {
    if let Some(Value::Array(a)) = payload.get_mut("buttonBar") {
        a.iter_mut()
            .filter_map(Value::as_dictionary_mut)
            .for_each(&f);
    }
    if let Some(Value::Array(pages)) = payload.get_mut("iconLists") {
        for page in pages.iter_mut().filter_map(Value::as_array_mut) {
            page.iter_mut()
                .filter_map(Value::as_dictionary_mut)
                .for_each(&f);
        }
    }
}

/// The payload's page `n` as a mutable list of values.
pub fn page_mut(payload: &mut Dictionary, n: usize) -> &mut Vec<Value> {
    payload
        .get_mut("iconLists")
        .and_then(Value::as_array_mut)
        .and_then(|p| p.get_mut(n))
        .and_then(Value::as_array_mut)
        .expect("page exists")
}

pub fn ignored_mut(payload: &mut Dictionary) -> &mut Vec<Value> {
    payload
        .get_mut("ignored")
        .and_then(Value::as_array_mut)
        .expect("ignored exists")
}

/// Apply `f` to every date in `v`.
pub fn map_dates(v: &mut Value, f: &impl Fn(SystemTime) -> SystemTime) {
    match v {
        Value::Date(d) => *d = plist::Date::from(f(SystemTime::from(*d))),
        Value::Array(a) => a.iter_mut().for_each(|x| map_dates(x, f)),
        Value::Dictionary(m) => m.values_mut().for_each(|x| map_dates(x, f)),
        _ => {}
    }
}

fn floor_to(t: SystemTime, nanos: u128) -> SystemTime {
    let since = t
        .duration_since(UNIX_EPOCH)
        .expect("icon dates are after 1970");
    let n = since.as_nanos() - since.as_nanos() % nanos;
    UNIX_EPOCH + Duration::from_nanos(u64::try_from(n).expect("fits"))
}

/// tidy's default write policy (`wire.date_precision = "seconds"`): every date to a whole second.
pub fn whole_seconds(v: &mut Value) {
    map_dates(v, &|t| floor_to(t, 1_000_000_000));
}

/// What a client on Windows holds after it parses a read: `SystemTime` keeps 100 ns ticks there.
pub fn windows_ticks(v: &mut Value) {
    map_dates(v, &|t| floor_to(t, 100));
}
