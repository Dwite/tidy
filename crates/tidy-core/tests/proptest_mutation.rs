//! Mutation property test of `compare` (O§6): exact by default, tolerance by named transform.
//!
//! A generated target holds every kind of entry a phone sends: apps with dates, folders of
//! several pages with offloaded icons, web-app-shaped items, web clips, single widgets (some
//! sharing a display id), stacks, opaque tiles (some with ids inside), bare strings, and
//! malformed folders and docks, in the list form or the dictionary form. One random mutation of
//! the raw read is never `Match`, unless it is exactly one of the named transforms; an oracle
//! written here, apart from the crate, decides that. A widget moved on its page is never
//! `Match` (it is `Inconclusive`). A read that differs from the target only in `iconModDate` is
//! `Match`. Compound mutations add, on top of one or two mutations no transform may absorb, a
//! change a transform does absorb: still never `Match`.
//!
//! Run more cases with `PROPTEST_CASES=20000`. Failing seeds are saved next to this file.
//! Synthetic ids only.
#![allow(clippy::many_single_char_names, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use plist::{Dictionary, Value};
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::test_runner::FileFailurePersistence;
use tidy_core::{Grid, RawReply, ReadbackPolicy, Session, Verdict, WriteFacts, compare};

// ---- the target -------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum K {
    App {
        extra_date: bool,
    },
    Offloaded,
    WebAppShaped,
    Clip,
    /// `0`: no id, `1`: `uniqueIdentifier`, `2`: selection only, `3`: both, one id. `dup`: the
    /// display id of the single widget built before it, if there is one.
    Single {
        ids: u8,
        size: &'static str,
        dup: bool,
    },
    Stack {
        selected: bool,
    },
    Opaque {
        ids_inside: bool,
    },
    /// Folder pages: `true` is an offloaded icon. `custom` names it, else `defaultDisplayName`.
    Folder {
        pages: Vec<Vec<bool>>,
        custom: bool,
    },
    Bare,
    /// A folder decode does not fully model: `0` no `iconLists`, `1` no pages, `2` an empty
    /// page, `3` a page that is not a list, `4` a bare string in a page, `5` a widget in a page.
    BadFolder(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    List,
    Dict,
    /// The dictionary form with `ignored: []` (the write's `ignored` list is empty here).
    DictIgnored,
}

#[derive(Clone, Debug)]
struct Target {
    form: Form,
    dock: Vec<K>,
    pages: Vec<Vec<K>>,
    /// Seconds and nanoseconds for every date, so dates differ between entries.
    clock: u64,
}

fn arb_k() -> impl Strategy<Value = K> {
    let folder_page = prop::collection::vec(prop::bool::weighted(0.3), 1..4);
    prop_oneof![
        6 => any::<bool>().prop_map(|extra_date| K::App { extra_date }),
        1 => Just(K::Offloaded),
        1 => Just(K::WebAppShaped),
        1 => Just(K::Clip),
        2 => (0u8..4, prop::sample::select(vec!["small", "medium"]), prop::bool::weighted(0.3))
            .prop_map(|(ids, size, dup)| K::Single { ids, size, dup }),
        1 => any::<bool>().prop_map(|selected| K::Stack { selected }),
        1 => any::<bool>().prop_map(|ids_inside| K::Opaque { ids_inside }),
        2 => (prop::collection::vec(folder_page, 1..4), any::<bool>())
            .prop_map(|(pages, custom)| K::Folder { pages, custom }),
        1 => Just(K::Bare),
        1 => (0u8..6).prop_map(K::BadFolder),
    ]
}

fn arb_target() -> impl Strategy<Value = Target> {
    (
        prop::sample::select(vec![Form::List, Form::List, Form::Dict, Form::DictIgnored]),
        prop::collection::vec(
            prop_oneof![
                8 => any::<bool>().prop_map(|extra_date| K::App { extra_date }),
                2 => Just(K::Folder { pages: vec![vec![false, true]], custom: true }),
                1 => Just(K::Bare),
                1 => (0u8..6).prop_map(K::BadFolder),
                1 => Just(K::Single { ids: 1, size: "small", dup: false }),
            ],
            0..6,
        ),
        prop::collection::vec(prop::collection::vec(arb_k(), 1..7), 1..4),
        1_000_000u64..2_000_000_000,
    )
        .prop_map(|(form, dock, pages, clock)| Target {
            form,
            dock,
            pages,
            clock,
        })
}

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

/// A date with a fraction of a second, as a phone sends `iconModDate`.
fn date(secs: u64, n: u32) -> Value {
    Value::Date((SystemTime::UNIX_EPOCH + Duration::new(secs, 1_000_000 * (n % 1000))).into())
}

