//! `iconModDate` is invisible to every judgement: whatever it holds, at whatever depth, no
//! readback verdict, `diff` or `replay` result changes. Its content may repeat any string of the
//! layout (a display id, a unique identifier, a key), so a walker that reads it would count
//! that string twice. Only the write path keeps the field, so the phone gets its bytes back.
//! Synthetic ids only.

mod common;

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed};
use tidy_core::{Grid, Layout, RawReply, ReadbackPolicy, Session, WriteFacts, diff, replay};

use common::dates::portable_date;
use common::judge::{judge, plain};
use common::synth::{Shape, value as synth_value};
use common::xml::{It, Spec, app, dict, s, value, widget_with};

const KEY: &str = "iconModDate";

fn grid() -> Arc<Grid> {
    Arc::new(Grid::default())
}

fn reply_of(v: &Value) -> RawReply {
    let mut bytes = Vec::new();
    v.to_writer_binary(&mut bytes).unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

fn spec_value(spec: &Spec) -> Value {
    let mut out = vec![Value::Array(spec.dock.iter().map(value).collect())];
    out.extend(
        spec.pages
            .iter()
            .map(|p| Value::Array(p.iter().map(value).collect())),
    );
    Value::Array(out)
}

/// Review round 7, finding 3: an app's `iconModDate` that repeats the display id of a widget
/// whose `uniqueIdentifier` the phone dropped. The widget pairs as before: a match.
#[test]
fn a_nested_icon_mod_date_does_not_make_a_widget_ambiguous() {
    let target = Spec::new(
        Vec::new(),
        vec![vec![app("a"), widget_with("w", "small", Some("u1"), None)]],
    );
    let dropped = Spec::new(
        Vec::new(),
        vec![vec![app("a"), widget_with("w", "small", None, None)]],
    );
    let mut read = spec_value(&dropped);
    let page = read.as_array_mut().unwrap()[1].as_array_mut().unwrap();
    page[0].as_dictionary_mut().unwrap().insert(
        KEY.to_owned(),
        Value::Array(vec![dict(vec![("nested", s("widget.w"))])]),
    );
    let check = |r: &RawReply| {
        plain(judge(
            r,
            &target.reply(),
            &Spec::new(Vec::new(), vec![vec![app("b1")]]).reply(),
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        ))
    };
    let clean = check(&dropped.reply());
    assert!(
        matches!(clean, common::judge::Plain::Match(..)),
        "{clean:?}"
    );
    assert_eq!(check(&reply_of(&read)), clean);
}

// ---- arbitrary content under `iconModDate` ------------------------------------------------

/// Content for `iconModDate`. Strings and keys are indices into the strings of the layout.
#[derive(Clone, Debug)]
enum Junk {
    Str(usize),
    Int(i64),
    Date(u64),
    Bool(bool),
    List(Vec<Junk>),
    Dict(Vec<(usize, Junk)>),
}

fn arb_junk() -> impl Strategy<Value = Junk> {
    let leaf = prop_oneof![
        4 => any::<usize>().prop_map(Junk::Str),
        1 => any::<i64>().prop_map(Junk::Int),
        1 => (0u64..128).prop_map(Junk::Date),
        1 => any::<bool>().prop_map(Junk::Bool),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Junk::List),
            prop::collection::vec((any::<usize>(), inner), 0..4).prop_map(Junk::Dict),
        ]
    })
}

/// One choice per dictionary, in walk order, used round robin: `None` leaves it alone.
fn arb_junks() -> impl Strategy<Value = Vec<Option<Junk>>> {
    prop::collection::vec(prop::option::weighted(0.4, arb_junk()), 1..12)
}

fn make(j: &Junk, pool: &[String]) -> Value {
    let pick = |i: usize| pool[i % pool.len()].clone();
    match j {
        Junk::Str(i) => Value::String(pick(*i)),
        Junk::Int(n) => Value::Integer((*n).into()),
        Junk::Date(t) => portable_date(1_700_000_000, *t),
        Junk::Bool(b) => Value::Boolean(*b),
        Junk::List(xs) => Value::Array(xs.iter().map(|x| make(x, pool)).collect()),
        Junk::Dict(xs) => {
            let mut d = Dictionary::new();
            for (k, x) in xs {
                d.insert(pick(*k), make(x, pool));
            }
            Value::Dictionary(d)
        }
    }
}

