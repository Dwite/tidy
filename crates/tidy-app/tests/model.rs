//! Model check of the editor against the Demo phone (review r3 of PR 16): random sequences of
//! a person's steps and of changes on the phone, through the real window, engine thread and
//! journals. Steps: a grid-only change, two icons swapped, a page hidden or shown, the stack
//! moved between cells, an edit, Apply (with or without a change right after the send, a change
//! after a later read of its window, a failed read after the send), Restore (the same options),
//! Keep, Check Phone (with or without a failed read, a change after one of its reads, or the
//! newest verified journal cut back to `ending verified` and the phone changed first), closing
//! the sheet, a press on Apply or Restore before its sheet has shown (review r6: Return in the
//! frame the sheet opens, Return and clicks while it fades in), and two edits made one at a time
//! before a re-read (a Restore the engine refuses, or Check Phone). A hidden page and a cell are
//! parts a read does not show.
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
//! 4. while a journal of the phone has no end (pending, or closing: `ending` with no `end`), no
//!    review opens and the sheet offers neither Keep nor Restore: Check Phone first.
//! 5. every part of the phone a send changed (the sim's whole state, `SendRecord::changed`) is
//!    one a read shows or one the sheet named before the click, on a line that shows whole in
//!    the window next to the button; a claim names every part a read does not show, on lines
//!    the sheet draws.
//! 6. a check that ends a journal `verified`, `restored` or `not-applied` shows that result.
//! 7. two edits made one at a time stay two undo steps over a re-read that names no lost edit:
//!    one Undo takes back the second only, a second Undo the first.
//!
//! Each sequence starts with one of five fixed prefixes (review r4, r6), then random steps: a grid
//! change between recovery's last read and the check's own read; a Restore over an open offer
//! with a change before its first readback and a failed second one; a hidden page and a moved
//! stack before a Restore; a verified apply stopped at `ending verified`, a change, then Check
//! Phone; an offer, a press before the review shows, then two edits and a refused Restore.
//!
//! Every sequence runs in the smallest window the app allows. Odd seeds run on the iOS 27.2
//! profile (it adjusts a write, so a check by exact content never verifies it); even seeds on a
//! phone that keeps a write exactly, so a check can verify.
//!
//! `TIDY_MODEL_CASES` sets the number of sequences (default 100); `TIDY_MODEL_SEED` the first
//! seed (default 1). Each sequence is its prefix and 8 random steps.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{Ui, page_of, reverse_first_page, set_columns, swap_first_two};
use tidy_app::sheet::{Job, Sheet, Verdict, also_text};
use tidy_app::view::MIN_WINDOW;
use tidy_core::{Ended, ItemId, PhoneRead, Record, Written};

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
    /// Page 2 is hidden, or shown again: a read does not show it.
    Hide,
    /// The stack moves from its first cell to cell 4, or back: a read does not show it.
    Cell,
    Edit,
    /// Every icon of page 1 moved to its front, in turn: a long change list, so the review and
    /// an offer after it scroll in the smallest window.
    EditMany,
    /// `hurt`: a change right after the send. `later`: two icons swap after this read after
    /// the send. `fail`: this read after the send fails.
    Apply {
        hurt: bool,
        later: Option<usize>,
        fail: Option<usize>,
    },
    Restore {
        hurt: bool,
        later: Option<usize>,
        fail: Option<usize>,
    },
    Keep,
    /// `fail`: this read of the check fails (recovery's first, then the check's own).
    /// `later`: the phone changes after this read of the check, its grid (`true`) or two icons.
    /// `ending`: first the newest journal that ended `verified` is cut back to its intent and
    /// `ending verified` (an apply stopped there), and two icons swap.
    Check {
        fail: Option<usize>,
        later: Option<(usize, bool)>,
        ending: bool,
    },
    Close,
    /// Open the review (or the offer when no review may open) and press its send before the
    /// sheet has shown: Return in the frame it opens, Return and a click while it fades in.
    Early,
    /// Two dock icons to page 3, one edit each; the phone's page 1 changes; then a Restore the
    /// engine refuses (an offer is open) or Check Phone.
    Steps,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::Swap => "swap",
            Self::Hide => "hide",
            Self::Cell => "cell",
            Self::Edit => "edit",
            Self::EditMany => "edit many",
            Self::Apply { .. } => "apply",
            Self::Restore { .. } => "restore",
            Self::Keep => "keep",
            Self::Check { .. } => "check",
            Self::Close => "close",
            Self::Early => "early press",
            Self::Steps => "steps",
        }
    }
}