struct Builder {
    n: u32,
    clock: u64,
    /// The display id of the last single widget built.
    last_single: Option<String>,
}

impl Builder {
    fn next(&mut self) -> u32 {
        self.n += 1;
        self.n
    }

    fn app(&mut self, extra_date: bool) -> Value {
        let n = self.next();
        let id = format!("com.example.a{n}");
        let mut p = vec![
            ("bundleIdentifier", s(&id)),
            ("bundleVersion", s("1.0")),
            ("displayIdentifier", s(&id)),
            ("displayName", s(&format!("App {n}"))),
            ("iconModDate", date(self.clock + u64::from(n), n * 7)),
        ];
        if extra_date {
            p.push(("installDate", date(self.clock, n)));
        }
        dict(p)
    }

    fn offloaded(&mut self) -> Value {
        let n = self.next();
        dict(vec![
            ("displayIdentifier", s(&format!("com.example.o{n}"))),
            ("displayName", s(&format!("Off {n}"))),
        ])
    }

    fn item(&mut self, k: &K) -> Value {
        match k {
            K::App { extra_date } => self.app(*extra_date),
            K::Offloaded => self.offloaded(),
            K::WebAppShaped => {
                let n = self.next();
                dict(vec![
                    ("bundleIdentifier", s("com.example.webhost")),
                    ("displayIdentifier", s(&format!("com.example.webhost.w{n}"))),
                    ("iconLists", Value::Array(vec![])),
                    ("iconType", s("app")),
                ])
            }
            K::Clip => {
                let n = self.next();
                dict(vec![
                    ("displayIdentifier", s(&format!("clip.c{n}"))),
                    ("displayName", s(&format!("Clip {n}"))),
                    ("webClipURL", s(&format!("https://example.test/{n}"))),
                ])
            }
            K::Single { ids, size, dup } => {
                let n = self.next();
                let display = match (&self.last_single, dup) {
                    (Some(d), true) => d.clone(),
                    _ => format!("widget.w{n}"),
                };
                self.last_single = Some(display.clone());
                let mut p = vec![
                    ("elementType", s("widget")),
                    ("iconType", s("custom")),
                    ("bundleIdentifier", s("com.example.ext.widget")),
                    ("containerBundleIdentifier", s("com.example.ext")),
                    ("widgetIdentifier", s("example.kind")),
                    ("displayIdentifier", s(&display)),
                    ("gridSize", s(size)),
                ];
                let u = s(&format!("U{n}"));
                if ids & 1 == 1 {
                    p.push(("uniqueIdentifier", u.clone()));
                }
                if ids & 2 == 2 {
                    p.push(("userSelectedElementIdentifier", u));
                }
                dict(p)
            }
            K::Stack { selected } => {
                let n = self.next();
                let elem = |e: &str| {
                    dict(vec![
                        ("uniqueIdentifier", s(&format!("E{n}{e}"))),
                        ("bundleIdentifier", s("com.example.ext.widget")),
                        ("containerBundleIdentifier", s("com.example.ext")),
                        ("widgetIdentifier", s("example.kind")),
                    ])
                };
                let mut p = vec![
                    ("iconType", s("custom")),
                    ("displayIdentifier", s(&format!("stack.s{n}"))),
                    ("gridSize", s("medium")),
                    ("elements", Value::Array(vec![elem("a"), elem("b")])),
                ];
                if *selected {
                    p.push(("userSelectedElementIdentifier", s(&format!("E{n}b"))));
                }
                dict(p)
            }
            K::Opaque { ids_inside } => {
                let n = self.next();
                let mut p = vec![
                    ("elementType", s("appPredictions")),
                    ("displayIdentifier", s(&format!("opaque.p{n}"))),
                    ("gridSize", s("small")),
                ];
                if *ids_inside {
                    let inner = dict(vec![(
                        "displayIdentifier",
                        s(&format!("com.example.in{n}")),
                    )]);
                    p.push(("elements", Value::Array(vec![inner])));
                }
                dict(p)
            }
            K::Folder { pages, custom } => {
                let n = self.next();
                let lists = pages
                    .iter()
                    .map(|pg| {
                        Value::Array(
                            pg.iter()
                                .map(|off| {
                                    if *off {
                                        self.offloaded()
                                    } else {
                                        self.app(false)
                                    }
                                })
                                .collect(),
                        )
                    })
                    .collect();
                let name = if *custom {
                    "displayName"
                } else {
                    "defaultDisplayName"
                };
                dict(vec![
                    (name, s(&format!("Folder {n}"))),
                    ("iconLists", Value::Array(lists)),
                    ("listType", s("folder")),
                ])
            }
            K::Bare => {
                let n = self.next();
                s(&format!("com.example.bare{n}"))
            }
            K::BadFolder(kind) => {
                let n = self.next();
                let mut p = vec![
                    ("displayName", s(&format!("Bad {n}"))),
                    ("listType", s("folder")),
                ];
                let page = match kind {
                    0 => None,
                    1 => Some(vec![]),
                    2 => Some(vec![Value::Array(vec![])]),
                    3 => Some(vec![s("not a page")]),
                    4 => Some(vec![Value::Array(vec![
                        self.app(false),
                        s(&format!("com.example.loose{n}")),
                    ])]),
                    _ => Some(vec![Value::Array(vec![self.item(&K::Single {
                        ids: 1,
                        size: "small",
                        dup: false,
                    })])]),
                };
                if let Some(pages) = page {
                    p.push(("iconLists", Value::Array(pages)));
                }
                dict(p)
            }
        }
    }
}

