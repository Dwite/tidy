//! Model check of the Restore-offer lifecycle (second review of PR 17), on the fake SpringBoard
//! and tokio's paused clock.
//!
//! Random sequences of steps: an apply (clean, with a SpringBoard side effect that makes it
//! `Changed`, with a readback that never answers, or both), a Restore of any offer the user was ever
//! shown (also a stale one), "keep the phone as it is", recovery, and an edit made on the phone.
//! An apply or a Restore stops as a crash would after any of its effects; a recovery dies after
//! any of its journal lines (later lines are never written, and what it returned is never shown).
//! A step may also change the phone's grid only (review r3 of PR 16): the same icon lists on
//! another column count are another phone state.
//!
//! The oracle uses no engine or offer code. It reads the journal lines raw (the codec only), the
//! sim's own state, and the order in which it started the writes. After every step it checks:
//!
//! 1. an offer is shown only when its journal holds the `changed` line naming the offer's
//!    `seen`, with no decision after it (durable before it is shown);
//! 2. an offer shown once is shown again by every recovery that completes, until its journal
//!    holds a decision line; once no journal is pending, every decision line has a reason the
//!    oracle saw: a keep that returned `Ok` (kept), a Restore of that offer that landed
//!    (restored), or an apply started after the offer's apply that verified (superseded); and
//!    an offer with such a reason holds its decision;
//! 3. a Restore sends only when, right before it, the offer's journal holds it open and the
//!    phone holds the offer's `seen`, content and grid;
//! 4. a Restore never sends after a later apply on the phone verified;
//! 5. a journal holds at most one decision line; recovery never sends; a keep never reads or
//!    sends.
//!
//! At the end the faults are cleared and recovery runs until no journal is pending; then every
//! journal that holds an open offer must be offered (none is lost), and 2 is checked in full.
//!
//! Issue 19 (P2-2): 256 cases of 1 to 9 steps never reached a recovery that stops between a
//! decision line and its end line. The run is now [`CASES`] cases of up to 12 steps, and the
//! failures that 4096 cases found from the seeds 1, 2, 5, 6 and 987654321 run on every
//! `cargo test`, shrunk, as fixed cases ([`the_regression_cases_hold`]).

#![allow(clippy::many_single_char_names)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bytes::Bytes;
use common::{Bench, Dying, SimPhone, edit_move, phone, session};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use tidy_core::{
    ApplyConfig, ContentDigest, Decision, Ended, Grid, Outcome, PhoneRead, RawMetrics, RawReply,
    Record, Udid,
};
use tidy_engine::{ApplyId, Journals, Recovered, Report, RestoreOffer, Stores};
use tidy_sim::{Quirks, SimDevice};

/// The cases of the committed run. `PROPTEST_CASES` overrides it.
const CASES: u32 = 1024;

/// Steps per case: 1 to 12.
const STEPS: std::ops::Range<usize> = 1..13;

fn cfg() -> ApplyConfig {
    ApplyConfig {
        readbacks: 2,
        ..ApplyConfig::default()
    }
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    None,
    /// SpringBoard drops an icon from the last page after the send: the write ends `Changed`.
    SideEffect,
    /// The second readback never answers: the journal stays pending.
    Stall,
    /// Both: the window sees a mismatch, then a read that never answers (review P1-1).
    SideEffectThenStall,
}

#[derive(Clone, Debug)]
enum Step {
    Apply {
        mv: (usize, usize, usize),
        fault: Fault,
        crash: Option<usize>,
    },
    Restore {
        pick: usize,
        fault: Fault,
        crash: Option<usize>,
    },
    Keep {
        pick: usize,
    },
    Recover {
        die_after: Option<usize>,
    },
    Edit,
    /// The phone's grid goes from 4 columns to 5 or back; the icon lists stay.
    Grid,
}

fn arb_fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        2 => Just(Fault::None),
        3 => Just(Fault::SideEffect),
        1 => Just(Fault::Stall),
        1 => Just(Fault::SideEffectThenStall),
    ]
}

fn arb_crash() -> impl Strategy<Value = Option<usize>> {
    prop_oneof![2 => Just(None), 3 => (1usize..=14).prop_map(Some)]
}

