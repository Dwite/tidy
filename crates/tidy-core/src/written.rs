//! What one `setIconState` send writes on the phone, part by part, and whether a read shows
//! each part (review r4 of PR 16).
//!
//! A decision binds a [`PhoneRead`](crate::PhoneRead): the content of the Home Screen reply and
//! the grid. A send also writes parts that no reply shows, so a person can change them on the
//! phone after tidy read it and a send writes over that change unseen. The rule: every part a
//! send writes is either shown by a read ([`Written::read_shows`]), so the binding covers it, or
//! named to the person before the click, for Apply and Restore alike. A result claims only what
//! the read checked.
//!
//! [`Written::of_state_key`] and [`Written::of_item_key`] map what the payload writes to a part,
//! so a test can derive the list from the payload: a key with no part is a gap.
//!
//! A real phone's reply may or may not carry a part. [`Written::read_shows`] is true only where
//! the observation holds it by construction (the reply's icon lists, every key of every item in
//! them, and the apps on the screen). Every other part is named, whatever one phone exports, so
//! a missing field means "named, not checked", never a silent overwrite.

/// A part of the phone's Home Screen state that a send writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Written {
    /// The items of the dock and of each page, their order, and every key of each item
    /// (`buttonBar`, `iconLists`). The read is this list.
    Items,
    /// Which installed apps stay off the screen, in the App Library (`ignored`): every eligible
    /// app the screen does not hold. The read shows the screen; the engine reads the inventory
    /// again right before the send.
    Library,
    /// Where each item sits on its page: empty spots, and the pinned spots of `listMetadata`
    /// with the page ids of `listUniqueIdentifiers`. A read gives the order only (P18).
    Cells,
    /// Which pages are hidden. A read shows a hidden page as a normal one, and a send shows
    /// every page again (P20).
    HiddenPages,
    /// Which widget a stack shows. A phone need not export it, and a send can reset it (P14).
    StackChoice,
    /// The `iconModDate` of each icon. The read's content leaves it out (it is volatile), and a
    /// send can cut it to whole seconds.
    IconDates,
}

impl Written {
    /// Every part, in a fixed order.
    pub const ALL: [Self; 6] = [
        Self::Items,
        Self::Library,
        Self::Cells,
        Self::HiddenPages,
        Self::StackChoice,
        Self::IconDates,
    ];

    /// Whether a [`PhoneRead`](crate::PhoneRead) holds this part, so two reads that are equal
    /// prove it did not change.
    pub const fn read_shows(self) -> bool {
        match self {
            Self::Items | Self::Library => true,
            Self::Cells | Self::HiddenPages | Self::StackChoice | Self::IconDates => false,
        }
    }

    /// The parts no read shows: a sheet names each before a send, and a result claims none.
    pub fn unread() -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().filter(|w| !w.read_shows())
    }

    /// The part a top-level key of the icon state writes. `None` for a key tidy does not know:
    /// a test treats that as a gap.
    pub fn of_state_key(key: &str) -> Option<Self> {
        match key {
            "buttonBar" | "iconLists" => Some(Self::Items),
            "ignored" => Some(Self::Library),
            "listUniqueIdentifiers" | "listMetadata" => Some(Self::Cells),
            _ => None,
        }
    }

    /// The part a key of an item writes when the payload adds it or gives it a value the read
    /// did not have. A key the item had with the same value is the read's own ([`Self::Items`]).
    /// `None` for a key the payload is not known to add or change.
    pub fn of_item_key(key: &str) -> Option<Self> {
        match key {
            // A folder rebuilt (P5) and a single widget's id from its read selection (P12).
            "iconLists" | "listType" | "displayName" | "uniqueIdentifier" => Some(Self::Items),
            "iconModDate" => Some(Self::IconDates),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Written;

    #[test]
    fn the_unread_parts_are_the_ones_a_sheet_names() {
        let unread: Vec<Written> = Written::unread().collect();
        assert_eq!(
            unread,
            [
                Written::Cells,
                Written::HiddenPages,
                Written::StackChoice,
                Written::IconDates
            ]
        );
        assert_eq!(Written::of_state_key("listMetadata"), Some(Written::Cells));
        assert_eq!(Written::of_state_key("somethingNew"), None);
        assert_eq!(Written::of_item_key("bundleVersion"), None);
    }
}