fn tree(t: &Target) -> Value {
    let mut b = Builder {
        n: 0,
        clock: t.clock,
        last_single: None,
    };
    let dock = Value::Array(t.dock.iter().map(|k| b.item(k)).collect());
    let pages: Vec<Value> = t
        .pages
        .iter()
        .map(|p| Value::Array(p.iter().map(|k| b.item(k)).collect()))
        .collect();
    shaped(t.form, dock, pages)
}

fn shaped(form: Form, dock: Value, pages: Vec<Value>) -> Value {
    match form {
        Form::List => {
            let mut all = vec![dock];
            all.extend(pages);
            Value::Array(all)
        }
        Form::Dict | Form::DictIgnored => {
            let mut p = vec![("buttonBar", dock), ("iconLists", Value::Array(pages))];
            if form == Form::DictIgnored {
                p.push(("ignored", Value::Array(vec![])));
            }
            dict(p)
        }
    }
}

fn reply(v: &Value) -> RawReply {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    RawReply::parse(Bytes::from(out)).unwrap()
}

/// `before`: the target with one more page, so a read of the target is not `before`.
fn before_of(target: &Value) -> Value {
    let extra = Value::Array(vec![dict(vec![
        ("bundleIdentifier", s("com.example.prev")),
        ("displayIdentifier", s("com.example.prev")),
    ])]);
    let mut b = target.clone();
    match &mut b {
        Value::Array(a) => a.push(extra),
        Value::Dictionary(d) => {
            if let Some(Value::Array(p)) = d.get_mut("iconLists") {
                p.push(extra);
            }
        }
        _ => unreachable!(),
    }
    b
}

fn verdict(read: &Value, target: &Value) -> Verdict {
    let (session, _) = Session::read(&reply(target), Arc::new(Grid::default())).unwrap();
    compare(
        &reply(read),
        session.layout(),
        &reply(&before_of(target)),
        &WriteFacts::default(),
        &ReadbackPolicy::default(),
    )
}

// ---- an independent normal form -------------------------------------------------------------

/// The value with dictionary keys sorted and `iconModDate` (any type) left out. Two values with
/// one normal form differ only in what a readback leaves out. Every other date counts.
#[derive(Debug, PartialEq)]
enum Norm {
    Dict(BTreeMap<String, Norm>),
    List(Vec<Norm>),
    Leaf(String),
}

fn norm(v: &Value) -> Norm {
    match v {
        Value::Dictionary(d) => Norm::Dict(
            d.iter()
                .filter(|(k, _)| *k != "iconModDate")
                .map(|(k, x)| (k.clone(), norm(x)))
                .collect(),
        ),
        Value::Array(a) => Norm::List(a.iter().map(norm).collect()),
        Value::Date(d) => Norm::Leaf(format!("t{:?}", SystemTime::from(*d))),
        Value::Real(r) => Norm::Leaf(format!("r{}", r.to_bits())),
        other => Norm::Leaf(format!("{other:?}")),
    }
}

// ---- paths and mutations --------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Key(String),
    At(usize),
}

type Path = Vec<Step>;

fn get<'a>(v: &'a Value, path: &[Step]) -> &'a Value {
    path.iter().fold(v, |v, s| match (v, s) {
        (Value::Dictionary(d), Step::Key(k)) => &d[k.as_str()],
        (Value::Array(a), Step::At(i)) => &a[*i],
        _ => unreachable!("bad path"),
    })
}