fn arb_step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => ((0usize..64, 0usize..6, 0usize..12), arb_fault(), arb_crash())
            .prop_map(|(mv, fault, crash)| Step::Apply { mv, fault, crash }),
        3 => (0usize..8, arb_fault(), arb_crash())
            .prop_map(|(pick, fault, crash)| Step::Restore { pick, fault, crash }),
        1 => (0usize..8).prop_map(|pick| Step::Keep { pick }),
        3 => prop_oneof![2 => Just(None), 1 => (0usize..4).prop_map(Some)]
            .prop_map(|die_after| Step::Recover { die_after }),
        1 => Just(Step::Edit),
        1 => Just(Step::Grid),
    ]
}

/// The last icon of the last page of icons leaves the Home Screen.
fn an_icon_leaves(d: &mut SimDevice) {
    if let Some(page) = d
        .state_mut()
        .pages
        .iter_mut()
        .rev()
        .find(|p| p.slots.len() > 1 && p.slots.iter().all(|s| !s.icon.is_widget()))
    {
        page.slots.pop();
    }
}

/// The phone's grid turns between 4 and 5 columns. Nothing else changes.
fn the_grid_turns(d: &mut SimDevice) {
    let g = d.state().grid;
    let cols = if g.cols() == 4 { 5 } else { 4 };
    d.state_mut().grid =
        tidy_sim::model::Grid::new(cols, g.rows(), g.dock(), g.folder_cols(), g.folder_rows())
            .unwrap();
}

/// Another writer moves an app from the last page of icons to the first page.
fn someone_moves_an_app(d: &mut SimDevice) {
    let st = d.state_mut();
    let Some(from) = st
        .pages
        .iter()
        .rposition(|p| p.slots.len() > 1 && p.slots.iter().all(|s| !s.icon.is_widget()))
    else {
        return;
    };
    let mut slot = st.pages[from].slots.pop().unwrap();
    let first = &mut st.pages[0];
    if first.slots.iter().any(|s| s.icon.is_widget()) {
        st.pages[from].slots.push(slot);
        return;
    }
    slot.cell = first
        .slots
        .iter()
        .map(|s| s.cell)
        .max()
        .map_or(0, |c| c + 1);
    first.slots.push(slot);
}

/// What the oracle knows of one journal, from its raw lines.
#[derive(Debug, Default)]
struct Lines {
    /// No end line yet (an `ending` line does not close the journal).
    pending: bool,
    /// The `changed` line's `seen`, with the intent's state before.
    changed: Option<(ContentDigest, PhoneRead)>,
    decisions: Vec<Decision>,
    end: Option<Ended>,
}

impl Lines {
    fn open(&self) -> Option<(ContentDigest, PhoneRead)> {
        self.changed.filter(|_| self.decisions.is_empty())
    }
}

struct World {
    p: SimPhone,
    b: Bench,
    next: u64,
    /// When each write started, in the oracle's own order.
    order: BTreeMap<ApplyId, u64>,
    /// Each Restore's offer, by the apply that offered it.
    restores: BTreeMap<ApplyId, ApplyId>,
    kept: BTreeSet<ApplyId>,
    /// Offers whose Restore found the phone already restored (no journal says so).
    already: BTreeSet<ApplyId>,
    /// Every offer the user was ever shown: its apply, the state before and `seen`.
    shown: BTreeMap<ApplyId, (ContentDigest, PhoneRead)>,
    /// The offers the user holds, to approve or keep.
    held: Vec<RestoreOffer>,
}

fn fail(why: String) -> TestCaseError {
    TestCaseError::fail(why)
}

impl World {
    fn new() -> Self {
        Self {
            p: phone(Quirks::ios26_6()),
            b: Bench::new(),
            next: 0,
            order: BTreeMap::new(),
            restores: BTreeMap::new(),
            kept: BTreeSet::new(),
            already: BTreeSet::new(),
            shown: BTreeMap::new(),
            held: Vec::new(),
        }
    }

    fn id(&mut self, prefix: &str) -> ApplyId {
        self.next += 1;
        let id = ApplyId::parse(&format!("{prefix}-{:04}", self.next)).unwrap();
        self.order.insert(id.clone(), self.next);
        id
    }

    fn udid(&self) -> Udid {
        self.p.udid()
    }

