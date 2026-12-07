//! The layout file against the Demo phone: parsing, and the edits that turn the phone's layout
//! into the file's. Nothing here writes: a plan is a draft in memory.

use std::sync::Arc;

use tidy_cli::layout_file::{LayoutFile, PlanError, export, item_ref, plan};
use tidy_cli::phone::SimPhone;
use tidy_core::{Device, DockTile, Session, Tile, diff};
use tidy_engine::tools::DEFAULT_TTL;
use tidy_engine::{ApprovalQueue, MemStore, ModelTools};

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime")
        .block_on(f)
}

/// The Demo phone's layout as a layout file: what `tidy read --format toml` prints.
fn seed_file() -> String {
    let phone = Arc::new(SimPhone::in_memory());
    let tools = ModelTools::new(
        phone,
        Arc::new(MemStore::new()),
        ApprovalQueue::new(DEFAULT_TTL),
    );
    export(&block_on(tools.read_layout()).expect("a read"))
}

fn session() -> Session {
    let phone = SimPhone::in_memory();
    block_on(async {
        let grid = phone.read_grid().await.expect("a grid");
        let reply = phone.read_icon_state().await.expect("a read");
        Session::read(&reply, Arc::new(grid), phone.looks())
            .expect("a layout")
            .0
    })
}

/// Plan `text` on the Demo phone's layout: the draft, or why the file does not fit.
fn planned(text: &str) -> Result<Session, PlanError> {
    let file = LayoutFile::parse(text).expect("a layout file");
    let mut s = session();
    plan(&mut s, &file).map(|()| s)
}

/// Ids of each page's tiles, by the text `tidy read` prints.
fn pages(s: &Session) -> Vec<Vec<String>> {
    s.layout()
        .pages()
        .iter()
        .map(|p| p.tiles().iter().map(|t| item_ref(&t.id())).collect())
        .collect()
}

const MAPS: &str = "app.tidy.demo.maps-atlas";
const NOTES: &str = "app.tidy.demo.notes-2";

#[test]
fn the_layout_of_a_phone_planned_on_it_changes_nothing() {
    let s = planned(&seed_file()).expect("fits");
    assert!(diff(s.base(), s.layout()).is_empty());
    assert_eq!(s.layout(), s.base());
}

#[test]
fn parsing_refuses_what_it_cannot_use() {
    for (text, word) in [
        ("version = 2\n[[page]]\nitems = [\"a\"]", "version 2"),
        ("version = 1", "no page and no dock"),
        ("version = 1\n[[page]]\nitems = []", "no items"),
        (
            "version = 1\n[[page]]\nitems = [\"a\", \"a\"]",
            "listed twice",
        ),
        (
            "version = 1\n[[page]]\nitems = [{ folder = \"F\", pages = [[]] }]",
            "no items",
        ),
        ("version = 1\nbogus = 1\n[[page]]\nitems = [\"a\"]", "bogus"),
        (
            "version = 1\nunlisted = \"drop\"\n[[page]]\nitems = [\"a\"]",
            "unlisted",
        ),
        ("not toml [", "not valid"),
        // An inline entry takes the keys of one form and nothing else.
        (
            "version = 1\n[[page]]\nitems = [{ widget = \"x\", bogus = 1 }]",
            "unknown field `bogus`",
        ),
        (
            "version = 1\n[[page]]\nitems = [{ folder = \"F\", pages = [[\"a\", \"b\"]], pins = 3 }]",
            "unknown field `pins`",
        ),
        (
            "version = 1\n[[page]]\nitems = [{ widget = \"x\", folder = \"F\", pages = [[\"a\"]] }]",
            "not both",
        ),
        (
            "version = 1\n[[page]]\nitems = [{ widget = \"x\", folder = \"F\" }]",
            "not both",
        ),
        (
            "version = 1\n[[page]]\nitems = [{ folder = \"F\" }]",
            "missing field `pages`",
        ),
        (
            "version = 1\n[[page]]\nitems = [{ pages = [[\"a\"]] }]",
            "missing field `folder`",
        ),
        ("version = 1\n[[page]]\nitems = [{}]", "empty entry"),
        ("version = 1\n[[page]]\nitems = [3]", "an item id"),
    ] {
        let e = LayoutFile::parse(text).expect_err(text).to_string();
        assert!(e.contains(word), "{text:?}: {e}");
    }
}