fn get_mut<'a>(v: &'a mut Value, path: &[Step]) -> &'a mut Value {
    path.iter().fold(v, |v, s| match (v, s) {
        (Value::Dictionary(d), Step::Key(k)) => d.get_mut(k.as_str()).unwrap(),
        (Value::Array(a), Step::At(i)) => &mut a[*i],
        _ => unreachable!("bad path"),
    })
}

/// Every list, every dictionary and every leaf not under `iconModDate`, by path. Dates are
/// leaves.
#[derive(Default)]
struct Sites {
    lists: Vec<Path>,
    dicts: Vec<Path>,
    leaves: Vec<Path>,
}

fn sites(v: &Value) -> Sites {
    fn walk(v: &Value, path: &mut Path, out: &mut Sites, volatile: bool) {
        match v {
            Value::Array(a) => {
                out.lists.push(path.clone());
                for (i, x) in a.iter().enumerate() {
                    path.push(Step::At(i));
                    walk(x, path, out, false);
                    path.pop();
                }
            }
            Value::Dictionary(d) => {
                out.dicts.push(path.clone());
                for (k, x) in d {
                    path.push(Step::Key(k.clone()));
                    walk(x, path, out, k == "iconModDate");
                    path.pop();
                }
            }
            _ if volatile => {}
            _ => out.leaves.push(path.clone()),
        }
    }
    let mut out = Sites::default();
    walk(v, &mut Vec::new(), &mut out, false);
    out
}

#[derive(Clone, Debug)]
enum Op {
    ChangeLeaf,
    AddKey,
    RemoveKey,
    Insert,
    Delete,
    Move,
    Swap,
    MoveAcross,
    Shape,
    /// The value of a field takes another type.
    Retype,
}

#[derive(Clone, Debug)]
struct Mutation {
    op: Op,
    a: Index,
    b: Index,
    c: Index,
    d: Index,
}

fn arb_mutation() -> impl Strategy<Value = Mutation> {
    (
        prop::sample::select(vec![
            Op::ChangeLeaf,
            Op::ChangeLeaf,
            Op::AddKey,
            Op::RemoveKey,
            Op::RemoveKey,
            Op::Insert,
            Op::Insert,
            Op::Delete,
            Op::Move,
            Op::Swap,
            Op::MoveAcross,
            Op::Shape,
            Op::Retype,
            Op::Retype,
        ]),
        any::<Index>(),
        any::<Index>(),
        any::<Index>(),
        any::<Index>(),
    )
        .prop_map(|(op, a, b, c, d)| Mutation { op, a, b, c, d })
}

/// What a mutation did, for the oracle.
#[derive(Debug)]
enum Did {
    /// A list `at` was reordered (move or swap within it).
    Reordered {
        at: Path,
    },
    /// `value` was inserted into the list `at`, at `index`.
    Inserted {
        at: Path,
        index: usize,
        value: Value,
    },
    /// The field `key` of the dictionary `at` was removed or changed.
    Field {
        at: Path,
        key: String,
    },
    Other,
}

fn insert_pool(n: usize, list: &[Value], pick: Index) -> Value {
    match n % 7 {
        0 => s("com.example.ins"),
        1 => dict(vec![
            ("bundleIdentifier", s("com.example.fresh")),
            ("displayIdentifier", s("com.example.fresh")),
        ]),
        2 => dict(vec![
            ("displayIdentifier", s("clip.fresh")),
            ("webClipURL", s("https://example.test/fresh")),
        ]),
        3 => Value::Array(vec![]),
        4 => dict(vec![("k", s("v"))]),
        5 if !list.is_empty() => list[pick.index(list.len())].clone(),
        _ => Value::Integer(7.into()),
    }
}

fn changed_leaf(v: &Value) -> Value {
    match v {
        Value::String(x) => Value::String(format!("{x}x")),
        Value::Boolean(b) => Value::Boolean(!b),
        Value::Integer(i) => Value::Integer((i.as_signed().unwrap_or(0) + 1).into()),
        Value::Real(r) => Value::Real(r + 0.5),
        Value::Data(d) => {
            let mut d = d.clone();
            d.push(1);
            Value::Data(d)
        }
        Value::Date(d) => Value::Date((SystemTime::from(*d) + Duration::from_secs(1)).into()),
        other => other.clone(),
    }
}

