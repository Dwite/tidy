//! Named states for `--scene`, for screenshots and demos. Each one edits the Demo phone the way
//! a person would.

use tidy_core::{Container, ItemId, Place, Tile};

use crate::state::Tidy;

/// The first icon of a page.
fn icon_of(tidy: &Tidy, page: usize, n: usize) -> Option<ItemId> {
    tidy.draft()
        .pages()
        .get(page)?
        .tiles()
        .iter()
        .filter_map(|t| match t {
            Tile::Icon(i) => Some(i.id().clone()),
            _ => None,
        })
        .nth(n)
}

fn move_to(tidy: &mut Tidy, item: &ItemId, page: usize, index: usize) {
    let Some(key) = tidy.draft().pages().get(page).map(|p| p.key()) else {
        return;
    };
    tidy.edit(|session| {
        let _ = session.move_item(
            item,
            Place {
                container: Container::Page(key),
                index,
            },
        );
    });
}

/// Three edits: a move to another page, a reorder, and a new folder.
pub fn edited(tidy: &mut Tidy) {
    if let Some(a) = icon_of(tidy, 0, 0) {
        move_to(tidy, &a, 2, 0);
    }
    if let Some(b) = icon_of(tidy, 0, 5) {
        move_to(tidy, &b, 0, 1);
    }
    if let (Some(c), Some(d)) = (icon_of(tidy, 0, 3), icon_of(tidy, 0, 4)) {
        tidy.edit(|session| {
            let _ = session.create_folder(&c, &d, "Capture");
        });
    }
}

/// The sheet open on the change list.
pub fn review(tidy: &mut Tidy) {
    edited(tidy);
    tidy.review();
}

/// A scene: a name and the edit that sets it up.
pub type Scene = (&'static str, fn(&mut Tidy));

pub const SCENES: &[Scene] = &[("edited", edited), ("review", review)];