/// Every string and every dictionary key in `v`, and the key itself.
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(x) => out.push(x.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Dictionary(d) => {
            for (k, x) in d {
                out.push(k.clone());
                strings(x, out);
            }
        }
        _ => {}
    }
}

fn pool(vs: &[&Value]) -> Vec<String> {
    let mut out = vec![KEY.to_owned()];
    for v in vs {
        strings(v, &mut out);
    }
    out
}

/// `v` with `iconModDate` set in dictionaries at any depth, the content from `junks`. A key
/// that is there already gets a new value in its place; a new one goes last.
fn garble(v: &Value, junks: &[Option<Junk>], pool: &[String]) -> Value {
    fn walk(v: &mut Value, junks: &[Option<Junk>], pool: &[String], n: &mut usize) {
        match v {
            Value::Dictionary(d) => {
                for (_, x) in d.iter_mut() {
                    walk(x, junks, pool, n);
                }
                if let Some(j) = &junks[*n % junks.len()] {
                    d.insert(KEY.to_owned(), make(j, pool));
                }
                *n += 1;
            }
            Value::Array(a) => {
                for x in a {
                    walk(x, junks, pool, n);
                }
            }
            _ => {}
        }
    }
    let mut out = v.clone();
    walk(&mut out, junks, pool, &mut 0);
    out
}

// ---- generators --------------------------------------------------------------------------

/// A spec whose widgets may carry a unique id, with a twin where the phone dropped every
/// unique id: the read that needs the widget pairing.
fn arb_specs() -> impl Strategy<Value = (Spec, Spec)> {
    let item = prop_oneof![
        6 => Just(0u8),
        2 => Just(1u8),
        1 => Just(2u8),
        1 => Just(3u8),
    ];
    prop::collection::vec(prop::collection::vec(item, 1..8), 1..4).prop_map(|pages| {
        let mut n = 0;
        let mut keep = Vec::new();
        let mut drop = Vec::new();
        for p in &pages {
            let (mut held, mut reset) = (Vec::new(), Vec::new());
            for kind in p {
                n += 1;
                let name = format!("n{n}");
                let (a, b) = match kind {
                    0 => (app(&name), app(&name)),
                    1 => (
                        widget_with(&name, "small", Some(&format!("u{n}")), None),
                        widget_with(&name, "small", None, None),
                    ),
                    2 => (
                        widget_with(&name, "medium", Some(&format!("u{n}")), None),
                        widget_with(&name, "medium", None, None),
                    ),
                    _ => (
                        It::Folder {
                            name: format!("F{n}"),
                            pages: vec![vec![format!("{name}a"), format!("{name}b")]],
                        },
                        It::Folder {
                            name: format!("F{n}"),
                            pages: vec![vec![format!("{name}a"), format!("{name}b")]],
                        },
                    ),
                };
                held.push(a);
                reset.push(b);
            }
            keep.push(held);
            drop.push(reset);
        }
        (Spec::new(Vec::new(), keep), Spec::new(Vec::new(), drop))
    })
}

fn arb_shape() -> impl Strategy<Value = Shape> {
    prop_oneof![
        8 => Just(Shape::App),
        1 => Just(Shape::Widget("small")),
        1 => Just(Shape::Stack),
        1 => Just(Shape::OpaqueUnsized),
        1 => Just(Shape::Bare),
        1 => Just(Shape::Nested),
        1 => Just(Shape::Twin),
        2 => prop::collection::vec(1usize..4, 1..3).prop_map(Shape::Folder),
    ]
}

fn arb_state() -> impl Strategy<Value = (Vec<Shape>, Vec<Vec<Shape>>)> {
    (
        prop::collection::vec(Just(Shape::App), 0..3),
        prop::collection::vec(prop::collection::vec(arb_shape(), 0..8), 1..4),
    )
}