/// `v` as another type.
fn retyped(v: &Value) -> Value {
    match v {
        Value::String(x) => date(1_000 + x.len() as u64, 0),
        Value::Date(_) => s("2023-11-14T22:13:20Z"),
        Value::Dictionary(d) => Value::Array(d.values().cloned().collect()),
        Value::Array(a) => {
            let mut d = Dictionary::new();
            for (i, x) in a.iter().enumerate() {
                d.insert(i.to_string(), x.clone());
            }
            Value::Dictionary(d)
        }
        Value::Integer(_) => Value::Real(1.5),
        Value::Real(_) => Value::Integer(1.into()),
        Value::Boolean(b) => Value::Integer(i64::from(*b).into()),
        Value::Data(_) => s("data"),
        other => Value::Boolean(matches!(other, Value::Uid(_))),
    }
}

/// The value an added key takes: some types a phone sends.
fn added_value(n: usize) -> Value {
    match n % 4 {
        0 => s("added"),
        1 => date(1, 0),
        2 => Value::Boolean(false),
        _ => Value::Array(vec![]),
    }
}

/// Added keys: unknown ones, and ones that change how an entry classifies.
const ADDED_KEYS: [&str; 7] = [
    "zz0",
    "zz1",
    "elementType",
    "webClipURL",
    "iconType",
    "gridSize",
    "listType",
];

/// Apply `m` to a copy of `t`. `None` when it does not apply to this tree.
fn mutate(t: &Value, m: &Mutation) -> Option<(Value, Did)> {
    let mut v = t.clone();
    let st = sites(t);
    let pick = |v: &[Path], i: &Index| (!v.is_empty()).then(|| v[i.index(v.len())].clone());
    let did = match m.op {
        Op::ChangeLeaf => {
            let p = pick(&st.leaves, &m.a)?;
            let leaf = get_mut(&mut v, &p);
            *leaf = changed_leaf(leaf);
            match p.split_last() {
                Some((Step::Key(k), at)) => Did::Field {
                    at: at.to_vec(),
                    key: k.clone(),
                },
                _ => Did::Other,
            }
        }
        Op::AddKey => {
            let p = pick(&st.dicts, &m.a)?;
            let Value::Dictionary(d) = get_mut(&mut v, &p) else {
                unreachable!()
            };
            let key = ADDED_KEYS[m.b.index(ADDED_KEYS.len())];
            if d.contains_key(key) {
                return None;
            }
            d.insert(key.into(), added_value(m.c.index(4)));
            Did::Other
        }
        Op::RemoveKey => {
            let p = pick(&st.dicts, &m.a)?;
            let Value::Dictionary(d) = get_mut(&mut v, &p) else {
                unreachable!()
            };
            let keys: Vec<String> = d.keys().filter(|k| *k != "iconModDate").cloned().collect();
            if keys.is_empty() {
                return None;
            }
            let key = keys[m.b.index(keys.len())].clone();
            let mut out = Dictionary::new();
            for (k, x) in d.iter() {
                if *k != key {
                    out.insert(k.clone(), x.clone());
                }
            }
            *d = out;
            Did::Field { at: p, key }
        }
        Op::Insert => {
            let p = pick(&st.lists, &m.a)?;
            let Value::Array(a) = get_mut(&mut v, &p) else {
                unreachable!()
            };
            let value = insert_pool(m.c.index(7), a, m.d);
            let index = m.b.index(a.len() + 1);
            a.insert(index, value.clone());
            Did::Inserted {
                at: p,
                index,
                value,
            }
        }
        Op::Delete => {
            let p = pick(&st.lists, &m.a)?;
            let Value::Array(a) = get_mut(&mut v, &p) else {
                unreachable!()
            };
            if a.is_empty() {
                return None;
            }
            a.remove(m.b.index(a.len()));
            Did::Other
        }
        Op::Move | Op::Swap => {
            let p = pick(&st.lists, &m.a)?;
            let Value::Array(a) = get_mut(&mut v, &p) else {
                unreachable!()
            };
            if a.len() < 2 {
                return None;
            }
            let (i, j) = (m.b.index(a.len()), m.c.index(a.len()));
            if i == j {
                return None;
            }
            if matches!(m.op, Op::Swap) {
                a.swap(i, j);
            } else {
                let x = a.remove(i);
                a.insert(j, x);
            }
            Did::Reordered { at: p }
        }
        Op::MoveAcross => {
            let from = pick(&st.lists, &m.a)?;
            let to = pick(&st.lists, &m.b)?;
            // Not into itself or into what it holds.
            if to.starts_with(&from) || from.starts_with(&to) {
                return None;
            }
            let Value::Array(a) = get_mut(&mut v, &from) else {
                unreachable!()
            };
            if a.is_empty() {
                return None;
            }
            let i = m.c.index(a.len());
            // Removing entry `i` shifts later siblings: only move when `to` is not below them.
            if let Some(Step::At(k)) = to.get(from.len())
                && *k >= i
            {
                return None;
            }
            let x = a.remove(i);
            let Value::Array(b) = get_mut(&mut v, &to) else {
                unreachable!()
            };
            let j = m.d.index(b.len() + 1);
            b.insert(j, x);
            Did::Other
        }
        Op::Retype => {
            let p = pick(&st.dicts, &m.a)?;
            let Value::Dictionary(d) = get_mut(&mut v, &p) else {
                unreachable!()
            };
            let keys: Vec<String> = d.keys().filter(|k| *k != "iconModDate").cloned().collect();
            if keys.is_empty() {
                return None;
            }
            let key = keys[m.b.index(keys.len())].clone();
            let x = d.get_mut(&key).unwrap();
            *x = retyped(x);
            Did::Field { at: p, key }
        }
        Op::Shape => {
            // Only from a top level in a form a phone sends (an earlier mutation may break it).
            let modeled = match &v {
                Value::Array(a) => !a.is_empty(),
                Value::Dictionary(d) => {
                    d.contains_key("buttonBar")
                        && d.get("iconLists").and_then(Value::as_array).is_some()
                }
                _ => false,
            };
            if !modeled {
                return None;
            }
            v = match (&v, m.a.index(4)) {
                (Value::Array(a), 0) => shaped(Form::Dict, a[0].clone(), a[1..].to_vec()),
                (Value::Array(_), 1) => Value::Array(vec![v.clone()]),
                (Value::Array(a), _) => shaped(Form::DictIgnored, a[0].clone(), a[1..].to_vec()),
                (Value::Dictionary(d), 0) => {
                    let mut all = vec![d["buttonBar"].clone()];
                    all.extend(d["iconLists"].as_array().unwrap().iter().cloned());
                    Value::Array(all)
                }
                (Value::Dictionary(d), 1) => {
                    let mut d = d.clone();
                    d.insert("buttonBar".into(), Value::Boolean(false));
                    Value::Dictionary(d)
                }
                (Value::Dictionary(d), 2) => {
                    let mut out = Dictionary::new();
                    for (k, x) in d.iter().filter(|(k, _)| *k != "buttonBar") {
                        out.insert(k.clone(), x.clone());
                    }
                    Value::Dictionary(out)
                }
                (Value::Dictionary(d), _) => {
                    let mut d = d.clone();
                    if d.contains_key("ignored") {
                        let mut out = Dictionary::new();
                        for (k, x) in d.iter().filter(|(k, _)| *k != "ignored") {
                            out.insert(k.clone(), x.clone());
                        }
                        d = out;
                    } else {
                        d.insert("ignored".into(), Value::Array(vec![]));
                    }
                    Value::Dictionary(d)
                }
                _ => unreachable!(),
            };
            Did::Other
        }
    };
    Some((v, did))
}

