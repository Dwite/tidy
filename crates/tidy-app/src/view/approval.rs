//! The approval sheet: what tidy will do, the changes, Apply and Cancel; then the progress of the
//! write and its outcome.
//!
//! A person approves here, with a click. The sheet shows tidy's own words for each change
//! (`Change::describe`), never text from anywhere else.

use rune::{Color, El, LoopSpec, ScrollSpec, col, el, row, text};

use super::controls::{Look, button, rule};
use super::glyphs::{self, glyph};
use super::theme::{Theme, ty};
use crate::engine::Stage;
use crate::sheet::{Finish, Job, Review, Sheet, Verdict, Work};
use crate::state::Tidy;

const WIDTH: f32 = 520.0;

fn header(t: &Theme, icon: &[&str], tint: Color, title: &str, detail: &str) -> El {
    row()
        .w_full()
        .px(22.0)
        .pt(22.0)
        .pb(16.0)
        .gap(14.0)
        .items_start()
        .child(
            row()
                .size(40.0, 40.0)
                .radius(20.0)
                .fill(tint.alpha(0.16))
                .center()
                .child(glyph(icon, 20.0, 1.8, tint)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(title.to_owned())
                        .font(ty::LARGE_TITLE)
                        .color(t.text)
                        .wrap(),
                )
                .child(
                    text(detail.to_owned())
                        .font(ty::BODY)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        )
}

fn footer(t: &Theme, buttons: Vec<El>) -> El {
    let mut r = row().w_full().px(22.0).py(14.0).gap(10.0).justify_end();
    for b in buttons {
        r = r.child(b);
    }
    col().w_full().child(rule(t, false)).child(r)
}

fn change_list(t: &Theme, tidy: &Tidy) -> El {
    let mut list = col().w_full();
    for (i, line) in tidy.lines().iter().enumerate() {
        list = list.child(super::inspector::change_row(t, tidy, i, line));
    }
    el().key("sheet-changes")
        .w_full()
        .max_h(272.0)
        .h(f32::from(u16::try_from(tidy.lines().len().min(6)).unwrap_or(6)) * 52.0 + 8.0)
        .child(
            col()
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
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
        .px(22.0)
        .py(12.0)
        .gap(8.0);
    let rows = r
        .problems
        .iter()
        .map(|p| ("problem", p, glyphs::ALERT, t.danger))
        .chain(
            r.warnings
                .iter()
                .map(|w| ("warning", w, glyphs::INFO, t.warning)),
        );
    let mut counts = [0usize; 2];
    for (kind, line, icon, tint) in rows {
        let n = &mut counts[usize::from(kind == "warning")];
        list = list.child(
            row()
                .key(format!("{kind}-{n}"))
                .role("listitem")
                .label(line.clone())
                .w_full()
                .gap(8.0)
                .items_start()
                .child(glyph(icon, 14.0, 1.7, tint).mt(1.0))
                .child(
                    text(line.clone())
                        .font(ty::CALLOUT)
                        .color(t.text_secondary)
                        .wrap()
                        .grow(1.0),
                ),
        );
        *n += 1;
    }
    Some(col().w_full().child(rule(t, false)).child(list))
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
            "tidy saves a backup of the Home Screen, sends the new layout, then reads the phone back to check it. If the phone shows something unexpected, tidy stops and asks. It never undoes anything on its own.",
        ))
        .child(rule(t, false))
        .child(change_list(t, tidy))
        .children(findings(t, r))
        .child(footer(
            t,
            vec![
                button(t, "cancel", "Cancel", Look::Plain, true, |app: &mut Tidy, _| app.close_sheet()),
                button(t, "apply", "Apply", Look::Primary, r.problems.is_empty(), |app: &mut Tidy, _| app.apply())
                    .default_button(),
            ],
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
                .px(22.0)
                .py(14.0)
                .child(steps.w_full()),
        )
}

/// A titled list of lines, each keyed `{key}-{i}` and labelled with its text.
fn line_list(t: &Theme, key: &str, title: &str, lines: &[String]) -> El {
    let mut list = col()
        .w_full()
        .gap(4.0)
        .child(text(title.to_owned()).font(ty::BODY_EMPHASIS).color(t.text));
    for (i, line) in lines.iter().enumerate() {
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
    list
}

fn verdict_style(t: &Theme, v: Verdict) -> (&'static [&'static str], Color) {
    match v {
        Verdict::Verified | Verdict::Restored | Verdict::AlreadyApplied => {
            (glyphs::CHECK, t.success)
        }
        Verdict::NotApplied | Verdict::Unconfirmed | Verdict::Stopped => (glyphs::INFO, t.warning),
        Verdict::NeedsAttention => (glyphs::ALERT, t.danger),
    }
}

fn done(t: &Theme, tidy: &Tidy, f: &Finish) -> El {
    let (icon, tint) = verdict_style(t, f.verdict);
    let mut body = col().key("outcome").w_full().px(22.0).py(12.0).gap(8.0);
    if f.verdict == Verdict::NeedsAttention {
        body = body.child(if f.differences.is_empty() {
            text("The phone differs from both layouts.")
                .font(ty::BODY_EMPHASIS)
                .color(t.text)
        } else {
            line_list(
                t,
                "difference",
                "To match your layout, the phone would still need:",
                &f.differences,
            )
        });
    }
    if !f.lost.is_empty() {
        body = body.child(line_list(
            t,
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
    col()
        .w_full()
        .child(header(t, icon, tint, &f.title, &f.detail))
        .child(rule(t, false))
        .child(body)
        .child(footer(t, outcome_buttons(t, tidy, f)))
}

/// Check Phone after an unconfirmed write, Keep or Restore after one that needs attention, else
/// Done.
fn outcome_buttons(t: &Theme, tidy: &Tidy, f: &Finish) -> Vec<El> {
    let mut buttons = Vec::new();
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
            "keep-current",
            "Keep What’s on the Phone",
            Look::Plain,
            true,
            |app: &mut Tidy, _| app.close_sheet(),
        ));
        buttons.push(button(
            t,
            "restore",
            "Restore Backup",
            Look::Primary,
            true,
            |app: &mut Tidy, _| app.restore(),
        ));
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
    buttons
}

/// The sheet over a scrim, or nothing.
#[must_use]
pub fn approval(t: &Theme, tidy: &Tidy) -> Option<El> {
    let content = match tidy.sheet() {
        Sheet::Closed => return None,
        Sheet::Review(r) => review(t, tidy, r),
        Sheet::Working(w) => working(t, tidy, *w),
        Sheet::Done(f) => done(t, tidy, f),
    };
    let card = col()
        .key("sheet")
        .role("dialog")
        .label("Apply changes")
        .w(WIDTH)
        .radius(18.0)
        .continuous_corners()
        .clip_rounded(18.0)
        .fill(t.card)
        .border(1.0, t.separator)
        .shadow(22.0, 60.0, t.shadow)
        .child(content);
    Some(
        col()
            .key("sheet-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(t.scrim)
            .center()
            .modal(false, |app: &mut Tidy| app.close_sheet())
            .child(card),
    )
}