/// A second state: the first with one item gone and the pages in another order, so `diff` and
/// `replay` have something to report.
fn changed(v: &Value, cut: usize, rotate: usize) -> Value {
    let mut v = v.clone();
    let top = v.as_array_mut().unwrap();
    let page = 1 + cut % (top.len() - 1);
    let items = top[page].as_array_mut().unwrap();
    if !items.is_empty() {
        items.remove(cut % items.len());
    }
    if top.len() > 2 {
        let by = rotate % (top.len() - 1);
        top[1..].rotate_left(by);
    }
    v
}

/// `a` and then `b` read by one session: the keys of `b` match those of `a`.
fn two_reads(a: &Value, b: &Value) -> Option<(Layout, Layout)> {
    let (mut s, _) = Session::read(&reply_of(a), grid(), &tidy_core::Looks::new()).ok()?;
    let first = s.layout().clone();
    s.reread(&reply_of(b), grid()).ok()?;
    Some((first, s.layout().clone()))
}

fn config() -> ProptestConfig {
    let env = |name: &str, default: u64| {
        std::env::var(name).ok().map_or(default, |v| {
            v.parse()
                .unwrap_or_else(|_| panic!("{name}={v:?} is not a number"))
        })
    };
    ProptestConfig {
        cases: env("PROPTEST_CASES", 256)
            .try_into()
            .expect("PROPTEST_CASES fits a u32"),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        rng_seed: RngSeed::Fixed(env("PROPTEST_RNG_SEED", 0x000d_a7e5)),
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    /// A readback with `iconModDate` anywhere has the verdict of the same readback without it,
    /// and so does a `before` with it.
    #[test]
    fn icon_mod_date_never_changes_a_verdict(
        (target, dropped) in arb_specs(),
        use_dropped in any::<bool>(),
        junks in arb_junks(),
        before_junks in arb_junks(),
        strict in any::<bool>(),
    ) {
        let t = target.reply();
        let read = spec_value(if use_dropped { &dropped } else { &target });
        let before = spec_value(&Spec::new(Vec::new(), vec![vec![app("b1")]]));
        let pool = pool(&[&read, &spec_value(&target)]);
        let p = if strict { ReadbackPolicy::strict() } else { ReadbackPolicy::default() };
        let f = WriteFacts::default();
        let clean = plain(judge(&reply_of(&read), &t, &reply_of(&before), &f, &p));
        let noisy = plain(judge(
            &reply_of(&garble(&read, &junks, &pool)),
            &t,
            &reply_of(&garble(&before, &before_junks, &pool)),
            &f,
            &p,
        ));
        prop_assert_eq!(noisy, clean);
    }

    /// `diff` and `replay` of reads with `iconModDate` anywhere give what they give without it.
    #[test]
    fn icon_mod_date_never_changes_diff_or_replay(
        (dock, pages) in arb_state(),
        cut in any::<usize>(),
        rotate in any::<usize>(),
        junks in prop::collection::vec(arb_junks(), 3),
    ) {
        let a = synth_value(&dock, &pages);
        let b = changed(&a, cut, rotate);
        let c = changed(&a, cut / 7 + 1, rotate / 3);
        let pool = pool(&[&a, &b, &c]);
        let noisy: Vec<Value> = [&a, &b, &c]
            .iter()
            .zip(&junks)
            .map(|(v, j)| garble(v, j, &pool))
            .collect();
        let (Some((pa, pb)), Some((na, nb))) = (two_reads(&a, &b), two_reads(&noisy[0], &noisy[1]))
        else {
            return Ok(());
        };
        prop_assert_eq!(diff(&pa, &pb), diff(&na, &nb));
        let (Some((_, pc)), Some((_, nc))) = (two_reads(&a, &c), two_reads(&noisy[0], &noisy[2]))
        else {
            return Ok(());
        };
        match (replay(&pa, &pb, &pc), replay(&na, &nb, &nc)) {
            (Ok(p), Ok(n)) => {
                prop_assert_eq!(&n.conflicts, &p.conflicts);
                prop_assert!(diff(&p.layout, &n.layout).is_empty());
            }
            (Err(p), Err(n)) => prop_assert_eq!(n, p),
            (p, n) => prop_assert!(false, "{:?}\n{:?}", p, n),
        }
    }
}