// ---- the oracle: is this mutation exactly one named transform? ------------------------------

/// The path of the list of pages, and of the dock.
fn page_list(root: &Value) -> Path {
    match root {
        Value::Array(_) => vec![],
        _ => vec![Step::Key("iconLists".into())],
    }
}

/// A top-level page: an entry of the page list (in the list form, any but the dock).
fn is_page(root: &Value, at: &[Step]) -> bool {
    let pl = page_list(root);
    at.len() == pl.len() + 1
        && at.starts_with(&pl)
        && match (&pl.is_empty(), at.last()) {
            (true, Some(Step::At(i))) => *i >= 1,
            (false, Some(Step::At(_))) => true,
            _ => false,
        }
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.as_dictionary()?.get(key)?.as_string()
}

fn is_single(v: &Value) -> bool {
    text(v, "elementType") == Some("widget") && !v.as_dictionary().unwrap().contains_key("elements")
}

fn is_stack(v: &Value) -> bool {
    text(v, "iconType") == Some("custom")
        && v.as_dictionary()
            .is_some_and(|d| d.contains_key("elements"))
}

fn is_widget(v: &Value) -> bool {
    is_single(v) || is_stack(v)
}

/// How many times `x` occurs as a string value or a key anywhere in `v`.
fn occurrences(v: &Value, x: &str) -> usize {
    match v {
        Value::String(y) => usize::from(y == x),
        Value::Array(a) => a.iter().map(|y| occurrences(y, x)).sum(),
        Value::Dictionary(d) => d
            .iter()
            .map(|(k, y)| usize::from(k == x) + occurrences(y, x))
            .sum(),
        _ => 0,
    }
}

