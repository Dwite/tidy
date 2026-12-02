//! Model check of the editor against the Demo phone (review r3 of PR 16): random sequences of
//! a person's steps and of changes on the phone, through the real window, engine thread and
//! journals. Steps: a grid-only change, two icons swapped, an edit, Apply (with or without a
//! change right after the send, a change after a later read of its window, a failed read after
//! the send), Restore (the same options), Keep, Check Phone (with or without a failed read), and
//! closing the sheet.
//!
//! The phone changes between steps, or by a change scripted inside a step after its send or
//! after one of its reads. A scripted change or failure belongs to its step: what did not run is
//! forgotten before the next one. So the phone never changes between the look of a write and its
//! send: no client sees such a change, the phone has no compare-and-set, and no check can catch
//! it (the engine checks right before the send that no answer came since the look). After every
//! step the oracle checks, from the phone's own log of sends and states (no app or engine code):
//!
//! 1. every send went over the exact state the person was shown when they clicked: the editor's
//!    latest read for Apply, the sheet's `shows` for Restore, content and grid. A step that is
//!    not Apply or Restore sends nothing.
//! 2. the sheet never says a write landed or a Restore restored (title, detail or verdict) when
//!    the editor's latest successful read differs from the state the last send left.
//! 3. an edit in the draft survives a step that sent nothing, or the sheet names lost edits.
//! 4. while a journal of the phone has no end, no review opens and the sheet offers neither
//!    Keep nor Restore: Check Phone first.
//!
//! Odd seeds run on the iOS 27.2 profile (it adjusts a write, so a check by exact content never
//! verifies it); even seeds on a phone that keeps a write exactly, so a check can verify.
//!
//! `TIDY_MODEL_CASES` sets the number of sequences (default 100); `TIDY_MODEL_SEED` the first
//! seed (default 1). Each sequence is 8 steps.

mod common;

use std::collections::BTreeMap;

use common::{Ui, page_of, reverse_first_page, set_columns, swap_first_two};
use tidy_app::sheet::{Sheet, Verdict};
use tidy_core::{ItemId, PhoneRead};

/// xorshift64*: a fixed, dependency-free stream per seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Grid,
    Swap,
    Edit,
    /// `hurt`: a change right after the send. `later`: two icons swap after this read after
    /// the send. `fail`: this read after the send fails.
    Apply {
        hurt: bool,
        later: Option<usize>,
        fail: Option<usize>,
    },
    Restore {
        later: Option<usize>,
        fail: Option<usize>,
    },
    Keep,
    /// `fail`: this read of the check fails (recovery's first, then the check's own).
    /// `later`: the phone changes after this read of the check, its grid (`true`) or two icons.
    Check {
        fail: Option<usize>,
        later: Option<(usize, bool)>,
    },
    Close,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::Swap => "swap",
            Self::Edit => "edit",
            Self::Apply { .. } => "apply",
            Self::Restore { .. } => "restore",
            Self::Keep => "keep",
            Self::Check { .. } => "check",
            Self::Close => "close",
        }
    }
}

fn step(r: &mut Rng) -> Step {
    // One time in `odds`, a read from 1 to 3.
    let some = |r: &mut Rng, odds: u64| {
        (r.below(odds) == 0).then(|| 1 + usize::try_from(r.below(3)).unwrap())
    };
    match r.below(22) {
        0..=2 => Step::Grid,
        3..=4 => Step::Swap,
        5..=6 => Step::Edit,
        7..=10 => Step::Apply {
            hurt: r.below(2) == 0,
            later: some(r, 2),
            fail: some(r, 2),
        },
        11..=14 => Step::Restore {
            later: some(r, 2),
            fail: some(r, 2),
        },
        15..=16 => Step::Keep,
        17..=20 => Step::Check {
            fail: some(r, 3),
            later: some(r, 2).map(|k| (k, r.below(2) == 0)),
        },
        _ => Step::Close,
    }
}

/// What the oracle tracks across steps.
#[derive(Default)]
struct Oracle {
    /// The item the last edit moved to Page 3, while the draft should hold it there.
    edit: Option<ItemId>,
    /// Steps run, by kind, and what they led to.
    counts: BTreeMap<String, usize>,
}

impl Oracle {
    fn count(&mut self, what: &str) {
        *self.counts.entry(what.to_owned()).or_default() += 1;
    }
}

fn sheet_done(ui: &Ui) -> bool {
    matches!(ui.rt.state.sheet(), Sheet::Done(_))
}

fn close(ui: &mut Ui) {
    if matches!(ui.rt.state.sheet(), Sheet::Done(_) | Sheet::Review(_)) {
        ui.edit(tidy_app::state::Tidy::close_sheet);
    }
}

/// Wait for a write or a check the step started; `false` when it started nothing.
fn finish(ui: &mut Ui, what: &str) -> bool {
    ui.frames(3);
    if !matches!(ui.rt.state.sheet(), Sheet::Working(_)) {
        return false;
    }
    ui.wait(what, |s| !matches!(s.sheet(), Sheet::Working(_)));
    true
}

