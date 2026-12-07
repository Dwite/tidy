//! The approval sheet: what tidy will do, the changes, Apply and Cancel; then the progress of the
//! write and its outcome.
//!
//! A person approves here, with a click. The sheet shows tidy's own words for each change
//! (`Change::describe`), never text from anywhere else.

use rune::{Color, Curve, Easing, El, LoopSpec, ScrollSpec, Transition, col, el, row, text};

use super::controls::{Look, button, rule};
use super::glyphs::{self, glyph};
use super::theme::{Theme, ty};
use crate::engine::Stage;
use crate::sheet::{Finish, Job, Review, Sheet, Verdict, Work, also_text, unread_text};
use crate::state::{SHEET_FADE_IN, SHEET_WAIT, Tidy};

pub(super) const WIDTH: f32 = 480.0;
/// Side padding of every part of the sheet.
pub(super) const PAD: f32 = 20.0;
/// Room left under the sheet: it never reaches the window's bottom edge.
const BOTTOM: f32 = 24.0;

/// The part of a sheet between its header and its buttons. It scrolls when the sheet would
/// pass the window's bottom, so the header and the buttons always show. While content is hidden
/// under an edge, that edge fades: a cue at rest that more is there.
pub(super) fn middle(tidy: &Tidy, key: &str) -> El {
    let cue = tidy.more_below().clone();
    col()
        .key(key.to_owned())
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(SCROLL_FADE)
        .scroll_margin(SCROLL_FADE)
        .on_scroll_offset(move |at: rune::ScrollPos| {
            let hidden = at.max[1] - at.offset[1] > 1.0;
            cue.set(if hidden { MORE_BELOW } else { "" });
        })
}

/// The cue while the middle hides content under its bottom edge.
const MORE_BELOW: &str = "More below \u{2193}";

/// How far a scroll edge fades while content is hidden under it.
const SCROLL_FADE: f32 = 36.0;