/// A widget whose display id occurs only inside it, in the target and in the read.
fn unique_widget(target: &Value, read: &Value, at: &[Step]) -> bool {
    let Some(d) = text(get(target, at), "displayIdentifier") else {
        return false;
    };
    let own = |v: &Value| occurrences(get(v, at), d);
    occurrences(target, d) == own(target) && occurrences(read, d) == own(read)
}

/// P25: entries of one page moved, and the entries that are not widgets keep their order.
/// Never a match: where a widget lands is inferred, not measured.
fn widgets_moved(target: &Value, read: &Value, did: &Did) -> bool {
    let Did::Reordered { at } = did else {
        return false;
    };
    let rest = |v: &Value| -> Vec<Value> {
        get(v, at)
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| !is_widget(x))
            .cloned()
            .collect()
    };
    is_page(target, at) && rest(target) == rest(read)
}

/// The tolerances that may give a `Match`, as the design states them, checked on the mutation.
fn tolerable(target: &Value, read: &Value, did: &Did) -> bool {
    match did {
        // G8, C7: a fresh web clip or a fresh app (the inventory is empty) on a page. P17: an
        // empty page.
        Did::Inserted { at, index, value } => {
            let fresh = matches!(
                text(value, "displayIdentifier"),
                Some("clip.fresh" | "com.example.fresh")
            );
            let empty_page = value == &Value::Array(vec![])
                && *at == page_list(target)
                && match target {
                    // In the dock's place, the dock becomes a page: only an empty dock gives
                    // an empty page.
                    Value::Array(a) => *index >= 1 || a[0] == Value::Array(vec![]),
                    _ => true,
                };
            (fresh && is_page(target, at)) || empty_page
        }
        // P26: a single widget lost an id field. P14: a stack's selection changed or went away.
        // Only for a widget whose display id is nowhere else.
        Did::Field { at, key }
            if !at.is_empty()
                && is_page(target, &at[..at.len() - 1])
                && unique_widget(target, read, at) =>
        {
            let (t, r) = (get(target, at), get(read, at));
            let removed = !r.as_dictionary().unwrap().contains_key(key);
            let names_an_element = || {
                let Some(sel) = text(r, key) else {
                    return false;
                };
                r.as_dictionary().unwrap()["elements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| text(e, "uniqueIdentifier") == Some(sel))
            };
            (is_single(t)
                && removed
                && matches!(
                    key.as_str(),
                    "uniqueIdentifier" | "userSelectedElementIdentifier"
                ))
                || (is_stack(t)
                    && key == "userSelectedElementIdentifier"
                    && (removed || names_an_element()))
        }
        _ => false,
    }
}

/// Every `iconModDate` changed (sometimes to another type), some dropped, some added.
fn shift_volatile(v: &Value, seed: u64) -> Value {
    fn walk(v: &Value, seed: &mut u64) -> Value {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        match v {
            Value::Dictionary(d) => {
                let mut out = Dictionary::new();
                for (k, x) in d {
                    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    if k == "iconModDate" && seed.is_multiple_of(5) {
                        continue;
                    }
                    let x = if k == "iconModDate" {
                        if seed.is_multiple_of(3) {
                            s("now")
                        } else {
                            date(*seed % 2_000_000_000, u32::try_from(*seed >> 40).unwrap())
                        }
                    } else {
                        walk(x, seed)
                    };
                    out.insert(k.clone(), x);
                }
                if !out.contains_key("iconModDate") && seed.is_multiple_of(7) {
                    out.insert("iconModDate".into(), date(*seed % 1_000_000, 3));
                }
                Value::Dictionary(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(|x| walk(x, seed)).collect()),
            other => other.clone(),
        }
    }
    let mut seed = seed;
    walk(v, &mut seed)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(2048),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..ProptestConfig::default()
    })]

    /// The target read back is an exact `Match`, and so is any read that differs from it in
    /// volatile fields alone.
    #[test]
    fn only_volatile_changes_still_match(t in arb_target(), seed in any::<u64>()) {
        let target = tree(&t);
        let v = verdict(&target, &target);
        prop_assert!(matches!(&v, Verdict::Match { tolerated, .. } if tolerated.is_empty()), "{:?}", v);
        let read = shift_volatile(&target, seed);
        prop_assert_eq!(norm(&read), norm(&target));
        let v = verdict(&read, &target);
        prop_assert!(matches!(&v, Verdict::Match { tolerated, .. } if tolerated.is_empty()), "{:?}", v);
    }

    /// One mutation of the read is never `Match`, unless it is exactly a named transform. A
    /// named transform is a `Match` with a tolerance. Widgets moved on their page are
    /// `Inconclusive`.
    #[test]
    fn one_mutation_is_never_a_match_unless_it_is_a_named_transform(
        t in arb_target(), m in arb_mutation(),
    ) {
        let target = tree(&t);
        let Some((read, did)) = mutate(&target, &m) else { return Ok(()); };
        prop_assume!(norm(&read) != norm(&target));
        let v = verdict(&read, &target);
        if tolerable(&target, &read, &did) {
            prop_assert!(
                matches!(&v, Verdict::Match { tolerated, .. } if !tolerated.is_empty()),
                "{:?} ({:?}) gave {:?}", m, did, v
            );
        } else if widgets_moved(&target, &read, &did) {
            prop_assert!(matches!(&v, Verdict::Inconclusive { .. }), "{:?} ({:?}) gave {:?}", m, did, v);
        } else {
            prop_assert!(!v.holds_target(), "{:?} ({:?}) gave {:?}", m, did, v);
        }
    }

    /// One or two mutations no transform may absorb, plus one or two that a transform does
    /// absorb: never `Match`. The absorbed ones alone are a `Match` with a tolerance.
    #[test]
    fn an_absorbed_change_never_hides_another(
        t in arb_target(),
        m1 in arb_mutation(),
        m2 in prop::option::of(arb_mutation()),
        absorbed in prop::collection::vec((0u8..3, any::<Index>(), any::<Index>()), 1..3),
    ) {
        let target = tree(&t);

        // The absorbed changes alone.
        let only = absorb(&target, &absorbed);
        let v = verdict(&only, &target);
        prop_assert!(
            matches!(&v, Verdict::Match { tolerated, .. } if !tolerated.is_empty()),
            "{:?} gave {:?}", absorbed, v
        );

        // On top of changes that no transform may absorb.
        let Some((r1, d1)) = mutate(&target, &m1) else { return Ok(()); };
        prop_assume!(!tolerable(&target, &r1, &d1));
        let mut read = r1;
        if let Some(m2) = &m2 {
            let Some((r2, d2)) = mutate(&read, m2) else { return Ok(()); };
            // Two edits of one field can add up to one a transform absorbs.
            let same_field = matches!((&d1, &d2), (
                Did::Field { at: a1, key: k1 }, Did::Field { at: a2, key: k2 }
            ) if a1 == a2 && k1 == k2);
            prop_assume!(!same_field && !tolerable(&read, &r2, &d2));
            read = r2;
        }
        prop_assume!(norm(&read) != norm(&target));
        let read = absorb(&read, &absorbed);
        let v = verdict(&read, &target);
        prop_assert!(!v.holds_target(), "{:?} {:?} + {:?} gave {:?}", m1, m2, absorbed, v);
    }
}