fn step(r: &mut Rng) -> Step {
    // One time in `odds`, a read from 1 to 3.
    let some = |r: &mut Rng, odds: u64| {
        (r.below(odds) == 0).then(|| 1 + usize::try_from(r.below(3)).unwrap())
    };
    match r.below(27) {
        0..=2 => Step::Grid,
        3..=4 => Step::Swap,
        5 => Step::Hide,
        6 => Step::Cell,
        7 => Step::Edit,
        8 => Step::EditMany,
        9..=12 => Step::Apply {
            hurt: r.below(2) == 0,
            later: some(r, 2),
            fail: some(r, 2),
        },
        13..=16 => Step::Restore {
            hurt: r.below(3) == 0,
            later: some(r, 2),
            fail: some(r, 2),
        },
        17..=18 => Step::Keep,
        19..=23 => Step::Check {
            fail: some(r, 3),
            later: some(r, 2).map(|k| (k, r.below(2) == 0)),
            ending: r.below(4) == 0,
        },
        25 => Step::Early,
        26 => Step::Steps,
        _ => Step::Close,
    }
}

const PLAIN: Step = Step::Apply {
    hurt: false,
    later: None,
    fail: None,
};
const HURT: Step = Step::Apply {
    hurt: true,
    later: None,
    fail: None,
};

/// The fixed starts of a sequence (review r4), each a case the random part found rarely.
const PREFIXES: [&[Step]; 5] = [
    // A write left open by a failed read; Check Phone's recovery reads, then the grid changes
    // before the check's own read.
    &[
        Step::Edit,
        Step::Apply {
            hurt: false,
            later: None,
            fail: Some(1),
        },
        Step::Check {
            fail: None,
            later: Some((2, true)),
            ending: false,
        },
    ],
    // An open offer; the Restore meets a change before its first readback and a failed second.
    &[
        HURT,
        Step::Restore {
            hurt: true,
            later: None,
            fail: Some(2),
        },
    ],
    // An open offer; the phone hides a page and moves the stack; Restore.
    &[
        HURT,
        Step::Hide,
        Step::Cell,
        Step::Restore {
            hurt: false,
            later: None,
            fail: None,
        },
    ],
    // A verified apply stopped at `ending verified`, a change on the phone, Check Phone.
    &[
        Step::Edit,
        PLAIN,
        Step::Check {
            fail: None,
            later: None,
            ending: true,
        },
    ],
    // An open offer, Not Now; a press before the review shows; two edits and a refused Restore.
    &[HURT, Step::Close, Step::Early, Step::Steps],
];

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

/// What the person was shown when they asked for a send: the phone state, and the parts no
/// read shows that the sheet named.
type Shown = Option<(PhoneRead, BTreeSet<Written>)>;

/// The parts no read shows that the sheet names for a send of `job` on a line that shows whole
/// in the window: the person can read it before the click.
fn named_on_screen(ui: &mut Ui, parts: &[Written], job: Job) -> BTreeSet<Written> {
    ui.frames(30);
    parts
        .iter()
        .filter(|w| !w.read_shows())
        .enumerate()
        .filter(|(i, w)| {
            let key = format!("unchecked-{i}");
            ui.fully_visible(&key)
                && ui.element(&key).and_then(|e| e.label).as_deref() == also_text(**w, job)
        })
        .map(|(_, w)| *w)
        .collect()
}

