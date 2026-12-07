//! The text of an item id that the tools print and take (O§9), shared by the context.

use std::fmt;
use std::fmt::Write as _;

use crate::id::ItemId;
use crate::layout::Layout;

use super::resolve::items;

/// An item reference: the display id as it is, `folder:<n>` for a folder, or `anon:<32 hex
/// digits>` for an item without a usable display id. O§9 `ItemRef`, the form `read_layout` prints.
///
/// A reference is scoped to one revision of the layout: folder numbers and anon ids are session
/// numbers, and a read can number identical items again. It never parses back on its own: a
/// display id may be spelled `folder:3`. [`ItemRef::resolve`] scans the layout it was printed from
/// and refuses a reference that two items print alike.
///
/// Private text: `Debug` shows the length only.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(transparent)]
pub struct ItemRef(String);

/// Why a reference names no single item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ItemRefError {
    #[error("no item of the layout has this reference")]
    NotFound,
    /// Two items print this reference (a display id spelled like a folder or an anon id).
    #[error("more than one item of the layout has this reference")]
    Ambiguous,
}

impl ItemRef {
    /// The reference of `id`.
    pub fn of(id: &ItemId) -> Self {
        Self(match id {
            ItemId::Display(d) => d.as_str().to_owned(),
            ItemId::Folder(k) => format!("folder:{}", k.get()),
            ItemId::Anon(a) => a.as_bytes().iter().fold(String::from("anon:"), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            }),
        })
    }

    /// A reference as a tool received it. Not checked: [`ItemRef::resolve`] looks it up.
    pub fn new(text: &str) -> Self {
        Self(text.to_owned())
    }

    /// The text, for program logic: encode, compare.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The one item of `layout` whose reference this is.
    pub fn resolve(&self, layout: &Layout) -> Result<ItemId, ItemRefError> {
        let mut found = None;
        for (id, _) in items(layout) {
            if Self::of(&id) == *self {
                if found.is_some() {
                    return Err(ItemRefError::Ambiguous);
                }
                found = Some(id);
            }
        }
        found.ok_or(ItemRefError::NotFound)
    }
}

impl fmt::Debug for ItemRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ItemRef(<{} bytes>)", self.0.len())
    }
}
