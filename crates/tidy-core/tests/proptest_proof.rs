//! A `TargetHeld` proof is for the last look at the phone. Random runs of reads, compares,
//! applies and edits on one session, checked against a model that knows only the order of the
//! events: an apply takes the reply only when the event just before it is the compare that made
//! its proof, with that same reply. Every look at the phone is an event, whatever came of it.
//! Every change of the draft is one too. Synthetic ids only.

mod common;

use std::sync::Arc;

use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed};
use tidy_core::{
    Container, DecodeError, Grid, Place, RawReply, ReadbackPolicy, Session, TargetHeld, WriteFacts,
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
    Reread(usize),
    RereadKeepingEdits(usize),
    /// A readback compare. `wide` uses a grid the draft was not laid out on: a mismatch.
    Compare {
        phone: usize,
        wide: bool,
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
        5 => (phone.clone(), prop::bool::weighted(0.1)).prop_map(|(phone, wide)| Op::Compare { phone, wide }),
        4 => (0usize..8, prop::bool::weighted(0.8), phone).prop_map(|(proof, own, phone)| Op::Apply { proof, own, phone }),
    ]
}

/// What happened, in order. The model of the session is this list and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// A look at the phone that made the proof with this number.
    Proved(usize),
    /// Any other look at the phone: a read, a compare with no match, an apply.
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
        let (mut s, _) = Session::read(&phone(0), grid(false)).unwrap();
        let mut log: Vec<Event> = Vec::new();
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
                    s.reread(&phone(p), grid(false)).unwrap();
                    log.push(Event::Looked);
                }
                Op::RereadKeepingEdits(p) => {
                    s.reread_keeping_edits(&phone(p), grid(false)).unwrap();
                    log.push(Event::Looked);
                }
                Op::Compare { phone: p, wide } => {
                    let v = s
                        .compare_readback(
                            &phone(p),
                            grid(wide),
                            &phone(0),
                            &WriteFacts::default(),
                            &ReadbackPolicy::default(),
                        )
                        .unwrap();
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
                    let fits = log.last() == Some(&Event::Proved(n))
                        && PHONES[handed % PHONES.len()] == PHONES[*proved % PHONES.len()];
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