    /// The phone's state now, content and grid, from the sim's own state: no read is recorded.
    fn phone_now(&self) -> PhoneRead {
        let mut sim = self.p.sim();
        let reply = RawReply::parse(Bytes::from(sim.device_mut().get_icon_state())).unwrap();
        let metrics = RawReply::parse(Bytes::from(sim.device_mut().metrics())).unwrap();
        let grid = Grid::from_metrics(&RawMetrics::new(metrics)).unwrap();
        PhoneRead::of(&reply, &grid)
    }

    /// The lines of `a`'s journal; none when it has no journal (a write that never began one).
    fn lines(&self, a: &ApplyId) -> Lines {
        let Some(bytes) = self.b.store.journal_bytes(&self.udid(), a) else {
            return Lines::default();
        };
        let text = String::from_utf8_lossy(&bytes);
        let decided = text.lines().filter(|l| l.contains(" decided ")).count();
        assert!(decided <= 1, "{a:?}: {decided} decision lines");
        let records = tidy_core::decode_journal(&bytes).unwrap();
        let mut out = Lines::default();
        let before = match records.first() {
            Some(Record::Intent { before, .. }) => *before,
            other => panic!("{a:?}: {other:?}"),
        };
        for r in &records[1..] {
            match r {
                Record::End(e) => out.end = Some(*e),
                Record::Changed { seen } => {
                    out.end = Some(Ended::Changed);
                    out.changed = Some((before, *seen));
                }
                Record::Decided { decision, .. } => out.decisions.push(*decision),
                // The end is fixed, but the journal is not closed yet.
                Record::Ending(_) => {}
                Record::Intent { .. } => panic!("{a:?}: a second intent"),
            }
        }
        out.pending = out.end.is_none();
        out
    }

    fn journals(&self) -> Vec<ApplyId> {
        self.b.store.applies(&self.udid()).unwrap()
    }

    fn any_pending(&self) -> bool {
        self.journals().iter().any(|a| self.lines(a).pending)
    }

    /// Why the offer of `source` may be decided `d`, as the oracle saw it.
    fn reason(&self, source: &ApplyId, d: Decision) -> bool {
        match d {
            Decision::Kept => self.kept.contains(source),
            Decision::Restored => {
                self.already.contains(source)
                    || self
                        .restores
                        .iter()
                        .any(|(r, s)| s == source && self.lines(r).end == Some(Ended::Restored))
            }
            Decision::Superseded => self.later_verified(source),
        }
    }

    /// An apply started after `source` verified.
    fn later_verified(&self, source: &ApplyId) -> bool {
        let at = self.order[source];
        self.journals().iter().any(|a| {
            !self.restores.contains_key(a)
                && self.order.get(a).is_some_and(|n| *n > at)
                && self.lines(a).end == Some(Ended::Verified)
        })
    }

    /// Invariant 1, for an offer the user is shown now; then the user holds it.
    fn shown_now(&mut self, offer: RestoreOffer, from: &str) -> Result<(), TestCaseError> {
        let source = offer.source().clone();
        let lines = self.lines(&source);
        let key = (offer.backup_content(), offer.seen());
        if lines.open() != Some(key) {
            return Err(fail(format!(
                "{from}: shown {key:?} of {source:?}, but its journal holds {lines:?}"
            )));
        }
        if let Some(old) = self.shown.insert(source.clone(), key)
            && old != key
        {
            return Err(fail(format!(
                "{from}: the offer of {source:?} changed from {old:?} to {key:?}"
            )));
        }
        self.held.push(offer);
        Ok(())
    }

    fn report(&mut self, r: &mut Report, from: &str) -> Result<(), TestCaseError> {
        if let Some(offer) = r.take_restore_offer() {
            self.shown_now(offer, from)?;
        }
        Ok(())
    }

