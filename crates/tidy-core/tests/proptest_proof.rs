//! A `TargetHeld` proof is for the last look at the phone. Random runs of reads, compares,
//! applies, edits and answers of the phone on one session, checked against a model that knows
//! only the order of the events: an apply takes the reply only when the event just before it is
//! the compare that made its proof, with that same reply. Every look at the phone is an event,
//! whatever came of it: a reply handed to the session, and an answer the device recorded in
//! `Looks` and nobody handed in (a reply, an error envelope, a transport error). Every change of
//! the draft is one too. A compare judges only the phone's last answer. Synthetic ids only.

mod common;

use std::sync::Arc;

use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed};
use tidy_core::{
    Container, DecodeError, Grid, Looks, Place, RawReply, ReadbackPolicy, Session, TargetHeld,
    WriteFacts,
};

use common::xml::{Spec, apps};

/// The phones a run reads from. The first is the first read. Edits swap the first two icons of
/// the first page, so the draft often equals the first two.
const PHONES: [&[&str]; 5] = [
    &["a", "b"],
    &["b", "a"],
    &["a", "c"],
    &["a"],
    &["c", "a", "b"],
];

fn phone(i: usize) -> RawReply {
    Spec::new(Vec::new(), vec![apps(PHONES[i % PHONES.len()])]).reply()
}

fn grid(wide: bool) -> Arc<Grid> {
    Arc::new(Grid {
        cols: if wide { 5 } else { 4 },
        ..Grid::default()
    })
}

#[derive(Clone, Debug)]
enum Op {
    /// The second icon of the first page goes first.
    Swap,
    Undo,
    Redo,
    /// The device reads `phone`, and the session re-reads it.
    Reread(usize),
    RereadKeepingEdits(usize),
    /// The device reads `phone`, and nobody hands the reply to the session.
    Answer(usize),
    /// The phone answers with an error envelope, or the transport fails once the request went
    /// out.
    Failed,
    /// A readback compare. `answered`: the device reads `phone` first; otherwise the reply is
    /// judged as it is, and is not judged unless it is the phone's last answer. `wide` uses a
    /// grid the draft was not laid out on: a mismatch.
    Compare {
        phone: usize,
        wide: bool,
        answered: bool,
    },
    /// Apply with a proof made earlier in the run. `own` hands the reply the proof was made
    /// for; otherwise `phone` is handed.
    Apply {
        proof: usize,
        own: bool,
        phone: usize,
    },
}

fn arb_op() -> impl Strategy<Value = Op> {
    let phone = 0..PHONES.len();
    prop_oneof![
        3 => Just(Op::Swap),
        1 => Just(Op::Undo),
        1 => Just(Op::Redo),
        1 => phone.clone().prop_map(Op::Reread),
        1 => phone.clone().prop_map(Op::RereadKeepingEdits),
        2 => phone.clone().prop_map(Op::Answer),
        1 => Just(Op::Failed),
        5 => (phone.clone(), prop::bool::weighted(0.1), prop::bool::weighted(0.8))
            .prop_map(|(phone, wide, answered)| Op::Compare { phone, wide, answered }),
        4 => (0usize..8, prop::bool::weighted(0.8), phone).prop_map(|(proof, own, phone)| Op::Apply { proof, own, phone }),
    ]
}

/// What happened, in order. The model of the session is this list and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// A look at the phone that made the proof with this number.
    Proved(usize),
    /// Any other look at the phone: a read, a compare with no match, an apply, an answer of the
    /// phone nobody handed in.
    Looked,
    /// The draft changed.
    Edited,
}

