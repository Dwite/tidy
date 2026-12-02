//! The offer lifecycle (`tidy_core::offer`), exhaustively: every sequence of up to five events
//! on an apply's journal and on a Restore's journal, against an oracle written from the rules
//! (no offer code). After each event that writes a line, the journal is encoded, decoded and
//! folded again, as a restart would: the state must be the same.

use tidy_core::offer::{OfferEvent, OfferKey, OfferSource, OfferState, Refusal, next};
use tidy_core::{
    ApplyConfig, ApplyId, BackupId, ContentDigest, Decision, Ended, GridDigest, PhoneRead, Record,
    WriteKind, decode_journal,
};

fn d(n: u8) -> ContentDigest {
    ContentDigest::from_hex(&format!("{n:02x}").repeat(32)).unwrap()
}

fn g(n: u8) -> GridDigest {
    GridDigest::from_hex(&format!("{n:02x}").repeat(32)).unwrap()
}

const BEFORE: u8 = 1;
/// The grid of the intents.
const GRID: u8 = 5;
/// The phone states an offer may show: two contents on the intent's grid, and the first content
/// on another grid (review r3 of PR 16: a grid-only change is another state).
const SEEN: [(u8, u8); 3] = [(7, GRID), (8, GRID), (7, 6)];

fn read((content, grid): (u8, u8)) -> PhoneRead {
    PhoneRead {
        content: d(content),
        grid: g(grid),
    }
}

fn key(seen: (u8, u8)) -> OfferKey {
    OfferKey {
        before: d(BEFORE),
        seen: read(seen),
    }
}

fn intent(kind: WriteKind) -> Record {
    Record::Intent {
        kind,
        source: (kind == WriteKind::Restore).then(|| OfferSource {
            apply: ApplyId::parse("a-1").unwrap(),
            key: key(SEEN[0]),
        }),
        backup: BackupId::parse("b").unwrap(),
        payload: [3; 32],
        // A Restore's intent: its `before` is the state the offer showed, its target the backup.
        before: d(if kind == WriteKind::Apply {
            BEFORE
        } else {
            SEEN[0].0
        }),
        target: d(if kind == WriteKind::Apply { 2 } else { BEFORE }),
        grid: g(GRID),
        pins_only: false,
        limits: Vec::new(),
        settle: ApplyConfig::default().settle_policy(),
    }
}

fn events() -> Vec<OfferEvent> {
    let mut out = Vec::new();
    for ended in [
        Ended::Verified,
        Ended::Restored,
        Ended::Changed,
        Ended::Failed,
    ] {
        for seen in [None].into_iter().chain(SEEN.map(|s| Some(read(s)))) {
            out.push(OfferEvent::End { ended, seen });
        }
    }
    for s in SEEN {
        let key = key(s);
        for phone in [None].into_iter().chain(SEEN.map(|s| Some(read(s)))) {
            out.push(OfferEvent::Restore { key, phone });
        }
        out.push(OfferEvent::Restored { key });
        out.push(OfferEvent::Keep { key });
    }
    out.push(OfferEvent::LaterVerified);
    out
}

/// The rules, as the oracle reads them.
#[derive(Clone, Debug, Default)]
struct Oracle {
    restore: bool,
    ended: bool,
    /// The end an `ending` line fixed: an apply's `verified`, a Restore's `restored`.
    closing: Option<Ended>,
    /// An apply's `changed` end: the `seen` it names.
    offer: Option<PhoneRead>,
    decision: Option<Decision>,
}

impl Oracle {
    fn open(&self) -> Option<OfferKey> {
        self.offer
            .filter(|_| self.decision.is_none())
            .map(|seen| OfferKey {
                before: d(BEFORE),
                seen,
            })
    }

    /// Whether the event is accepted, and the decision it writes.
    fn expect(&self, e: OfferEvent) -> (bool, Option<Decision>) {
        match e {
            OfferEvent::End { ended, seen } => {
                let ok = match self.closing {
                    Some(fixed) => ended == fixed,
                    None => {
                        !self.ended && (self.restore || ended != Ended::Changed || seen.is_some())
                    }
                };
                (ok, None)
            }
            OfferEvent::Restore { key, phone } => (
                self.open() == Some(key) && phone.is_none_or(|p| p == key.seen),
                None,
            ),
            OfferEvent::Restored { key } => (
                true,
                (self.open() == Some(key)).then_some(Decision::Restored),
            ),
            OfferEvent::Keep { key } => {
                let ok = self.open() == Some(key);
                (ok, ok.then_some(Decision::Kept))
            }
            OfferEvent::LaterVerified => (true, self.open().map(|_| Decision::Superseded)),
        }
    }

    /// An end that closes offers elsewhere: an apply's `verified`, a Restore's `restored`.
    fn causes(&self, ended: Ended) -> bool {
        ended
            == if self.restore {
                Ended::Restored
            } else {
                Ended::Verified
            }
    }

    /// The line an accepted end writes, and whether it carries the events for other journals.
    fn end_line(&self, ended: Ended, seen: Option<PhoneRead>) -> (Record, bool) {
        match (self.closing, seen) {
            (None, _) if self.causes(ended) => (Record::Ending(ended), false),
            (Some(_), _) => (Record::End(ended), true),
            (None, Some(seen)) if !self.restore && ended == Ended::Changed => {
                (Record::Changed { seen }, false)
            }
            (None, _) => (Record::End(ended), false),
        }
    }