/// Move each icon of the draft's page 1 to its front, one edit each.
fn reverse_first_page_in_draft(t: &mut tidy_app::state::Tidy) {
    let Some(page) = t.draft().pages().first() else {
        return;
    };
    let key = page.key();
    let icons: Vec<ItemId> = page
        .tiles()
        .iter()
        .filter_map(|x| match x {
            tidy_core::Tile::Icon(i) => Some(i.id().clone()),
            _ => None,
        })
        .collect();
    for item in icons {
        t.edit(|s| {
            let _ = s.move_item(
                &item,
                tidy_core::Place {
                    container: tidy_core::Container::Page(key),
                    index: 0,
                },
            );
        });
    }
}

/// Apply, when the gate lets a review open and the review finds no problem.
fn apply_step(
    ui: &mut Ui,
    o: &mut Oracle,
    hurt: bool,
    later: Option<usize>,
    fail: Option<usize>,
) -> Shown {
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
    let parts = r.unchecked.clone();
    let named = named_on_screen(ui, &parts, Job::Apply);
    let shown = ui.rt.state.observed().map(|s| (s, named));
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

/// The page the lone widget stack is on, if the phone has it.
fn stack_page(d: &tidy_sim::SimDevice) -> Option<usize> {
    d.state().pages.iter().position(|p| {
        p.slots.len() == 1
            && matches!(&p.slots[0].icon.kind, tidy_sim::model::IconKind::Widget(w) if w.stack)
    })
}

/// The newest journal of the phone, by its number.
fn newest_journal(ui: &Ui) -> Option<tidy_engine::ApplyId> {
    use tidy_core::Device as _;
    use tidy_engine::Journals as _;
    let udid = ui.phone.info().udid.clone();
    ui.store.applies(&udid).ok()?.into_iter().max_by_key(|a| {
        a.as_str()
            .trim_start_matches("apply-")
            .parse::<u64>()
            .unwrap_or(0)
    })
}

/// Cut the newest journal back to its intent and `ending verified` when it ended `verified`:
/// an apply stopped after it fixed its end. `true` when it did.
fn stop_at_ending(ui: &Ui) -> bool {
    use tidy_core::Device as _;
    use tidy_engine::Journals as _;
    let udid = ui.phone.info().udid.clone();
    let Some(id) = newest_journal(ui) else {
        return false;
    };
    let Ok(records) = ui.store.records(&udid, &id) else {
        return false;
    };
    if records.last() != Some(&Record::End(Ended::Verified)) {
        return false;
    }
    let text = format!(
        "{}{}",
        records[0].encode(),
        Record::Ending(Ended::Verified).encode()
    );
    ui.store.set_journal_bytes(&udid, &id, text.into_bytes());
    true
}

/// Restore from the sheet that shows the offer, or ask for one with no button: the app must
/// refuse by itself.
fn restore_step(
    ui: &mut Ui,
    o: &mut Oracle,
    hurt: bool,
    later: Option<usize>,
    fail: Option<usize>,
) -> Shown {
    if !sheet_done(ui) {
        close(ui);
        ui.edit(tidy_app::state::Tidy::show_restore);
    }
    let offer = match ui.rt.state.sheet() {
        Sheet::Done(f) if ui.has("restore") => f.shows.map(|s| (s, f.unchecked.clone())),
        _ => None,
    };
    let shown = offer.map(|(s, parts)| (s, named_on_screen(ui, &parts, Job::Restore)));
    if hurt {
        ui.phone.interfere_after_send(reverse_first_page);
    }
    if let Some(k) = later {
        ui.phone.interfere_after_send_reads(k, swap_first_two);
    }
    if let Some(n) = fail {
        ui.phone.fail_read_after_send(n);
    }
    ui.edit(tidy_app::state::Tidy::restore);
    if finish(ui, "the restore ends") {
        o.count("restore ran");
    }
    shown
}

/// A change a read does not show: page 2 hidden or shown again, or the stack moved between its
/// first cell and cell 4.
fn unread_change(d: &mut tidy_sim::SimDevice, s: Step) {
    match s {
        Step::Hide => {
            if let Some(p) = d.state_mut().pages.get_mut(1) {
                p.hidden = !p.hidden;
            }
        }
        Step::Cell => {
            if let Some(i) = stack_page(d) {
                let slot = &mut d.state_mut().pages[i].slots[0];
                slot.cell = if slot.cell == 0 { 4 } else { 0 };
            }
        }
        _ => {}
    }
}

/// Run one step. Returns what the person was shown when they asked for a send, if any.
fn run(ui: &mut Ui, o: &mut Oracle, s: Step) -> Shown {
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
        Step::Hide | Step::Cell => {
            ui.phone.edit(|d| unread_change(d, s));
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
        Step::EditMany => {
            close(ui);
            if matches!(ui.rt.state.sheet(), Sheet::Closed) {
                ui.edit(reverse_first_page_in_draft);
                o.count("long draft");
            }
            None
        }
        Step::Apply { hurt, later, fail } => apply_step(ui, o, hurt, later, fail),
        Step::Restore { hurt, later, fail } => restore_step(ui, o, hurt, later, fail),
        Step::Keep => {
            if !sheet_done(ui) {
                close(ui);
                ui.edit(tidy_app::state::Tidy::show_restore);
            }
            ui.edit(tidy_app::state::Tidy::keep);
            ui.frames(30);
            None
        }
        // `ending` runs before the step, so the oracle counts that journal as open: see `case`.
        Step::Check {
            fail,
            later,
            ending: _,
        } => {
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
        Step::Early => {
            early_press(ui, o);
            None
        }
        Step::Steps => {
            undo_steps(ui, o);
            None
        }
    }
}

/// Open the review, or the offer when no review may open, and press its send at once: Return
/// before any frame draws the sheet, then Return and a click on the send in each frame of its
/// fade-in. Oracle 1 holds that nothing goes out: this step is neither Apply nor Restore.
fn early_press(ui: &mut Ui, o: &mut Oracle) {
    close(ui);
    let send = if ui.rt.state.can_review() {
        if ui.rt.state.lines().is_empty() {
            ui.edit(|t| common::move_many(t, 1));
        }
        ui.rt.update(|s, _| s.review());
        "apply"
    } else if ui.rt.state.can_restore() {
        ui.rt.update(|s, _| s.show_restore());
        "restore"
    } else {
        return;
    };
    common::press_return(ui);
    ui.rt.frame(1.0 / 60.0);
    for _ in 0..6 {
        common::press_return(ui);
        ui.rt.frame(1.0 / 60.0);
        if ui.has(send) {
            common::press(ui, send);
        }
    }
    ui.frames(3);
    o.count("early press");
    finish(ui, "an early send ends");
}

/// Oracle 7: two dock icons go to page 3, one edit each; the phone's page 1 changes; a Restore
/// the engine refuses, or Check Phone, re-reads the phone. Unless the sheet names a lost edit,
/// one Undo takes back the second move only and a second Undo the first. Redo puts both back.
fn undo_steps(ui: &mut Ui, o: &mut Oracle) {
    close(ui);
    let page_1_edited = ui
        .rt
        .state
        .draft()
        .pages()
        .first()
        .is_some_and(|p| ui.rt.state.page_changed(p.key()));
    if !matches!(ui.rt.state.sheet(), Sheet::Closed) || any_open(ui) || page_1_edited {
        return;
    }
    let mut moved = (None, None);
    ui.edit(|t| moved.0 = common::dock_icon_to_page_3(t));
    ui.edit(|t| moved.1 = common::dock_icon_to_page_3(t));
    let (Some(first), Some(second)) = moved else {
        return;
    };
    // Page 1 moves away from the editor's latest read, the state an offer can be over: a swap
    // can undo one made earlier, so the page is reversed then.
    ui.phone.edit(swap_first_two);
    if Some(ui.phone.observe()) == ui.rt.state.observed() {
        ui.phone.edit(reverse_first_page);
    }
    if Some(ui.phone.observe()) == ui.rt.state.observed() {
        o.count("steps: page 1 did not change");
        return;
    }
    if ui.rt.state.can_restore() {
        ui.edit(tidy_app::state::Tidy::show_restore);
        ui.until_armed();
        ui.edit(tidy_app::state::Tidy::restore);
        if finish(ui, "the refused restore ends") {
            o.count("restore refused over two steps");
        }
    } else {
        ui.edit(tidy_app::state::Tidy::check_phone);
        finish(ui, "the check over two steps ends");
    }
    if lost_named(ui) {
        o.count("steps lost, named");
        return;
    }
    close(ui);
    let state = |ui: &Ui| {
        (
            common::in_dock(&ui.rt.state, &first),
            common::in_dock(&ui.rt.state, &second),
        )
    };
    assert_eq!(state(ui), (false, false), "both edits survive the re-read");
    ui.key('z', false);
    assert_eq!(
        state(ui),
        (false, true),
        "one Undo takes back the second move only"
    );
    ui.key('z', false);
    assert_eq!(
        state(ui),
        (true, true),
        "a second Undo takes back the first"
    );
    ui.key('z', true);
    ui.key('z', true);
    assert_eq!(state(ui), (false, false), "Redo puts both back");
    o.count("undo steps kept");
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

/// Every journal of the phone from its raw lines, `None` for one that does not decode.
fn journals(ui: &Ui) -> BTreeMap<String, Option<Vec<Record>>> {
    use tidy_core::Device as _;
    use tidy_engine::Journals as _;
    let udid = ui.phone.info().udid.clone();
    ui.store
        .applies(&udid)
        .unwrap_or_default()
        .iter()
        .map(|a| {
            let records = ui
                .store
                .journal_bytes(&udid, a)
                .and_then(|b| tidy_core::decode_journal(&b).ok());
            (a.as_str().to_owned(), records)
        })
        .collect()
}

/// Whether a journal of the phone has an intent and no end (pending, or closing with an
/// `ending` and no `end`), from its raw lines.
fn any_open(ui: &Ui) -> bool {
    journals(ui)
        .values()
        .any(|r| r.as_ref().is_none_or(|r| tidy_core::unended(r).is_some()))
}

/// The journals open now, by name.
fn open_now(ui: &Ui) -> BTreeSet<String> {
    journals(ui)
        .into_iter()
        .filter(|(_, r)| r.as_ref().is_none_or(|r| tidy_core::unended(r).is_some()))
        .map(|(a, _)| a)
        .collect()
}

/// The number of a journal name, `apply-N`.
fn number(a: &str) -> u64 {
    a.trim_start_matches("apply-").parse().unwrap_or(0)
}

/// The end word of a journal, if it has one.
fn end_of(records: &[Record]) -> Option<Ended> {
    records.iter().find_map(|r| match r {
        Record::End(e) => Some(*e),
        _ => None,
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

/// Oracles 1 and 5 for the sends of one step: each went over the state the person was shown,
/// and each part it changed is read or was named on the sheet they clicked.
fn check_sends(
    o: &mut Oracle,
    s: Step,
    new: &[tidy_app::demo::SendRecord],
    shown: Option<&(PhoneRead, BTreeSet<Written>)>,
    at: &str,
) {
    if !matches!(s, Step::Apply { .. } | Step::Restore { .. }) {
        assert!(new.is_empty(), "{at}: {} sent", s.name());
        return;
    }
    for rec in new {
        let (over, named) = shown.unwrap_or_else(|| panic!("{at}: a send nobody was shown"));
        assert_eq!(
            rec.over, *over,
            "{at}: a send over a state nobody was shown"
        );
        assert!(
            rec.unwritten.is_empty(),
            "{at}: a send changed {:?}",
            rec.unwritten
        );
        for w in &rec.changed {
            assert!(
                w.read_shows() || named.contains(w),
                "{at}: a {} changed {w:?}, which no read shows and the sheet did not name \
                 ({named:?})",
                s.name()
            );
            if !w.read_shows() {
                o.count(&format!("unread {w:?} written, named"));
            }
        }
    }
}

/// Oracle 6: when a check ended the newest open journal `verified`, `restored` or
/// `not-applied`, and none stays open, the sheet shows that result.
fn check_result(ui: &Ui, o: &mut Oracle, open_before: &BTreeSet<String>, at: &str) {
    if any_open(ui) {
        return;
    }
    let all = journals(ui);
    let newest = open_before
        .iter()
        .filter_map(|a| Some((number(a), end_of(all.get(a)?.as_ref()?)?)))
        .max_by_key(|(n, _)| *n)
        .map(|(_, e)| e);
    if let Some(ended) =
        newest.filter(|e| matches!(e, Ended::Verified | Ended::Restored | Ended::NotApplied))
    {
        o.count("check ended a journal with a result");
        assert!(
            matches!(ui.rt.state.sheet(), Sheet::Done(f) if f.result.is_some()),
            "{at}: the check ended {ended:?}, and the sheet shows no result"
        );
    }
}

fn case(seed: u64, o: &mut Oracle) {
    let mut r = Rng::new(seed);
    let phone = if seed.is_multiple_of(2) {
        common::exact_phone()
    } else {
        tidy_app::demo::DemoPhone::new()
    };
    let mut ui = Ui::sized(phone, false, 1.0, common::instant(), MIN_WINDOW);
    o.edit = None;
    let mut trail = Vec::new();
    let prefix = PREFIXES[usize::try_from(seed / 2 % 5).unwrap()];
    let random: Vec<Step> = (0..8).map(|_| step(&mut r)).collect();
    for &s in prefix.iter().chain(&random) {
        trail.push(s);
        let sends = ui.phone.sent().len();
        if matches!(s, Step::Check { ending: true, .. }) && stop_at_ending(&ui) {
            o.count("stopped at ending");
            ui.phone.edit(swap_first_two);
        }
        let open_before = open_now(&ui);
        let shown = run(&mut ui, o, s);
        let sent = ui.phone.sent();
        let new = &sent[sends..];
        o.count(s.name());

        check_sends(
            o,
            s,
            new,
            shown.as_ref(),
            &format!("seed {seed}, {trail:?}"),
        );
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
            if let Sheet::Done(f) = ui.rt.state.sheet() {
                let named: BTreeSet<Written> = f
                    .unchecked
                    .iter()
                    .filter(|w| !w.read_shows())
                    .enumerate()
                    .filter(|(i, _)| ui.has(&format!("unchecked-{i}")))
                    .map(|(_, w)| *w)
                    .collect();
                assert!(
                    Written::unread().all(|w| named.contains(&w)),
                    "seed {seed}, {trail:?}: the claim \"{words}\" does not name what no read \
                     shows: {named:?}"
                );
            }
        }

        // 6. A check that ends a journal with a result shows it.
        if matches!(s, Step::Check { .. }) {
            check_result(&ui, o, &open_before, &format!("seed {seed}, {trail:?}"));
        }
        if matches!(ui.rt.state.sheet(), Sheet::Done(f) if f.verdict == Verdict::MovedOn) {
            o.count("moved on");
        }
        if matches!(ui.rt.state.sheet(), Sheet::Done(f) if f.verdict == Verdict::NeedsAttention) {
            o.count("needs attention");
        }

        // 4. An open journal closes the gate and the offer's choices.
        if any_open(&ui) {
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
        "stopped at ending",
        "check ended a journal with a result",
        "unread HiddenPages written, named",
        "unread Cells written, named",
        "long draft",
        "early press",
        "undo steps kept",
        "restore refused over two steps",
    ] {
        assert!(o.counts.contains_key(want), "never {want}: {:?}", o.counts);
    }
}