pub(super) fn header(t: &Theme, icon: &[&str], tint: Color, title: &str, detail: &str) -> El {
    row()
        .w_full()
        .px(PAD)
        .pt(18.0)
        .pb(12.0)
        .gap(12.0)
        .items_start()
        .child(
            row()
                .size(32.0, 32.0)
                .radius(16.0)
                .fill(tint.alpha(0.16))
                .center()
                .child(glyph(icon, 16.0, 1.8, tint)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(title.to_owned())
                        .font(ty::SHEET_TITLE)
                        .color(t.text)
                        .wrap(),
                )
                .child(
                    text(detail.to_owned())
                        .font(ty::CALLOUT)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        )
}

/// The buttons of a sheet. Above its rule a cue shows while the middle hides
/// content under its bottom edge: at rest, a person sees that the list goes on. With nothing
/// below, the cue has no words, so a screen reader does not read it either. `also`, when the
/// buttons send, is what the send does that no read can check ([`also`]): it sits above the
/// buttons, outside the scroll, so it shows whatever the window's size and however long the
/// lists are. A first entry of `buttons` that grows (the review's blocker count) fills the row
/// left of the buttons. The footer reports when it comes on screen: Apply and Restore wait for
/// it ([`Tidy::send_armed`]).
pub(super) fn footer(t: &Theme, tidy: &Tidy, also: Option<El>, buttons: Vec<El>) -> El {
    let mut r = row()
        .w_full()
        .px(PAD)
        .py(12.0)
        .gap(8.0)
        .items_center()
        .justify_end();
    for b in buttons {
        r = r.child(b);
    }
    let shown = tidy.sheet_shown();
    col()
        .w_full()
        .on_visible(move |app: &mut Tidy, on, _| app.buttons_on_screen(shown, on))
        .child(
            row().w_full().px(PAD).pb(4.0).child(
                text(String::new())
                    .key("more-below")
                    .font(ty::CALLOUT)
                    .color(t.text_secondary)
                    .live_text(tidy.more_below())
                    .grow(1.0),
            ),
        )
        .child(rule(t, false))
        .children(also.map(|a| col().w_full().px(PAD).pt(12.0).child(a)))
        .child(r)
}

/// What a send of `job` also does that no read can check, action first: "Apply will also:" and
/// one short line per part, keyed `unchecked-{i}`.
pub(super) fn also(t: &Theme, job: Job, parts: &[tidy_core::Written]) -> Option<El> {
    let lines: Vec<&str> = parts.iter().filter_map(|w| also_text(*w, job)).collect();
    if lines.is_empty() {
        return None;
    }
    let title = format!(
        "{} will also, and no read can check it:",
        if job == Job::Restore {
            "Restore"
        } else {
            "Apply"
        }
    );
    let mut list = col().key("unchecked").w_full().gap(2.0).child(
        row()
            .key("unchecked-title")
            .role("heading")
            .label(title.clone())
            .w_full()
            .child(
                text(title)
                    .font(ty::CALLOUT_EMPHASIS)
                    .color(t.text)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
    );
    for (i, line) in lines.into_iter().enumerate() {
        list = list.child(
            row()
                .key(format!("unchecked-{i}"))
                .role("listitem")
                .label(line.to_owned())
                .w_full()
                .gap(8.0)
                .items_start()
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .fill(t.text_secondary)
                        .mt(6.0),
                )
                .child(
                    text(line.to_owned())
                        .font(ty::CALLOUT)
                        .color(t.text_secondary)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }
    Some(list)
}

fn change_list(t: &Theme, tidy: &Tidy) -> El {
    let mut list = col().key("sheet-changes").w_full().py(4.0);
    for (i, line) in tidy.lines().iter().enumerate() {
        list = list.child(super::inspector::change_row(t, tidy, i, line));
    }
    list
}

/// How many problems keep Apply off, in the footer next to it: it shows whatever the window's
/// size and however long the lists are. `None` with no problem.
fn blockers(t: &Theme, r: &Review) -> Option<El> {
    let n = r.problems.len();
    if n == 0 {
        return None;
    }
    let summary = format!(
        "{n} problem{} block{} Apply",
        if n == 1 { "" } else { "s" },
        if n == 1 { "s" } else { "" }
    );
    Some(
        row()
            .key("problems-summary")
            .role("heading")
            .label(summary.clone())
            .grow(1.0)
            .min_w(0.0)
            .gap(6.0)
            .items_center()
            .child(glyph(glyphs::ALERT, 14.0, 1.7, t.danger))
            .child(
                text(summary)
                    .font(ty::BODY_EMPHASIS)
                    .color(t.text)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
    )
}

/// What the check of the draft found, above Apply: problems that keep Apply off, then warnings.
fn findings(t: &Theme, r: &Review) -> Option<El> {
    if r.problems.is_empty() && r.warnings.is_empty() {
        return None;
    }
    let mut list = col()
        .key("review-findings")
        .w_full()
        .px(PAD)
        .py(12.0)
        .gap(8.0);
    let rows = r
        .problems
        .iter()
        .map(|p| ("problem", &p.text, Some(&p.code), glyphs::ALERT, t.danger))
        .chain(
            r.warnings
                .iter()
                .map(|w| ("warning", w, None, glyphs::INFO, t.warning)),
        );
    let mut counts = [0usize; 2];
    for (kind, line, code, icon, tint) in rows {
        let n = &mut counts[usize::from(kind == "warning")];
        let mut words = col().grow(1.0).min_w(0.0).gap(1.0).child(
            text(line.clone())
                .font(ty::CALLOUT)
                .color(t.text_secondary)
                .wrap(),
        );
        if let Some(code) = code {
            words = words.child(
                text(code.clone())
                    .key(format!("{kind}-{n}-code"))
                    .font(ty::CAPTION)
                    .color(t.text_secondary)
                    .wrap(),
            );
        }
        list = list.child(
            row()
                .key(format!("{kind}-{n}"))
                .role("listitem")
                .label(line.clone())
                .w_full()
                .gap(8.0)
                .items_start()
                .child(glyph(icon, 14.0, 1.7, tint).mt(1.0))
                .child(words),
        );
        *n += 1;
    }
    Some(col().w_full().child(rule(t, false)).child(list))
}

/// What a result's reads did not check, one line per part, under `title`. Each line is keyed
/// `unchecked-{i}`.
fn unchecked_list(t: &Theme, title: &str, parts: &[tidy_core::Written]) -> Option<El> {
    let lines: Vec<&str> = parts.iter().filter_map(|w| unread_text(*w)).collect();
    if lines.is_empty() {
        return None;
    }
    let mut list = col().key("unchecked").w_full().gap(6.0).child(
        row()
            .key("unchecked-title")
            .role("heading")
            .label(title.to_owned())
            .w_full()
            .child(
                text(title.to_owned())
                    .font(ty::BODY_EMPHASIS)
                    .color(t.text)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
    );
    for (i, line) in lines.into_iter().enumerate() {
        list = list.child(
            row()
                .key(format!("unchecked-{i}"))
                .role("listitem")
                .label(line.to_owned())
                .w_full()
                .gap(8.0)
                .items_start()
                .child(glyph(glyphs::INFO, 13.0, 1.6, t.text_tertiary).mt(1.0))
                .child(
                    text(line.to_owned())
                        .font(ty::CALLOUT)
                        .color(t.text_secondary)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }
    Some(list)
}

fn review(t: &Theme, tidy: &Tidy, r: &Review) -> El {
    let n = tidy.lines().len();
    let title = format!(
        "Apply {n} change{} to {}?",
        if n == 1 { "" } else { "s" },
        tidy.device_name()
    );
    col()
        .w_full()
        .child(header(
            t,
            glyphs::PHONE,
            t.accent,
            &title,
            "tidy backs up the Home Screen, sends the new layout, then reads the phone back to check it. If the phone shows something unexpected, tidy stops and asks. It never undoes anything by itself.",
        ))
        .child(rule(t, false))
        .child(
            middle(tidy, "review-body")
                .child(change_list(t, tidy))
                .children(findings(t, r)),
        )
        .child(footer(
            t,
            tidy,
            also(t, Job::Apply, &r.unchecked),
            blockers(t, r)
                .into_iter()
                .chain([
                    button(t, "cancel", "Cancel", Look::Plain, true, |app: &mut Tidy, _| app.close_sheet()),
                    button(t, "apply", "Apply", Look::Primary, r.problems.is_empty(), |app: &mut Tidy, _| app.apply())
                        .default_button(),
                ])
                .collect(),
        ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Todo,
    Doing,
    Done,
}

fn step_row(t: &Theme, key: &str, label: &str, state: Step, note: Option<String>) -> El {
    let mark = match state {
        Step::Done => row()
            .size(20.0, 20.0)
            .radius(10.0)
            .fill(t.success)
            .center()
            .child(glyph(glyphs::CHECK, 12.0, 2.2, Color::WHITE)),
        Step::Doing => glyph(glyphs::ARC, 18.0, 2.2, t.accent)
            .looping(LoopSpec::rotation(0.9))
            .mx(1.0),
        Step::Todo => el()
            .size(18.0, 18.0)
            .radius(9.0)
            .border(1.5, t.text_tertiary.alpha(0.5))
            .mx(1.0),
    };
    let mut r = row()
        .key(key.to_owned())
        .role("listitem")
        .label(label.to_owned())
        .w_full()
        .py(7.0)
        .gap(12.0)
        .items_center()
        .child(mark)
        .child(
            text(label.to_owned())
                .font(if state == Step::Doing {
                    ty::BODY_EMPHASIS
                } else {
                    ty::BODY
                })
                .color(if state == Step::Todo {
                    t.text_tertiary
                } else {
                    t.text
                })
                .grow(1.0),
        );
    if let Some(n) = note {
        r = r.child(text(n).font(ty::CAPTION).color(t.text_secondary));
    }
    r
}

fn working(t: &Theme, tidy: &Tidy, w: Work) -> El {
    let order = |s: Stage| match s {
        Stage::Checking | Stage::Reading => 0,
        Stage::BackingUp => 1,
        Stage::Sending | Stage::Restoring => 2,
        Stage::Verifying { .. } => 3,
    };
    let at = order(w.stage);
    let state = |i: usize| match i.cmp(&at) {
        std::cmp::Ordering::Less => Step::Done,
        std::cmp::Ordering::Equal => Step::Doing,
        std::cmp::Ordering::Greater => Step::Todo,
    };
    let verify_note = match w.stage {
        Stage::Verifying { read } => Some(format!("read {read} of {}", tidy.readbacks())),
        _ => None,
    };
    let (title, detail) = match w.job {
        Job::Restore => (
            "Restoring the backup",
            "tidy is sending the Home Screen it saved before the write.",
        ),
        Job::Apply => (
            "Applying changes",
            "Keep the phone connected. This takes a few seconds.",
        ),
        Job::Check => (
            "Checking the phone",
            "tidy reads the phone to close the last write. It sends nothing.",
        ),
    };
    let steps = if w.job == Job::Check {
        col()
            .child(step_row(
                t,
                "step-check",
                "Identify the phone",
                state(0),
                None,
            ))
            .child(step_row(
                t,
                "step-read",
                "Read the Home Screen",
                if w.stage == Stage::Checking {
                    Step::Todo
                } else {
                    Step::Doing
                },
                None,
            ))
    } else {
        col()
            .child(step_row(t, "step-check", "Check the phone", state(0), None))
            .child(step_row(
                t,
                "step-backup",
                "Back up the Home Screen",
                state(1),
                None,
            ))
            .child(step_row(
                t,
                "step-send",
                if w.job == Job::Restore {
                    "Send the backup"
                } else {
                    "Send the new layout"
                },
                state(2),
                None,
            ))
            .child(step_row(
                t,
                "step-verify",
                "Read it back and compare",
                state(3),
                verify_note,
            ))
    };
    col()
        .w_full()
        .child(header(t, glyphs::PHONE, t.accent, title, detail))
        .child(rule(t, false))
        .child(
            col()
                .key("progress")
                .w_full()
                .px(PAD)
                .py(14.0)
                .child(steps.w_full()),
        )
}

/// Lines a list shows before it counts the rest.
const LIST_MAX: usize = 6;

/// A titled list of lines, each keyed `{key}-{i}` and labelled with its text. Past
/// [`LIST_MAX`] lines a button (`{key}-more`) counts the rest and shows them.
fn line_list(t: &Theme, tidy: &Tidy, key: &'static str, title: &str, lines: &[String]) -> El {
    let shown = if tidy.expanded(key) {
        lines.len()
    } else {
        LIST_MAX
    };
    let mut list = col().w_full().gap(4.0).child(
        text(title.to_owned())
            .font(ty::BODY_EMPHASIS)
            .color(t.text)
            .wrap(),
    );
    for (i, line) in lines.iter().enumerate().take(shown) {
        list = list.child(
            row()
                .key(format!("{key}-{i}"))
                .role("listitem")
                .label(line.clone())
                .w_full()
                .gap(8.0)
                .items_start()
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .fill(t.text_tertiary)
                        .mt(7.0),
                )
                .child(
                    text(line.clone())
                        .font(ty::CALLOUT)
                        .color(t.text_secondary)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }
    if lines.len() > shown {
        let more = lines.len() - shown;
        let label = format!("Show {more} More");
        list = list.child(
            row()
                .key(format!("{key}-more"))
                .role("button")
                .label(label.clone())
                .h(22.0)
                .px(6.0)
                .ml(6.0)
                .radius(5.0)
                .items_center()
                .focusable(true)
                .hover_fill(t.hover)
                .press_fill(t.pressed)
                .on_press(move |app: &mut Tidy| app.expand(key))
                .child(text(label).font(ty::CALLOUT).color(t.accent_text)),
        );
    }
    list
}

fn verdict_style(t: &Theme, v: Verdict) -> (&'static [&'static str], Color) {
    match v {
        Verdict::Verified | Verdict::Restored | Verdict::AlreadyApplied => {
            (glyphs::CHECK, t.success)
        }
        Verdict::NotApplied | Verdict::Unconfirmed | Verdict::Stopped | Verdict::MovedOn => {
            (glyphs::INFO, t.warning)
        }
        Verdict::NeedsAttention => (glyphs::ALERT, t.danger),
    }
}

/// One of a result's two facts: what the write did, or what the phone shows now.
fn fact(t: &Theme, key: &str, line: &str) -> El {
    let (label, value) = line.split_once(": ").unwrap_or(("", line));
    row()
        .key(key.to_owned())
        .role("listitem")
        .label(line.to_owned())
        .w_full()
        .gap(6.0)
        .items_start()
        .child(
            text(format!("{label}:"))
                .font(ty::BODY_EMPHASIS)
                .color(t.text),
        )
        .child(
            text(value.to_owned())
                .font(ty::CALLOUT)
                .color(t.text_secondary)
                .wrap()
                .grow(1.0)
                .mt(1.0),
        )
}

/// A result's facts: what the write did, what the phone shows now, and what else the reads
/// showed on it.
fn facts(t: &Theme, f: &Finish) -> Vec<El> {
    let known = [("fact-result", &f.result), ("fact-latest", &f.latest)]
        .into_iter()
        .filter_map(|(key, line)| line.as_ref().map(|l| fact(t, key, l)));
    let extra = f
        .extra
        .iter()
        .enumerate()
        .map(|(i, line)| fact(t, &format!("extra-{i}"), line));
    known.chain(extra).collect()
}

/// The moves Restore Backup makes, from the phone now to the backup, or why there are none.
fn differences(t: &Theme, tidy: &Tidy, f: &Finish) -> El {
    if f.differences.is_empty() {
        return text(
            f.differences_note
                .clone()
                .unwrap_or_else(|| "The phone differs from both layouts.".to_owned()),
        )
        .font(ty::BODY_EMPHASIS)
        .color(t.text)
        .wrap();
    }
    line_list(
        t,
        tidy,
        "difference",
        "Restore Backup would make these changes:",
        &f.differences,
    )
}

fn done(t: &Theme, tidy: &Tidy, f: &Finish) -> El {
    // A result with something extra on the phone is no plain success.
    let (icon, tint) = if f.extra.is_empty() {
        verdict_style(t, f.verdict)
    } else {
        (glyphs::INFO, t.warning)
    };
    let mut body = col()
        .key("outcome")
        .w_full()
        .px(PAD)
        .py(12.0)
        .gap(8.0)
        .children(facts(t, f));
    if f.verdict == Verdict::NeedsAttention && f.shows.is_some() {
        body = body.child(differences(t, tidy, f));
    }
    if !f.sent.is_empty() {
        body = body.child(line_list(
            t,
            tidy,
            "sent",
            "tidy sent these changes, as its own plan listed them:",
            &f.sent,
        ));
    }
    if !f.lost.is_empty() {
        body = body.child(line_list(
            t,
            tidy,
            "lost",
            "Edits tidy took out of your draft, because the phone changed the same place:",
            &f.lost,
        ));
    }
    if let Some(b) = &f.backup {
        body = body.child(
            row()
                .gap(6.0)
                .items_center()
                .child(glyph(glyphs::RESTORE, 13.0, 1.6, t.text_secondary))
                .child(
                    text(format!("Backup saved at {b}, before the write."))
                        .font(ty::CALLOUT)
                        .color(t.text_secondary),
                ),
        );
    }
    let offer = f.verdict == Verdict::NeedsAttention && f.shows.is_some();
    if !offer {
        body = body.children(unchecked_list(
            t,
            "What the read did not check:",
            &f.unchecked,
        ));
    }
    for (i, note) in f.notes.iter().enumerate() {
        body = body.child(
            row()
                .key(format!("note-{i}"))
                .gap(8.0)
                .items_start()
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .fill(t.text_tertiary)
                        .mt(6.0),
                )
                .child(
                    text(note.clone())
                        .font(ty::CALLOUT)
                        .color(t.text_secondary)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }
    let empty = !offer
        && f.result.is_none()
        && f.extra.is_empty()
        && f.latest.is_none()
        && f.lost.is_empty()
        && f.sent.is_empty()
        && f.backup.is_none()
        && f.notes.is_empty()
        && f.unchecked.is_empty();
    let mut sheet = col()
        .w_full()
        .child(header(t, icon, tint, &f.title, &f.detail));
    if !empty {
        sheet = sheet
            .child(rule(t, false))
            .child(middle(tidy, "outcome-body").child(body));
    }
    let (buttons, restores) = outcome_buttons(t, tidy, f);
    let restore_also = if restores {
        also(t, Job::Restore, &f.unchecked)
    } else {
        None
    };
    sheet.child(footer(t, tidy, restore_also, buttons))
}

/// Check Phone after an unconfirmed write, or while a write's journal is open; Keep or Restore
/// after one that needs attention, both in the plain look (neither is the safe default), with a
/// neutral Not Now that leaves the offer for later; Keep or Check Phone, with Not Now, when the
/// phone moved on from the state the offer showed; else Done. `true` with them when one of them
/// is Restore.
fn outcome_buttons(t: &Theme, tidy: &Tidy, f: &Finish) -> (Vec<El>, bool) {
    let mut buttons = Vec::new();
    let mut restores = false;
    if f.verdict == Verdict::Unconfirmed || tidy.needs_check() {
        buttons.push(button(
            t,
            "done",
            "Close",
            Look::Plain,
            true,
            |app: &mut Tidy, _| app.close_sheet(),
        ));
        buttons.push(
            button(
                t,
                "check-phone",
                "Check Phone",
                Look::Primary,
                true,
                |app: &mut Tidy, _| app.check_phone(),
            )
            .default_button(),
        );
    } else if f.verdict == Verdict::NeedsAttention && tidy.can_restore() {
        buttons.push(button(
            t,
            "not-now",
            "Not Now",
            Look::Plain,
            true,
            |app: &mut Tidy, _| app.close_sheet(),
        ));
        buttons.push(button(
            t,
            "keep-current",
            "Keep What’s on the Phone",
            Look::Plain,
            true,
            |app: &mut Tidy, _| app.keep(),
        ));
        restores = f.shows.is_some();
        buttons.push(if restores {
            button(
                t,
                "restore",
                "Restore Backup",
                Look::Plain,
                true,
                |app: &mut Tidy, _| app.restore(),
            )
        } else {
            button(
                t,
                "check-phone",
                "Check Phone",
                Look::Plain,
                true,
                |app: &mut Tidy, _| app.check_phone(),
            )
        });
    } else {
        buttons.push(
            button(
                t,
                "done",
                "Done",
                Look::Primary,
                true,
                |app: &mut Tidy, _| app.close_sheet(),
            )
            .default_button(),
        );
    }
    (buttons, restores)
}

/// The sheet over a scrim, or nothing. It hangs from the toolbar as a macOS sheet does. Each
/// state of the sheet is its own keyed body: the old one fades out, the card takes the new size,
/// then the new one fades in, so two bodies never overlap.
#[must_use]
pub fn approval(t: &Theme, tidy: &Tidy) -> Option<El> {
    let (key, content) = match tidy.sheet() {
        Sheet::Closed => return None,
        Sheet::Review(r) => ("sheet-review", review(t, tidy, r)),
        Sheet::Request(r) => ("sheet-request", super::request::request(t, tidy, r)),
        Sheet::Working(w) => ("sheet-working", working(t, tidy, *w)),
        Sheet::Done(f) => ("sheet-done", done(t, tidy, f)),
    };
    let body = content
        .key(key)
        .min_h(0.0)
        .shrink()
        .transition(Transition::opacity())
        .transition_motion(
            Curve::tween(SHEET_FADE_IN, Easing::EASE_OUT),
            Curve::tween(0.1, Easing::EASE_IN),
        );
    // A body that replaces another waits for it to leave.
    let body = if tidy.sheet_fresh() {
        body
    } else {
        body.enter_delay(SHEET_WAIT)
    };
    let card = col()
        .key("sheet")
        .role("dialog")
        .label("Apply changes")
        .w(WIDTH)
        .min_h(0.0)
        .shrink()
        .corners([0.0, 0.0, 12.0, 12.0])
        .continuous_corners()
        .fill(t.card)
        .border(1.0, t.separator)
        .shadow(16.0, 40.0, t.shadow)
        .child(body);
    Some(
        col()
            .key("sheet-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(t.scrim)
            .items_center()
            .pt(super::toolbar::HEIGHT + 1.0)
            .pb(BOTTOM)
            .modal(false, |app: &mut Tidy| app.close_sheet())
            .child(card),
    )
}
