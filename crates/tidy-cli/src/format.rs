//! Text for the terminal: the Home Screen, and how a write ended.
//!
//! Names, ids and folder names come from the phone. They are data: they print with control
//! characters (an escape sequence, say) made harmless and with a length bound (G17). Fixed text
//! and tidy's own change lines are written by tidy.

use std::collections::HashMap;
use std::fmt::Write as _;

use tidy_core::{AbortReason, CanonKey, FailKind, Mismatch, Outcome, PitfallHint, Recovery, Site};
use tidy_engine::Report;
use tidy_engine::tools::{ItemView, LayoutView};

use crate::layout_file::item_ref;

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

/// How a write or a Restore ended, with what the person needs next: for a write that ended in a
/// state tidy did not write, how the phone differs from the target, and the Restore when the
/// journal holds one open (`report.restore_offer()`). Without an open offer the write stays
/// open, and the next command's recovery closes it and offers the Restore. Also whether the
/// write ended as the user asked.
pub fn report(r: &Report) -> (String, bool) {
    ended(&r.outcome, r.difference(), r.restore_offer().is_some())
}

fn ended(o: &Outcome, found: &[Mismatch], offer_open: bool) -> (String, bool) {
    let (mut text, ok) = outcome(o);
    if matches!(
        o,
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    ) {
        let lines = difference(found);
        if !lines.is_empty() {
            text.push_str("\nWhat the phone shows against the layout tidy wrote:");
            for l in lines {
                let _ = write!(text, "\n  {l}");
            }
        }
        text.push_str(if offer_open {
            "\nRun `tidy restore` to undo the write."
        } else {
            "\nThe write stays open: tidy could not close its journal. The next `tidy apply` \
                 or `tidy restore` reads the phone, closes it and then offers a Restore."
        });
    }
    (text, ok)
}

/// One line per place where a readback differs from the target, phone text made harmless.
pub fn difference(found: &[Mismatch]) -> Vec<String> {
    found
        .iter()
        .map(|m| {
            let at = match m.at {
                Site::TopLevel => "The Home Screen's form".to_owned(),
                Site::Grid => "The grid".to_owned(),
                Site::Dock => "The dock".to_owned(),
                Site::Page(n) => format!("Page {}", n + 1),
                Site::PageCount { expected, actual } => {
                    format!("The page count ({expected} written, {actual} on the phone)")
                }
            };
            let mut line = if m.expected.is_empty() && m.actual.is_empty() {
                format!("{at} differs.")
            } else {
                format!(
                    "{at}: tidy wrote [{}], the phone shows [{}].",
                    keys(&m.expected),
                    keys(&m.actual)
                )
            };
            if let Some(h) = m.hint {
                let _ = write!(line, " Likely cause: {}.", hint(h));
            }
            line
        })
        .collect()
}

fn keys(list: &[CanonKey]) -> String {
    list.iter()
        .map(|k| match k {
            CanonKey::Folder { name, .. } => format!("folder \"{}\"", clean(name.reveal())),
            CanonKey::Widget { id, .. } => clean(id.as_str()),
            CanonKey::Opaque { id, .. } | CanonKey::Other { id, .. } => clean(&item_ref(id)),
            CanonKey::Exact(_) => "(items tidy does not model)".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn hint(h: PitfallHint) -> &'static str {
    match h {
        PitfallHint::LibraryAppsAppended => "the phone added apps from the App Library",
        PitfallHint::FolderVanished => "a folder tidy wrote is gone",
        PitfallHint::WebItemReturned => "a web clip tidy left out came back",
        PitfallHint::HelperDropped => "an app new to the Home Screen is missing",
        PitfallHint::PagesTruncated => "the phone kept only the first pages",
        PitfallHint::GapsClosedOnPinnedPage => "the phone closed the gaps of a pinned page",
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
            "The phone shows neither the old layout nor the new one. tidy sent nothing more."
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

    fn changed() -> Outcome {
        Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed))
    }

    fn swapped() -> Mismatch {
        let app = |id: &str| CanonKey::Other {
            kind: tidy_core::KindTag::App,
            id: tidy_core::ItemId::Display(tidy_core::DisplayId::parse(id).unwrap()),
        };
        Mismatch {
            at: Site::Page(0),
            expected: vec![app("app.a"), app("app.b")],
            actual: vec![app("app.b"), app("app.\u{1b}c")],
            hint: Some(PitfallHint::GapsClosedOnPinnedPage),
        }
    }

    #[test]
    fn a_changed_write_names_the_restore_only_when_its_offer_is_open() {
        let (open, ok) = ended(&changed(), &[swapped()], true);
        assert!(!ok);
        assert!(
            open.contains("Run `tidy restore` to undo the write."),
            "{open}"
        );
        assert!(!open.contains("stays open"), "{open}");

        let (pending, ok) = ended(&changed(), &[swapped()], false);
        assert!(!ok);
        assert!(!pending.contains("Run `tidy restore`"), "{pending}");
        assert!(pending.contains("The write stays open"), "{pending}");
    }

    #[test]
    fn a_changed_write_shows_the_difference() {
        let (text, _) = ended(&changed(), &[swapped()], true);
        assert!(
            text.contains(
                "Page 1: tidy wrote [app.a, app.b], the phone shows [app.b, app.?c]. Likely \
                 cause: the phone closed the gaps of a pinned page."
            ),
            "{text}"
        );
        // Another outcome adds nothing.
        let (verified, ok) = ended(&Outcome::AlreadyApplied, &[swapped()], true);
        assert!(ok);
        assert!(!verified.contains("Page 1"), "{verified}");
        assert!(!verified.contains("tidy restore"), "{verified}");
    }

    #[test]
    fn a_message_keeps_its_line_breaks() {
        assert_eq!(clean_message("a\nb\u{7}"), "a\nb?");
    }
}