    /// Invariant 2 after a recovery that completed: every shown offer that no decision line
    /// closed is offered again, with the same key; a closed one is not.
    fn recovered(&mut self, rec: Vec<Recovered>) -> Result<(), TestCaseError> {
        let offered: BTreeMap<ApplyId, (ContentDigest, PhoneRead)> = rec
            .iter()
            .filter_map(|r| r.offer.as_ref())
            .map(|o| (o.source().clone(), (o.backup_content(), o.seen())))
            .collect();
        for (source, key) in &self.shown {
            let lines = self.lines(source);
            let again = offered.get(source);
            if lines.decisions.is_empty() {
                if again != Some(key) {
                    return Err(fail(format!(
                        "{source:?}: shown {key:?}, no decision, recovery offers {again:?}"
                    )));
                }
            } else if again.is_some() {
                return Err(fail(format!("{source:?}: decided, and offered again")));
            }
        }
        for r in rec {
            if let Some(offer) = r.offer {
                self.shown_now(offer, "recovery")?;
            }
        }
        Ok(())
    }

    /// Invariant 2, second half: once no journal is pending, each decision has a reason.
    fn decisions_have_reasons(&self) -> Result<(), TestCaseError> {
        if self.any_pending() {
            return Ok(());
        }
        for a in self.journals() {
            let lines = self.lines(&a);
            for d in &lines.decisions {
                if !self.reason(&a, *d) {
                    return Err(fail(format!("{a:?} decided {d:?} with no reason")));
                }
            }
            let due = [Decision::Kept, Decision::Restored, Decision::Superseded]
                .into_iter()
                .find(|d| self.reason(&a, *d));
            if let (Some(d), Some(_)) = (due, lines.open()) {
                return Err(fail(format!("{a:?} has a reason ({d:?}) and stays open")));
            }
        }
        Ok(())
    }

    fn faults(&self, fault: Fault) {
        let p = &self.p;
        if matches!(fault, Fault::SideEffect | Fault::SideEffectThenStall) {
            let n = usize::try_from(p.send_calls()).unwrap() + 1;
            p.hooks().after_send.push((n, Box::new(an_icon_leaves)));
        }
        // The look is the next read; the window is the two after it.
        if matches!(fault, Fault::Stall | Fault::SideEffectThenStall) {
            let n = usize::try_from(p.reads()).unwrap() + 3;
            p.hooks().stall_reads.push(n);
        }
    }

    async fn apply(
        &mut self,
        mv: (usize, usize, usize),
        fault: Fault,
        crash: Option<usize>,
    ) -> Result<(), TestCaseError> {
        let mut s = session(&self.p).await;
        if !edit_move(&mut s, mv.0, mv.1, mv.2) {
            return Ok(());
        }
        let id = self.id("a");
        self.faults(fault);
        let mut ids = common::uuids();
        let now = common::now;
        let got = tidy_engine::apply(
            &self.p,
            &self.b.stores(),
            tidy_engine::ApplyRequest {
                id,
                udid: self.udid(),
                approved: tidy_engine::Approval::of(&self.udid(), &s),
                session: &mut s,
                flags: tidy_core::WireFlags::default(),
                policy: tidy_core::ReadbackPolicy::default(),
                helpers: tidy_core::HelperList::default(),
                config: cfg(),
                reply_wait: Duration::from_secs(3),
            },
            tidy_engine::Host {
                page_ids: &mut ids,
                now: &now,
                stop_after: crash,
            },
        )
        .await;
        if let Ok(mut r) = got {
            self.report(&mut r, "apply")?;
        }
        Ok(())
    }

    async fn restore(
        &mut self,
        pick: usize,
        fault: Fault,
        crash: Option<usize>,
    ) -> Result<(), TestCaseError> {
        if self.held.is_empty() {
            return Ok(());
        }
        let offer = self.held.remove(pick % self.held.len());
        let source = offer.source().clone();
        // Invariants 3 and 4: what holds right before the Restore.
        let open = self.lines(&source).open() == Some((offer.backup_content(), offer.seen()));
        let on_seen = self.phone_now() == offer.seen();
        let superseded = self.later_verified(&source);
        let id = self.id("r");
        self.restores.insert(id.clone(), source.clone());
        self.faults(fault);
        let sends = self.p.send_calls();
        let mut ids = common::uuids();
        let now = common::now;
        let got = tidy_engine::restore(
            &self.p,
            &self.b.stores(),
            tidy_engine::RestoreRequest {
                id,
                offer,
                flags: tidy_core::WireFlags::default(),
                policy: tidy_core::ReadbackPolicy::default(),
                helpers: tidy_core::HelperList::default(),
                config: cfg(),
                reply_wait: Duration::from_secs(3),
            },
            tidy_engine::Host {
                page_ids: &mut ids,
                now: &now,
                stop_after: crash,
            },
        )
        .await;
        if self.p.send_calls() > sends && !(open && on_seen && !superseded) {
            return Err(fail(format!(
                "a Restore of {source:?} sent: open {open}, phone on seen {on_seen}, \
                 superseded {superseded}"
            )));
        }
        if let Ok(mut r) = got {
            if r.outcome == Outcome::AlreadyApplied {
                self.already.insert(source);
            }
            self.report(&mut r, "restore")?;
        }
        Ok(())
    }