#[test]
fn each_entry_form_reads_as_itself() {
    use tidy_cli::layout_file::Entry;
    let file = LayoutFile::parse(
        "version = 1\n[[page]]\nitems = [\"a\", { widget = \"w\" }, \
         { pages = [[\"b\", \"c\"]], folder = \"F\" }]",
    )
    .expect("parses");
    assert_eq!(
        file.page[0].items,
        [
            Entry::Id("a".to_owned()),
            Entry::Widget {
                widget: "w".to_owned()
            },
            Entry::Folder {
                folder: "F".to_owned(),
                pages: vec![vec!["b".to_owned(), "c".to_owned()]]
            },
        ]
    );
}

#[test]
fn an_item_moves_between_pages_and_a_page_is_added() {
    // Notes goes to the end of page 3; Maps to a new page 5 of its own.
    let text = seed_file()
        .replace(&format!("  \"{NOTES}\",\n"), "")
        .replace(&format!("  \"{MAPS}\",\n"), "")
        .replace(
            "  \"app.tidy.demo.sketchbook\",\n",
            &format!("  \"app.tidy.demo.sketchbook\",\n  \"{NOTES}\",\n"),
        )
        + &format!("\n[[page]]\nitems = [\"{MAPS}\"]\n");
    let s = planned(&text).expect("fits");
    let p = pages(&s);
    assert_eq!(p.len(), 5);
    assert_eq!(p[4], [MAPS]);
    assert_eq!(p[2].last().map(String::as_str), Some(NOTES));
    assert!(!p[0].iter().any(|i| i == NOTES || i == MAPS));
}