/// Apply, when the gate lets a review open and the review finds no problem.
fn apply_step(
    ui: &mut Ui,
    o: &mut Oracle,
    hurt: bool,
    later: Option<usize>,
    fail: Option<usize>,
) -> Option<PhoneRead> {
    close(ui);
    if !ui.rt.state.can_review() {
        ui.edit(tidy_app::state::Tidy::review);
        assert!(
            !matches!(ui.rt.state.sheet(), Sheet::Review(_)),
            "a review opened while the gate is closed"
        );
        o.count("apply gated");
        return None;
    }
    if ui.rt.state.lines().is_empty() {
        ui.edit(|t| common::move_many(t, 1));
    }
    ui.edit(tidy_app::state::Tidy::review);
    let Sheet::Review(r) = ui.rt.state.sheet() else {
        return None;
    };
    if !r.problems.is_empty() {
        o.count("apply refused by review");
        close(ui);
        return None;
    }
    let shown = ui.rt.state.observed();
    if hurt {
        ui.phone.interfere_after_send(reverse_first_page);
    }
    if let Some(k) = later {
        ui.phone.interfere_after_send_reads(k, swap_first_two);
    }
    if let Some(n) = fail {
        ui.phone.fail_read_after_send(n);
    }
    ui.edit(tidy_app::state::Tidy::apply);
    finish(ui, "the apply ends");
    shown
}

/// Run one step. Returns the state the person was shown when they asked for a send, if any.
fn run(ui: &mut Ui, o: &mut Oracle, s: Step) -> Option<PhoneRead> {
    ui.phone.forget_script();
    match s {
        Step::Grid => {
            let cols = if ui.phone.observe().grid == grid_of(ui, 4) {
                5
            } else {
                4
            };
            ui.phone.edit(|d| set_columns(d, cols));
            None
        }
        Step::Swap => {
            ui.phone.edit(swap_first_two);
            None
        }
        Step::Edit => {
            close(ui);
            if !matches!(ui.rt.state.sheet(), Sheet::Closed)
                || ui.rt.state.draft().pages().len() < 3
            {
                return None;
            }
            let before = ui.rt.state.draft().pages()[0]
                .tiles()
                .iter()
                .find_map(|t| match t {
                    tidy_core::Tile::Icon(i) => Some(i.id().clone()),
                    _ => None,
                });
            ui.edit(|t| common::move_many(t, 1));
            if let Some(item) = before.filter(|i| page_of(&ui.rt.state, i) == Some(2)) {
                o.edit = Some(item);
                o.count("edit made");
            }
            None
        }
        Step::Apply { hurt, later, fail } => apply_step(ui, o, hurt, later, fail),
        Step::Restore { later, fail } => {
            if !sheet_done(ui) {
                close(ui);
                ui.edit(tidy_app::state::Tidy::show_restore);
            }
            let shown = match ui.rt.state.sheet() {
                Sheet::Done(f) if ui.has("restore") => f.shows,
                _ => None,
            };
            if let Some(k) = later {
                ui.phone.interfere_after_send_reads(k, swap_first_two);
            }
            if let Some(n) = fail {
                ui.phone.fail_read_after_send(n);
            }
            // Also when no Restore button shows: the app must refuse by itself.
            ui.edit(tidy_app::state::Tidy::restore);
            if finish(ui, "the restore ends") {
                o.count("restore ran");
            }
            shown
        }
        Step::Keep => {
            if !sheet_done(ui) {
                close(ui);
                ui.edit(tidy_app::state::Tidy::show_restore);
            }
            ui.edit(tidy_app::state::Tidy::keep);
            ui.frames(30);
            None
        }
        Step::Check { fail, later } => {
            close(ui);
            if let Some(n) = fail {
                ui.phone.fail_read(n);
            }
            match later {
                Some((k, true)) => {
                    let cols = if ui.phone.observe().grid == grid_of(ui, 4) {
                        5
                    } else {
                        4
                    };
                    ui.phone
                        .interfere_after_reads(k, move |d| set_columns(d, cols));
                }
                Some((k, false)) => ui.phone.interfere_after_reads(k, swap_first_two),
                None => {}
            }
            ui.edit(tidy_app::state::Tidy::check_phone);
            if finish(ui, "the check ends") {
                o.count("check ran");
            }
            None
        }
        Step::Close => {
            close(ui);
            None
        }
    }
}

/// The grid digest of the Demo's grid at `cols` columns.
fn grid_of(ui: &Ui, cols: u8) -> tidy_core::GridDigest {
    let phone = tidy_app::demo::DemoPhone::new();
    phone.edit(|d| set_columns(d, cols));
    let _ = ui;
    phone.observe().grid
}