    fn keep(&mut self, pick: usize) -> Result<(), TestCaseError> {
        if self.held.is_empty() {
            return Ok(());
        }
        let offer = self.held.remove(pick % self.held.len());
        let source = offer.source().clone();
        let open = self.lines(&source).open() == Some((offer.backup_content(), offer.seen()));
        let (reads, sends) = (self.p.reads(), self.p.send_calls());
        let kept = tidy_engine::keep_current(&self.b.stores(), offer);
        if (self.p.reads(), self.p.send_calls()) != (reads, sends) {
            return Err(fail("a keep used the phone".into()));
        }
        match (kept, open) {
            (Ok(()), true) => {
                self.kept.insert(source);
                Ok(())
            }
            (Err(tidy_engine::RecoverError::OfferClosed), false) => Ok(()),
            (got, open) => Err(fail(format!("keep of {source:?}, open {open}: {got:?}"))),
        }
    }

    async fn recover(&mut self, die_after: Option<usize>) -> Result<(), TestCaseError> {
        let sends = self.p.send_calls();
        let rec = match die_after {
            None => Some(
                tidy_engine::recover(&self.p, &self.b.stores(), &self.udid(), &cfg())
                    .await
                    .map_err(|e| fail(format!("{e}")))?,
            ),
            Some(n) => {
                let dying = Dying::new(&self.b.store, n);
                let stores = Stores::new(&self.b.backups, &dying);
                let _lost = tidy_engine::recover(&self.p, &stores, &self.udid(), &cfg()).await;
                None
            }
        };
        if self.p.send_calls() != sends {
            return Err(fail("recovery sent".into()));
        }
        if let Some(rec) = rec {
            self.recovered(rec)?;
        }
        Ok(())
    }

    async fn run(&mut self, step: &Step) -> Result<(), TestCaseError> {
        // A fault belongs to the step that sets it: one a crash left unused never hits a later
        // step (the model's own session read has no deadline).
        *self.p.hooks() = common::Hooks::default();
        match step.clone() {
            Step::Apply { mv, fault, crash } => self.apply(mv, fault, crash).await?,
            Step::Restore { pick, fault, crash } => self.restore(pick, fault, crash).await?,
            Step::Keep { pick } => self.keep(pick)?,
            Step::Recover { die_after } => self.recover(die_after).await?,
            Step::Edit => someone_moves_an_app(self.p.sim().device_mut()),
            Step::Grid => the_grid_turns(self.p.sim().device_mut()),
        }
        self.decisions_have_reasons()
    }

