//! Text for the terminal: the Home Screen, and how a write ended.
//!
//! Names, ids and folder names come from the phone. They are data: they print with control
//! characters (an escape sequence, say) made harmless and with a length bound (G17). Fixed text
//! and tidy's own change lines are written by tidy.

use std::collections::HashMap;
use std::fmt::Write as _;

use tidy_core::{AbortReason, FailKind, Outcome, Recovery};
use tidy_engine::tools::{ItemView, LayoutView};

/// Most characters of one name a line shows.
const MAX_NAME: usize = 60;

/// `text` with every control or direction-changing character replaced by `?`, cut at
/// 60 characters.
pub fn clean(text: &str) -> String {
    let mut out: String = text
        .chars()
        .take(MAX_NAME)
        .map(|c| {
            let bidi = matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
            if c.is_control() || bidi { '?' } else { c }
        })
        .collect();
    if text.chars().count() > MAX_NAME {
        out.push('…');
    }
    out
}

/// A message of any origin, for the error stream: control characters other than a line break are
/// made harmless.
pub fn clean_message(text: &str) -> String {
    text.chars()
        .map(|c| {
            let bidi = matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
            if (c.is_control() && c != '\n') || bidi {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// App names by bundle id, from the phone's list of apps.
pub type Names = HashMap<String, String>;

fn label(id: &str, names: &Names) -> String {
    match names.get(id) {
        Some(name) => format!("{}  ({})", clean(name), clean(id)),
        None => clean(id),
    }
}

fn item(out: &mut String, indent: &str, n: usize, i: &ItemView, names: &Names) {
    let pin = i
        .pinned_cell
        .map_or_else(String::new, |c| format!("  [pinned to cell {c}]"));
    match i.kind.as_str() {
        "folder" => {
            let _ = writeln!(
                out,
                "{indent}{n:>2}. folder \"{}\"  ({}){pin}",
                clean(i.name.as_deref().unwrap_or("")),
                clean(&i.id)
            );
            for (p, page) in i.folder_pages.iter().flatten().enumerate() {
                let _ = writeln!(out, "{indent}      folder page {}:", p + 1);
                for id in page {
                    let _ = writeln!(out, "{indent}        {}", label(id, names));
                }
            }
        }
        kind => {
            let what = match (kind, i.size.as_deref()) {
                ("app", _) => String::new(),
                (k, Some(s)) => format!("  [{k}, {s}]"),
                (k, None) => format!("  [{k}]"),
            };
            let _ = writeln!(out, "{indent}{n:>2}. {}{what}{pin}", label(&i.id, names));
        }
    }
}

/// The Home Screen as text: the dock, then each page.
pub fn layout_text(view: &LayoutView, names: &Names) -> String {
    let mut out = String::new();
    let g = &view.grid;
    let _ = writeln!(
        out,
        "Grid: {} columns, {} rows, dock of {}",
        g.cols, g.rows, g.dock_slots
    );
    if view.view_only {
        out.push_str("This layout is view-only: tidy cannot write it.\n");
    }
    out.push_str("\nDock\n");
    for (n, i) in view.dock.iter().enumerate() {
        item(&mut out, "  ", n + 1, i, names);
    }
    for page in &view.pages {
        let _ = writeln!(
            out,
            "\nPage {}{}",
            page.page,
            if page.locked { "  [locked]" } else { "" }
        );
        for (n, i) in page.items.iter().enumerate() {
            item(&mut out, "  ", n + 1, i, names);
        }
    }
    out
}

/// How a write ended, in a sentence, and whether it ended as the user asked.
pub fn outcome(o: &Outcome) -> (String, bool) {
    match o {
        Outcome::Verified { .. } => (
            "Done. The phone shows the new layout: tidy read it back and it matches.".to_owned(),
            true,
        ),
        Outcome::Restored { .. } => (
            "Restored. The phone shows the backup's layout again.".to_owned(),
            true,
        ),
        Outcome::AlreadyApplied => (
            "Nothing to do. The phone already shows this layout.".to_owned(),
            true,
        ),
        Outcome::NotApplied => (
            "The write did not land. The phone still shows the old layout.".to_owned(),
            false,
        ),
        Outcome::Failed(f) => (failed(f).to_owned(), false),
        Outcome::Aborted(a) => (format!("Nothing was written. {}", aborted(a)), false),
    }
}

fn failed(f: &FailKind) -> &'static str {
    match f {
        FailKind::DeviceChanged => {
            "Another phone answered after the write. tidy sent nothing more; the write stays open."
        }
        FailKind::Inconclusive(_) => {
            "The readback cannot tell whether the write landed. Read the phone and look."
        }
        FailKind::PinsUnknown => "The write may have changed pins; tidy cannot tell.",
        FailKind::RecoveryRequired(Recovery::Changed) => {
            "The phone shows neither the old layout nor the new one. tidy sent nothing more. \
             Run `tidy restore` to undo the write."
        }
        FailKind::RecoveryRequired(Recovery::Unreadable) => {
            "tidy could not read the phone after the write. The write stays open; the next \
             `tidy apply` or `tidy restore` reads the phone and closes it."
        }
    }
}

fn aborted(a: &AbortReason) -> String {
    match a {
        AbortReason::LockBusy => "Another tidy is writing to this phone.".to_owned(),
        AbortReason::OtherDevice => "Another phone answered, or none.".to_owned(),
        AbortReason::Unresolved => {
            "An earlier write to this phone is not closed. Run the command again; tidy reads the \
             phone first and closes it."
                .to_owned()
        }
        AbortReason::PinLedger => "tidy's pin book for this phone is damaged.".to_owned(),
        AbortReason::Drift => {
            "The phone changed since tidy read it. Run the command again.".to_owned()
        }
        AbortReason::PlanChanged => "The plan changed after it was approved.".to_owned(),
        AbortReason::Rejected(r) => format!("tidy refuses this layout. {r}"),
        AbortReason::Device(e) => format!("The phone failed: {e}."),
        AbortReason::Inventory(_) => {
            "tidy could not read the list of apps; it never writes without it.".to_owned()
        }
        AbortReason::Unreadable(_) => "tidy could not understand the Home Screen.".to_owned(),
        AbortReason::ViewOnly(_) => {
            "The Home Screen has a shape tidy does not write (view-only).".to_owned()
        }
        AbortReason::Storage(_) => "tidy could not use its files (backup, journal).".to_owned(),
        AbortReason::NotSent => "The connection to the phone did not open.".to_owned(),
        AbortReason::Config(_) => "The settings of the write are out of bounds.".to_owned(),
        AbortReason::OfferClosed => "That Restore offer is not open any more.".to_owned(),
        _ => "tidy stopped before the write.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cannot_carry_an_escape_sequence() {
        assert_eq!(clean("a\u{1b}[31mred"), "a?[31mred");
        assert_eq!(clean("x\u{202e}y"), "x?y");
        assert_eq!(clean(&"n".repeat(100)).chars().count(), MAX_NAME + 1);
    }

    #[test]
    fn a_message_keeps_its_line_breaks() {
        assert_eq!(clean_message("a\nb\u{7}"), "a\nb?");
    }
}
