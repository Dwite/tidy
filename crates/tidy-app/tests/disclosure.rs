//! Review r5 of PR 16: what a send writes that no read can check shows next to the button that
//! sends, at any window size; a result never claims more than its reads show.

mod common;

use common::{Ui, instant, verdict};
use tidy_app::demo::DemoPhone;
use tidy_app::sheet::{Sheet, Verdict};
use tidy_app::view::MIN_WINDOW;
use tidy_core::Written;

/// A Demo phone with its second page hidden, in the smallest window.
fn small_ui_with_a_hidden_page() -> Ui {
    let phone = DemoPhone::new();
    phone.edit(|d| d.state_mut().pages[1].hidden = true);
    Ui::sized(phone, false, 1.0, instant(), MIN_WINDOW)
}

/// Reverse the order of icons on pages 1 and 3, one move at a time, until the draft holds `n`
/// changes.
fn changes(ui: &mut Ui, n: usize) {
    ui.edit(|t| {
        for page in [0, 2] {
            let icons: Vec<tidy_core::ItemId> = t.draft().pages()[page]
                .tiles()
                .iter()
                .filter_map(|x| match x {
                    tidy_core::Tile::Icon(i) => Some(i.id().clone()),
                    _ => None,
                })
                .collect();
            let key = t.draft().pages()[page].key();
            for item in icons {
                if t.lines().len() >= n {
                    return;
                }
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
    });
    assert!(
        ui.rt.state.lines().len() >= n,
        "{}",
        ui.rt.state.lines().len()
    );
}

/// Open every list of the sheet past its first lines.
fn expand_all(ui: &mut Ui) {
    ui.edit(|t| {
        t.expand("difference");
        t.expand("lost");
    });
    ui.settle();
    let more: Vec<String> = ui
        .rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.ends_with("-more")))
        .filter_map(|e| e.key)
        .collect();
    assert!(more.is_empty(), "lists still folded: {more:?}");
}

/// Each part the sheet names (`unchecked`) has its line, and the line shows whole in the window.
fn disclosures_show(ui: &Ui, parts: &[Written], what: &str) {
    let unread: Vec<&Written> = parts.iter().filter(|w| !w.read_shows()).collect();
    assert_eq!(
        unread.len(),
        Written::unread().count(),
        "{what}: every unread part"
    );
    for (i, w) in unread.iter().enumerate() {
        let key = format!("unchecked-{i}");
        let e = ui.element(&key);
        assert!(
            ui.fully_visible(&key),
            "{what}: the line for {w:?} is not on screen: rect {:?}, visible {:?}",
            e.as_ref().map(|e| e.rect),
            e.as_ref().map(|e| e.visible)
        );
    }
}

/// P1-a, Apply: a hidden page and a 23-change draft at the smallest window. Every line of what
/// the write may change unseen shows next to Apply, before the click.
#[test]
fn apply_shows_what_it_cannot_check_next_to_the_button_at_the_smallest_window() {
    let mut ui = small_ui_with_a_hidden_page();
    changes(&mut ui, 23);
    ui.click("review");
    ui.settle();
    expand_all(&mut ui);
    let Sheet::Review(r) = ui.rt.state.sheet() else {
        panic!("the review is open")
    };
    assert!(r.problems.is_empty(), "the draft is valid");
    let parts = r.unchecked.clone();
    assert!(ui.fully_visible("apply"));
    disclosures_show(&ui, &parts, "Apply");
    assert_eq!(ui.phone.sends(), 0, "nothing was sent before the click");
}

/// P1-a, Restore: an offer whose difference list is long, expanded, at the smallest window.
/// Every line of what the Restore may change unseen shows next to Restore, before the click.
#[test]
fn restore_shows_what_it_cannot_check_next_to_the_button_at_the_smallest_window() {
    let mut ui = small_ui_with_a_hidden_page();
    changes(&mut ui, 23);
    ui.phone.interfere_after_send(common::reverse_first_page);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(verdict(&ui), Some(Verdict::NeedsAttention));
    ui.phone.edit(|d| d.state_mut().pages[1].hidden = true);
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        unreachable!()
    };
    assert!(
        f.differences.len() > 6,
        "a long list: {}",
        f.differences.len()
    );
    expand_all(&mut ui);
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        unreachable!()
    };
    let parts = f.unchecked.clone();
    assert!(ui.fully_visible("restore"));
    disclosures_show(&ui, &parts, "Restore");
    assert_eq!(ui.phone.sends(), 1, "the Restore is not sent yet");
}

/// All the words of the open sheet, in lower case.
fn sheet_words(ui: &Ui) -> String {
    ui.rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text.or(e.label))
        .collect::<Vec<_>>()
        .join(" | ")
        .to_lowercase()
}

