//! The sheet of a change the assistant asked for.
//!
//! The lines are tidy's own, written from the plan (`ProposalView::changes`), never by the model:
//! a model that was fed a hostile app name cannot spoof this sheet. Only a click on Approve moves
//! the request on: the sheet has no default button, so Return approves nothing, and the focus
//! starts on Deny.

use rune::{El, col, el, row, text};

use super::approval::{PAD, also, footer, header, middle};
use super::controls::{Look, button, rule};
use super::glyphs;
use super::theme::{Theme, ty};
use crate::sheet::{Job, RequestReview};
use crate::state::Tidy;

fn lines(t: &Theme, r: &RequestReview) -> El {
    let mut list = col()
        .key("request-changes")
        .w_full()
        .gap(6.0)
        .px(PAD)
        .py(12.0);
    for (i, line) in r.changes.iter().enumerate() {
        list = list.child(
            row()
                .key(format!("request-change-{i}"))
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
                        .color(t.text)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }
    list
}

pub(super) fn request(t: &Theme, tidy: &Tidy, r: &RequestReview) -> El {
    let n = r.changes.len();
    let title = format!(
        "Apply {n} change{} the assistant asked for?",
        if n == 1 { "" } else { "s" }
    );
    col()
        .w_full()
        .child(header(
            t,
            glyphs::PHONE,
            t.accent,
            &title,
            "Nothing is written until you approve. These lines are tidy’s own, made from its plan: the assistant did not write them. tidy reads the phone again first, and refuses if it changed. Then it backs up the Home Screen, sends the new layout and reads the phone back to check it.",
        ))
        .child(rule(t, false))
        .child(middle(tidy, "request-body").child(lines(t, r)))
        .child(footer(
            t,
            tidy,
            also(t, Job::Apply, &r.unchecked),
            vec![
                button(
                    t,
                    "request-deny",
                    "Deny",
                    Look::Plain,
                    true,
                    |app: &mut Tidy, _| app.deny_request(),
                )
                .autofocus(),
                button(
                    t,
                    "request-approve",
                    "Approve and Apply",
                    Look::Primary,
                    true,
                    |app: &mut Tidy, _| app.approve_request(),
                ),
            ],
        ))
}