    /// Clear the faults and recover until no journal is pending. Then no open offer is lost,
    /// and every decision has its reason.
    async fn settle(&mut self) -> Result<(), TestCaseError> {
        *self.p.hooks() = common::Hooks::default();
        for _ in 0..4 {
            self.recover(None).await?;
            if !self.any_pending() {
                break;
            }
        }
        if self.any_pending() {
            return Err(fail("a journal stays pending on a healthy phone".into()));
        }
        self.decisions_have_reasons()?;
        let rec = tidy_engine::recover(&self.p, &self.b.stores(), &self.udid(), &cfg())
            .await
            .map_err(|e| fail(format!("{e}")))?;
        let offered: BTreeSet<ApplyId> = rec
            .iter()
            .filter_map(|r| r.offer.as_ref().map(|o| o.source().clone()))
            .collect();
        for a in self.journals() {
            if self.lines(&a).open().is_some() && !offered.contains(&a) {
                return Err(fail(format!(
                    "{a:?} holds an open offer that is not offered"
                )));
            }
        }
        self.recovered(rec)
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

proptest! {
    #![proptest_config(common::env::fixed_config(CASES, 0x0ffe_2017))]

    /// See the module docs.
    #[test]
    fn the_offer_lifecycle_keeps_its_invariants(steps in proptest::collection::vec(arb_step(), STEPS)) {
        check(&steps)?;
    }
}

/// Run `steps`, then settle, checking the invariants after each.
fn check(steps: &[Step]) -> Result<(), TestCaseError> {
    rt().block_on(async {
        let mut w = World::new();
        for (i, step) in steps.iter().enumerate() {
            w.run(step)
                .await
                .map_err(|e| fail(format!("step {i} {step:?}: {e}")))?;
        }
        w.settle().await
    })
}

/// Issue 19 (P2-2): what 4096 cases of up to 12 steps found on the code before the fix, from
/// the seed each line names, shrunk by proptest (987654321: the 817th case the runner draws
/// in [`the_model_reaches_every_decision`]'s way, shrunk by hand). Each is a decision line
/// written for an end that a recovery cut short, and that the next recovery did not reach: a
/// later apply or a Restore stalls, recovery reads its target, writes the decision, and stops
/// before the end line; the phone changes.
#[test]
fn the_regression_cases_hold() {
    use Fault::{None as Clean, SideEffect, SideEffectThenStall, Stall};
    use Step::{Apply, Edit, Recover, Restore};
    let cases: [(u64, Vec<Step>); 5] = [
        (
            1,
            vec![
                Apply {
                    mv: (0, 0, 1),
                    fault: SideEffect,
                    crash: None,
                },
                Apply {
                    mv: (0, 2, 0),
                    fault: Stall,
                    crash: None,
                },
                Recover { die_after: Some(1) },
                Edit,
            ],
        ),
        (
            2,
            vec![
                Apply {
                    mv: (0, 2, 0),
                    fault: SideEffect,
                    crash: None,
                },
                Apply {
                    mv: (0, 2, 0),
                    fault: Clean,
                    crash: Some(7),
                },
                Recover { die_after: Some(1) },
                Edit,
            ],
        ),
        (
            5,
            vec![
                Apply {
                    mv: (2, 0, 0),
                    fault: SideEffect,
                    crash: None,
                },
                Restore {
                    pick: 0,
                    fault: Stall,
                    crash: None,
                },
                Recover { die_after: Some(1) },
                Edit,
            ],
        ),
        (
            6,
            vec![
                Apply {
                    mv: (0, 0, 1),
                    fault: SideEffect,
                    crash: None,
                },
                Recover { die_after: None },
                Restore {
                    pick: 0,
                    fault: Clean,
                    crash: Some(7),
                },
                Recover { die_after: Some(1) },
                Edit,
            ],
        ),
        (
            987_654_321,
            vec![
                Apply {
                    mv: (37, 5, 11),
                    fault: SideEffectThenStall,
                    crash: None,
                },
                Recover { die_after: None },
                Apply {
                    mv: (38, 2, 7),
                    fault: Clean,
                    crash: Some(7),
                },
                Recover { die_after: Some(1) },
                Edit,
            ],
        ),
    ];
    for (seed, steps) in cases {
        if let Err(e) = check(&steps) {
            panic!("seed {seed}: {e}");
        }
    }
}

/// The model reaches the paths it is for: over the fixed cases, offers are shown, restored,
/// kept and superseded, and Restores and recoveries are cut short.
#[test]
fn the_model_reaches_every_decision() {
    let mut runner =
        proptest::test_runner::TestRunner::new(common::env::fixed_config(96, 0x0ffe_2017));
    let mut seen = BTreeSet::new();
    for _ in 0..96 {
        let steps = proptest::collection::vec(arb_step(), STEPS)
            .new_tree(&mut runner)
            .unwrap()
            .current();
        rt().block_on(async {
            let mut w = World::new();
            for step in &steps {
                w.run(step).await.unwrap();
            }
            w.settle().await.unwrap();
            for a in w.journals() {
                for d in w.lines(&a).decisions {
                    seen.insert(format!("{d:?}"));
                }
            }
            if !w.shown.is_empty() {
                seen.insert("shown".to_owned());
            }
        });
    }
    for want in ["shown", "Restored", "Kept", "Superseded"] {
        assert!(seen.contains(want), "never {want}: {seen:?}");
    }
}