fn swap(s: &mut Session) -> bool {
    let Some(page) = s.layout().pages().first() else {
        return false;
    };
    let Some(second) = page.tiles().get(1).map(tidy_core::Tile::id) else {
        return false;
    };
    let to = Place {
        container: Container::Page(page.key()),
        index: 0,
    };
    s.move_item(&second, to).is_ok()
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
        rng_seed: RngSeed::Fixed(env("PROPTEST_RNG_SEED", 0x0070_0f5e)),
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    /// An apply succeeds exactly when its proof comes from the last event and it hands the
    /// reply of that compare.
    #[test]
    fn only_the_proof_of_the_last_look_applies(ops in prop::collection::vec(arb_op(), 1..40)) {
        let looks = Looks::new();
        let (mut s, _) = Session::read(&phone(0), grid(false), &looks).unwrap();
        let mut log: Vec<Event> = Vec::new();
        // The phone's last answer when it was a reply, as an index into `PHONES`.
        let mut last: Option<usize> = None;
        let mut proofs: Vec<(TargetHeld, usize)> = Vec::new();
        for op in &ops {
            match *op {
                Op::Swap => {
                    if swap(&mut s) {
                        log.push(Event::Edited);
                    }
                }
                Op::Undo => {
                    if s.undo() {
                        log.push(Event::Edited);
                    }
                }
                Op::Redo => {
                    if s.redo() {
                        log.push(Event::Edited);
                    }
                }
                Op::Reread(p) => {
                    answer(&looks, &mut last, Some(p));
                    s.reread(&phone(p), grid(false)).unwrap();
                    log.push(Event::Looked);
                }
                Op::RereadKeepingEdits(p) => {
                    answer(&looks, &mut last, Some(p));
                    s.reread_keeping_edits(&phone(p), grid(false)).unwrap();
                    log.push(Event::Looked);
                }
                Op::Answer(p) => {
                    answer(&looks, &mut last, Some(p));
                    log.push(Event::Looked);
                }
                Op::Failed => {
                    answer(&looks, &mut last, None);
                    log.push(Event::Looked);
                }
                Op::Compare { phone: p, wide, answered } => {
                    if answered {
                        answer(&looks, &mut last, Some(p));
                    }
                    let got = s.compare_readback(
                        &phone(p),
                        grid(wide),
                        &phone(0),
                        &WriteFacts::default(),
                        &ReadbackPolicy::default(),
                    );
                    let is_last = last.is_some_and(|q| same(q, p));
                    if !is_last {
                        prop_assert_eq!(&got, &Err(DecodeError::NotTheLastLook), "{:?}", log);
                        log.push(Event::Looked);
                        continue;
                    }
                    let v = got.unwrap();
                    match v.held() {
                        Some(h) => {
                            log.push(Event::Proved(proofs.len()));
                            proofs.push((h.clone(), p));
                        }
                        None => log.push(Event::Looked),
                    }
                }
                Op::Apply { proof, own, phone: p } => {
                    if proofs.is_empty() {
                        continue;
                    }
                    let n = proof % proofs.len();
                    let (h, proved) = &proofs[n];
                    let handed = if own { *proved } else { p };
                    let fits = log.last() == Some(&Event::Proved(n)) && same(handed, *proved);
                    let before = (s.layout().clone(), s.base().clone(), s.can_undo());
                    let got = s.readback_after_apply(&phone(handed), grid(false), h);
                    log.push(Event::Looked);
                    if fits {
                        prop_assert!(got.is_ok(), "{:?} after {:?}", got, log);
                        prop_assert_eq!(s.layout().clone(), s.base().clone());
                        prop_assert!(!s.can_undo());
                    } else {
                        prop_assert_eq!(&got, &Err(DecodeError::NotVerified), "{:?}", log);
                        prop_assert_eq!((s.layout().clone(), s.base().clone(), s.can_undo()), before);
                    }
                }
            }
        }
    }
}

/// Whether phones `a` and `b` send the same reply.
fn same(a: usize, b: usize) -> bool {
    PHONES[a % PHONES.len()] == PHONES[b % PHONES.len()]
}

/// The device recorded an answer of the phone: the reply of phone `p`, or, with `None`, an
/// error envelope or a transport error.
fn answer(looks: &Looks, last: &mut Option<usize>, p: Option<usize>) {
    match p {
        Some(p) => looks.saw(&phone(p)),
        None => looks.saw_other(),
    }
    *last = p;
}