/// Changes a transform absorbs: `0` a fresh web clip on a page, `1` a fresh app on a page, `2`
/// an empty page. Each id is used once. Empty pages go in last, so no entry lands on one. A
/// tree whose pages cannot be found is left as it is.
fn absorb(v: &Value, changes: &[(u8, Index, Index)]) -> Value {
    let mut v = v.clone();
    let mut changes: Vec<(usize, &(u8, Index, Index))> = changes.iter().enumerate().collect();
    changes.sort_by_key(|(_, (kind, _, _))| *kind == 2);
    for (n, (kind, page, at)) in changes {
        let pl = page_list(&v);
        let Some(Value::Array(pages)) = pl.iter().try_fold(&mut v, |v, s| match (v, s) {
            (Value::Dictionary(d), Step::Key(k)) => d.get_mut(k.as_str()),
            _ => None,
        }) else {
            continue;
        };
        // In the list form the dock is entry 0.
        let first = usize::from(pl.is_empty());
        if pages.len() <= first {
            continue;
        }
        let i = first + page.index(pages.len() - first);
        let entry = match kind {
            0 => dict(vec![
                ("displayIdentifier", s(&format!("clip.absorbed{n}"))),
                (
                    "webClipURL",
                    s(&format!("https://example.test/absorbed{n}")),
                ),
            ]),
            1 => {
                let id = format!("com.example.absorbed{n}");
                dict(vec![
                    ("bundleIdentifier", s(&id)),
                    ("displayIdentifier", s(&id)),
                ])
            }
            _ => {
                pages.insert(i, Value::Array(vec![]));
                continue;
            }
        };
        let Value::Array(p) = &mut pages[i] else {
            continue;
        };
        let j = at.index(p.len() + 1);
        p.insert(j, entry);
    }
    v
}