    fn apply(&mut self, e: OfferEvent, decision: Option<Decision>) {
        if let OfferEvent::End { ended, seen } = e {
            if self.closing.is_none() && self.causes(ended) {
                self.closing = Some(ended);
                return;
            }
            self.closing = None;
            self.ended = true;
            if !self.restore && ended == Ended::Changed {
                self.offer = seen;
            }
        }
        if decision.is_some() {
            self.decision = decision;
        }
    }
}

fn walk(
    all: &[OfferEvent],
    lines: &mut Vec<Record>,
    state: &OfferState,
    oracle: &Oracle,
    depth: usize,
    count: &mut usize,
) {
    *count += 1;
    if depth == 0 {
        return;
    }
    for &e in all {
        let got = next(state, e);
        let (ok, decision) = oracle.expect(e);
        assert_eq!(got.is_ok(), ok, "{lines:?} + {e:?}: {got:?}");
        if let (OfferEvent::Restore { key, phone }, Err(r)) = (e, &got) {
            let drift = oracle.open() == Some(key) && phone.is_some_and(|p| p != key.seen);
            assert_eq!(*r == Refusal::Drift, drift, "{lines:?} + {e:?}");
        }
        let Ok(n) = got else {
            continue;
        };
        let written =
            matches!(n.record, Some(Record::Decided { decision: d, .. }) if Some(d) == decision);
        assert_eq!(
            written,
            decision.is_some(),
            "{lines:?} + {e:?}: {:?}",
            n.record
        );
        // An end that closes offers elsewhere fixes itself first (`ending`), and sends what it
        // causes only with its end line (issue 19).
        if let OfferEvent::End { ended, seen } = e {
            let (line, cause) = oracle.end_line(ended, seen);
            assert_eq!(n.record.as_ref(), Some(&line), "{lines:?} + {e:?}");
            assert_eq!(n.cause.is_some(), cause, "{lines:?} + {e:?}: {:?}", n.cause);
        } else {
            assert_eq!(n.cause, None, "{lines:?} + {e:?}");
        }
        let mut oracle = oracle.clone();
        oracle.apply(e, decision);
        assert_eq!(
            n.state.open().map(|o| o.key),
            oracle.open(),
            "{lines:?} + {e:?}"
        );
        let added = n.record.is_some();
        lines.extend(n.record.clone());
        // A restart: the state from the durable lines is the state the transition gave.
        let text: String = lines.iter().map(Record::encode).collect();
        let decoded = decode_journal(text.as_bytes()).expect("the lines decode");
        assert_eq!(&decoded, lines);
        assert_eq!(OfferState::of(&decoded), n.state, "{lines:?}");
        let decisions = decoded
            .iter()
            .filter(|r| matches!(r, Record::Decided { .. }))
            .count();
        assert!(decisions <= 1, "{lines:?}");
        walk(all, lines, &n.state, &oracle, depth - 1, count);
        if added {
            lines.pop();
        }
    }
}

#[test]
fn every_event_sequence_keeps_the_rules() {
    let all = events();
    let mut total = 0;
    for kind in [WriteKind::Apply, WriteKind::Restore] {
        let mut lines = vec![intent(kind)];
        let state = OfferState::of(&lines);
        let oracle = Oracle {
            restore: kind == WriteKind::Restore,
            ..Oracle::default()
        };
        let mut count = 0;
        walk(&all, &mut lines, &state, &oracle, 5, &mut count);
        total += count;
    }
    // Every accepted path of up to 5 events from either intent is walked.
    assert!(total > 10_000, "{total}");
}

/// Issue 19 (P2-3): a Restore's journal names the offer it restores by the key its intent
/// copied from the source journal, never by its own target. A Restore whose target is not the
/// backup's content (the target tree leaves out what a write cannot keep) still closes that
/// offer when it lands.
#[test]
fn a_landed_restore_closes_the_offer_it_copied_whatever_its_target() {
    let mut source = vec![intent(WriteKind::Apply)];
    let changed = OfferEvent::End {
        ended: Ended::Changed,
        seen: Some(read(SEEN[0])),
    };
    source.extend(next(&OfferState::of(&source), changed).unwrap().record);
    let open = OfferState::of(&source).open().expect("an open offer").key;
    let mut restore = intent(WriteKind::Restore);
    if let Record::Intent { source, target, .. } = &mut restore {
        *source = Some(OfferSource {
            apply: ApplyId::parse("a-1").unwrap(),
            key: open,
        });
        *target = d(9);
    }
    assert_ne!(d(9), open.before, "the target is not the backup's content");
    let restored = OfferEvent::End {
        ended: Ended::Restored,
        seen: None,
    };
    let fixed = next(&OfferState::of(&[restore]), restored).unwrap();
    let landed = next(&fixed.state, restored).unwrap();
    let Some(tidy_core::Cause::Decide { key, .. }) = landed.cause else {
        panic!("a landed Restore closes its offer: {landed:?}");
    };
    assert_eq!(key, open);
    let decided = next(&OfferState::of(&source), OfferEvent::Restored { key }).unwrap();
    assert_eq!(decided.state, OfferState::Decided(Decision::Restored));
}