#[test]
fn a_swap_between_two_pages_goes_through_a_full_page() {
    // Page 1 holds 17 tiles and page 3 holds 19, of 24 cells. Eight tiles of each swap places:
    // page 1 is over 24 for a moment, so the plan sends one tile to the end first, and on to its
    // place.
    let before = pages(&session());
    let plain = |page: &[String]| -> Vec<String> {
        page.iter()
            .filter(|i| !i.starts_with("folder:"))
            .take(8)
            .cloned()
            .collect()
    };
    let (a, b) = (plain(&before[2]), plain(&before[0]));
    let mut text = seed_file();
    for (n, (x, y)) in a.iter().zip(&b).enumerate() {
        text = text
            .replace(&format!("\"{x}\""), &format!("\"@{n}\""))
            .replace(&format!("\"{y}\""), &format!("\"{x}\""))
            .replace(&format!("\"@{n}\""), &format!("\"{y}\""));
    }
    let s = planned(&text).expect("the swap fits");
    let after = pages(&s);
    assert_eq!(after.len(), before.len());
    assert_eq!(after[0].len(), before[0].len());
    assert_eq!(after[2].len(), before[2].len());
    for (x, y) in a.iter().zip(&b) {
        assert!(after[0].contains(x), "{x} is on page 1");
        assert!(after[2].contains(y), "{y} is on page 3");
    }
    // Each page is in the order of the file.
    let file = LayoutFile::parse(&text).unwrap();
    for (page, spec) in after.iter().zip(&file.page) {
        let plain_ids: Vec<&str> = spec
            .items
            .iter()
            .filter_map(|e| match e {
                tidy_cli::layout_file::Entry::Id(id) => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let got: Vec<&str> = page
            .iter()
            .map(String::as_str)
            .filter(|i| plain_ids.contains(i))
            .collect();
        assert_eq!(got, plain_ids);
    }
}

#[test]
fn an_item_the_file_leaves_out_is_named_unless_the_file_says_what_to_do() {
    let text = seed_file().replace(&format!("  \"{NOTES}\",\n"), "");
    let e = planned(&text).expect_err("notes is unlisted").to_string();
    assert!(e.contains(NOTES) && e.contains("unlisted"), "{e}");

    // `library`: the app leaves the Home Screen.
    let s = planned(&text.replace("unlisted = \"error\"", "unlisted = \"library\"")).unwrap();
    assert!(!pages(&s).concat().iter().any(|i| i == NOTES));

    // `keep-end`: it stays, after the listed items of its page.
    let s = planned(&text.replace("unlisted = \"error\"", "unlisted = \"keep-end\"")).unwrap();
    assert_eq!(pages(&s)[0].last().map(String::as_str), Some(NOTES));
}

#[test]
fn a_web_clip_or_a_widget_is_never_left_out() {
    let clip = "A1B2C3D4E5F60718";
    let text = seed_file()
        .replace(&format!("  \"{clip}\",\n"), "")
        .replace("unlisted = \"error\"", "unlisted = \"library\"");
    let e = planned(&text)
        .expect_err("a web clip stays listed")
        .to_string();
    assert!(e.contains("not apps") && e.contains(clip), "{e}");
}

#[test]
fn a_name_that_is_not_on_the_phone_is_refused_and_quoted() {
    // TOML writes the escape character as `\u001b`.
    let text = seed_file().replace(MAPS, "app.tidy.demo.\\u001b[31mmissing");
    let e = planned(&text).expect_err("no such item").to_string();
    assert!(!e.contains('\u{1b}'), "{e:?}");
    assert!(e.contains("missing"), "{e}");
    // A folder is listed by name, not by the id `folder:1`.
    let e = planned(&seed_file().replace(MAPS, "folder:1"))
        .expect_err("a folder by id")
        .to_string();
    assert!(e.contains("is a folder"), "{e}");
}

#[test]
fn folders_are_found_by_name_and_new_ones_need_two_items() {
    // The Work folder gets a fifth item; a new folder takes two apps from page 3.
    let text = seed_file()
        .replace(&format!("  \"{MAPS}\",\n"), "")
        .replace(
            "\"app.tidy.demo.sheets-grid\"]]",
            &format!("\"app.tidy.demo.sheets-grid\", \"{MAPS}\"]]"),
        );
    let s = planned(&text).expect("fits");
    let work = s
        .layout()
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find_map(|t| match t {
            Tile::Folder(f) => (f.icons().count() == 5).then_some(f),
            _ => None,
        })
        .expect("Work has five items");
    assert!(work.icons().any(|i| item_ref(i.id()) == MAPS));

    let one = seed_file().replace(
        "  \"app.tidy.demo.voice-memo\",\n",
        "  { folder = \"Solo\", pages = [[\"app.tidy.demo.voice-memo\"]] },\n",
    );
    let e = planned(&one).expect_err("one item").to_string();
    assert!(e.contains("at least 2"), "{e}");
}

#[test]
fn the_dock_is_listed_or_left_alone() {
    // Without `dock`, the dock stays.
    let without: String = seed_file()
        .split("\n[[page]]")
        .enumerate()
        .map(|(i, part)| {
            if i == 0 {
                "version = 1\nunlisted = \"error\"\n".to_owned()
            } else {
                format!("\n[[page]]{part}")
            }
        })
        .collect();
    let s = planned(&without).expect("fits");
    assert_eq!(s.layout().dock(), s.base().dock());

    // With it, two icons trade places.
    let text = seed_file().replace(
        "  \"app.tidy.demo.calls\",\n  \"app.tidy.demo.chat\",",
        "  \"app.tidy.demo.chat\",\n  \"app.tidy.demo.calls\",",
    );
    let s = planned(&text).expect("fits");
    let dock: Vec<String> = s
        .layout()
        .dock()
        .iter()
        .map(|t| match t {
            DockTile::Icon(i) => item_ref(i.id()),
            DockTile::Folder(f) => item_ref(&f.id()),
        })
        .collect();
    assert_eq!(dock[0], "app.tidy.demo.chat");
    assert_eq!(dock[1], "app.tidy.demo.calls");
}

#[test]
fn pins_are_set_from_the_file() {
    let text = seed_file().replace(
        "[[page]]\nitems = [\n  \"app.tidy.demo.notes-2\",",
        "[[page]]\npins = { \"app.tidy.demo.notes-2\" = 5 }\nitems = [\n  \"app.tidy.demo.notes-2\",",
    );
    // `pins` must come after `items` in the table? TOML does not care about order.
    let s = planned(&text).expect("fits");
    let page = &s.layout().pages()[0];
    let notes = page
        .tiles()
        .iter()
        .find(|t| item_ref(&t.id()) == NOTES)
        .unwrap();
    assert_eq!(
        page.pins().get(&notes.id()).map(tidy_core::Cell::get),
        Some(5)
    );

    // A pin on an item the page does not list is refused.
    let bad = seed_file().replace(
        "[[page]]\nitems = [\n  \"app.tidy.demo.notes-2\",",
        "[[page]]\npins = { \"app.tidy.demo.audio-shelf\" = 5 }\nitems = [\n  \"app.tidy.demo.notes-2\",",
    );
    let e = planned(&bad).expect_err("not on that page").to_string();
    assert!(e.contains("does not list"), "{e}");
}