/// P1-b: a send that showed a hidden page, then the phone's icons went back to their old
/// places before both readbacks. Both reads match the old icons, order and grid, but the send
/// did change the phone: the sheet never says nothing changed, bounds its words to what the
/// reads show, and names what they cannot.
#[test]
fn a_sent_write_that_reads_as_before_never_says_nothing_changed() {
    let phone = DemoPhone::new();
    phone.edit(|d| d.state_mut().pages[1].hidden = true);
    let mut ui = Ui::on(phone, false);
    let mut old = None;
    ui.phone.edit(|d| old = Some(d.state().clone()));
    let old = old.expect("the phone's state");
    ui.edit(|t| common::move_many(t, 1));
    ui.phone.interfere_after_send(move |d| {
        let shown: Vec<bool> = d.state().pages.iter().map(|p| p.hidden).collect();
        *d.state_mut() = old;
        for (p, hidden) in d.state_mut().pages.iter_mut().zip(shown) {
            p.hidden = hidden;
        }
    });
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 1);
    assert_eq!(verdict(&ui), Some(Verdict::NotApplied));
    let mut revealed = false;
    ui.phone
        .edit(|d| revealed = d.state().pages.iter().all(|p| !p.hidden));
    assert!(revealed, "the send showed the hidden page");
    ui.settle();
    let words = sheet_words(&ui);
    assert!(!words.contains("nothing changed"), "{words}");
    assert!(!words.contains("kept its old"), "{words}");
    assert!(words.contains("icons, order and grid"), "{words}");
    assert!(words.contains("tidy cannot read"), "{words}");
    assert!(words.contains("hidden pages"), "{words}");
}

/// P1-b, history: Check Phone's result and a Restore's result after a send that read as before
/// claim only icons, order and grid, and name what no read shows.
#[test]
fn a_not_applied_result_claims_only_what_its_reads_show() {
    use tidy_app::sheet::{Job, Latest, finish_checked, finish_for, unchecked, with_latest};
    let o = tidy_core::Outcome::NotApplied;
    let sheets = [
        ("apply", finish_for(&o)),
        ("check", finish_checked(Some(&o), Latest::Holds, false)),
        (
            "restore",
            with_latest(finish_for(&o), &o, Latest::Holds, Job::Restore),
        ),
    ];
    for (what, f) in sheets {
        let words = format!(
            "{} {} {} {}",
            f.title,
            f.detail,
            f.result.clone().unwrap_or_default(),
            f.latest.clone().unwrap_or_default()
        )
        .to_lowercase();
        assert!(!words.contains("nothing changed"), "{what}: {words}");
        assert!(!words.contains("kept its old"), "{what}: {words}");
        assert!(
            !words.contains("home screen from before"),
            "{what}: {words}"
        );
        assert!(
            f.detail.contains("icons, order and grid"),
            "{what}: {words}"
        );
        assert!(f.detail.contains("tidy cannot read"), "{what}: {words}");
        assert_eq!(f.unchecked, unchecked(), "{what}");
    }
}

/// P2-b: the "More below" cue is in the accessibility tree only while the middle of the sheet
/// hides content under its bottom edge.
#[test]
fn the_more_below_cue_is_spoken_only_when_more_is_below() {
    let spoken = |ui: &Ui| {
        ui.rt
            .accessibility_json()
            .to_string()
            .contains("More below")
    };
    let mut ui = Ui::new();
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    ui.settle();
    assert!(ui.has("more-below"), "the cue is laid out");
    assert!(!spoken(&ui), "nothing is below a short list");

    let mut ui = Ui::on(common::phone_missing_apps(), false);
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    ui.settle();
    assert!(spoken(&ui), "a long list of refusals goes on below");
}

/// Linear light to the sRGB curve.
fn encode(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn decode(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The contrast of `fg` drawn over `bg`, blended on the sRGB curve as the window draws it.
fn contrast(fg: rune::Color, bg: rune::Color) -> f32 {
    let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let top = [fg.r, fg.g, fg.b].map(encode);
    let under = [bg.r, bg.g, bg.b].map(encode);
    let mixed = [0, 1, 2].map(|i| decode(top[i] * fg.a + under[i] * (1.0 - fg.a)));
    let (a, b) = (lum(mixed), lum([bg.r, bg.g, bg.b]));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Visual: the 11-pt line with a refusal's raw id and rule code reads at 4.5:1 or more on the
/// sheet, light and dark.
#[test]
fn a_refusal_code_reads_at_four_and_a_half_to_one() {
    for dark in [false, true] {
        let mut ui = Ui::on(common::phone_missing_apps(), dark);
        ui.edit(tidy_app::scenes::edited);
        ui.click("review");
        ui.settle();
        let code = ui.element("problem-0-code").expect("the code line");
        let card = ui.element("sheet").expect("the sheet").fill;
        let c = contrast(code.text_color.expect("a text colour"), card);
        assert!(c >= 4.5, "dark {dark}: {c:.2}:1");
    }
}

/// Visual: the review does not repeat as a warning what the line next to Apply already says
/// (gaps close, a stack's widget resets).
#[test]
fn the_review_does_not_repeat_the_disclosures_as_warnings() {
    use tidy_app::sheet::warning_text;
    use tidy_core::Warning;
    assert_eq!(warning_text(&Warning::GapsMayClose { pages: vec![] }), None);
    assert_eq!(
        warning_text(&Warning::StackSelectionMayReset { stacks: vec![] }),
        None
    );
}