fn claims_done(ui: &Ui) -> Option<String> {
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        return None;
    };
    let words = format!("{} {}", f.title, f.detail).to_lowercase();
    (matches!(f.verdict, Verdict::Verified | Verdict::Restored)
        || words.contains("landed")
        || words.contains("restored"))
    .then_some(words)
}

/// Whether a journal of the phone has an intent and no end, from its raw lines.
fn any_pending(ui: &Ui) -> bool {
    use tidy_core::Device as _;
    use tidy_engine::Journals as _;
    let udid = ui.phone.info().udid.clone();
    ui.store.applies(&udid).unwrap_or_default().iter().any(|a| {
        ui.store
            .journal_bytes(&udid, a)
            .and_then(|b| tidy_core::decode_journal(&b).ok())
            .is_none_or(|r| tidy_core::pending(&r).is_some())
    })
}

/// Whether the editor's latest read holds `item` on Page 3: the phone has the edit.
fn in_base(ui: &Ui, item: &ItemId) -> bool {
    ui.rt
        .state
        .base()
        .pages()
        .get(2)
        .is_some_and(|p| p.tiles().iter().any(|t| &t.id() == item))
}

fn lost_named(ui: &Ui) -> bool {
    matches!(ui.rt.state.sheet(), Sheet::Done(f) if !f.lost.is_empty())
}

fn case(seed: u64, o: &mut Oracle) {
    let mut r = Rng::new(seed);
    let mut ui = if seed.is_multiple_of(2) {
        Ui::on(common::exact_phone(), false)
    } else {
        Ui::new()
    };
    o.edit = None;
    let mut trail = Vec::new();
    for _ in 0..8 {
        let s = step(&mut r);
        trail.push(s);
        let sends = ui.phone.sent().len();
        let shown = run(&mut ui, o, s);
        let sent = ui.phone.sent();
        let new = &sent[sends..];
        o.count(s.name());

        // 1. A send goes only over the state the person was shown.
        match s {
            Step::Apply { .. } | Step::Restore { .. } => {
                for rec in new {
                    assert_eq!(
                        Some(rec.over),
                        shown,
                        "seed {seed}, {trail:?}: a send over a state nobody was shown"
                    );
                }
            }
            _ => assert!(new.is_empty(), "seed {seed}, {trail:?}: {} sent", s.name()),
        }
        if !new.is_empty() {
            o.count("sent");
        } else if matches!(s, Step::Apply { .. } | Step::Restore { .. }) && shown.is_some() {
            o.count("asked, nothing sent");
        }

        // 2. No claim of a landed write or a restored backup the latest read contradicts.
        if let Some(words) = claims_done(&ui) {
            o.count("claim");
            let left = sent.last().map(|rec| rec.left);
            let latest = ui.rt.state.observed();
            assert!(
                latest.is_some() && latest == left,
                "seed {seed}, {trail:?}: the sheet says \"{words}\" but the latest read \
                 {latest:?} is not the state the send left {left:?}"
            );
        }
        if matches!(ui.rt.state.sheet(), Sheet::Done(f) if f.verdict == Verdict::MovedOn) {
            o.count("moved on");
        }
        if matches!(ui.rt.state.sheet(), Sheet::Done(f) if f.verdict == Verdict::NeedsAttention) {
            o.count("needs attention");
        }

        // 4. An open journal closes the gate and the offer's choices.
        if any_pending(&ui) {
            o.count("journal open");
            assert!(
                !ui.rt.state.can_review() && !ui.has("keep-current") && !ui.has("restore"),
                "seed {seed}, {trail:?}: a journal is open, yet the person may decide"
            );
        }

        // 3. An edit survives a step that sent nothing, or the sheet names what it lost. Once
        // the phone holds it (a write sent it), it is no draft edit any more.
        if let Some(item) = o.edit.clone()
            && in_base(&ui, &item)
        {
            o.edit = None;
            o.count("edit on the phone");
        }
        if let Some(item) = o.edit.clone() {
            let held = page_of(&ui.rt.state, &item) == Some(2);
            if !held {
                assert!(
                    !new.is_empty() || lost_named(&ui),
                    "seed {seed}, {trail:?}: an edit left the draft with no send and no word"
                );
                o.count("edit lost, named or sent");
                o.edit = None;
            } else if new.is_empty() && matches!(s, Step::Apply { .. } | Step::Restore { .. }) {
                o.count("edit kept over a refusal");
            }
        }
    }
}

#[test]
fn every_send_and_every_claim_is_bound_to_what_the_person_saw() {
    let cases: u64 = std::env::var("TIDY_MODEL_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let first: u64 = std::env::var("TIDY_MODEL_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let mut o = Oracle::default();
    for seed in first..first + cases {
        case(seed, &mut o);
    }
    eprintln!("model: seeds {first}..{}, {:?}", first + cases, o.counts);
    for want in [
        "sent",
        "claim",
        "restore ran",
        "check ran",
        "needs attention",
    ] {
        assert!(o.counts.contains_key(want), "never {want}: {:?}", o.counts);
    }
}
