//! Branded identifiers (O§2.1). Only the ones PR 1 needs.
//!
//! Fields are private. Constructors validate, so a value of these types is always well formed.

use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

/// A string id was empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("identifier must not be empty")]
pub struct EmptyId;

macro_rules! str_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(Arc<str>);

        impl $name {
            /// Parse an id. Rejects the empty string.
            pub fn parse(s: &str) -> Result<Self, EmptyId> {
                if s.is_empty() {
                    Err(EmptyId)
                } else {
                    Ok(Self(Arc::from(s)))
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

str_id! {
    /// `CFBundleIdentifier` of an installed app, or the owner of a web app or widget.
    BundleId
}

str_id! {
    /// `displayIdentifier` of an item, else its `bundleIdentifier` (P7).
    DisplayId
}

/// Session-local folder identity. The device has no folder id (P35).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FolderKey(NonZeroU32);

impl FolderKey {
    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// Session-local page identity. A read carries no page id (spec §2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageKey(NonZeroU32);

impl PageKey {
    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// Identity of an item that has no usable display id, or whose display id repeats in one read.
///
/// 12 bytes of a content hash of the raw item, then a 4-byte occurrence index (big endian).
/// The hash does not depend on dictionary key order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnonId([u8; 16]);

impl AnonId {
    pub(crate) fn from_hash(hash: u128, occurrence: u32) -> Self {
        let h = hash.to_be_bytes();
        let mut out = [0u8; 16];
        out[..12].copy_from_slice(&h[..12]);
        out[12..].copy_from_slice(&occurrence.to_be_bytes());
        Self(out)
    }

    /// The content-hash part, shared by all occurrences of identical items.
    pub(crate) fn base(&self) -> [u8; 12] {
        let mut b = [0u8; 12];
        b.copy_from_slice(&self.0[..12]);
        b
    }

    pub(crate) fn from_base(base: [u8; 12], occurrence: u32) -> Self {
        let mut out = [0u8; 16];
        out[..12].copy_from_slice(&base);
        out[12..].copy_from_slice(&occurrence.to_be_bytes());
        Self(out)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// The occurrence index among items with the same content hash.
    pub fn occurrence(&self) -> u32 {
        u32::from_be_bytes([self.0[12], self.0[13], self.0[14], self.0[15]])
    }
}

/// Identity of any item on screen.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemId {
    Display(DisplayId),
    Folder(FolderKey),
    Anon(AnonId),
}

/// A grid cell index on one page. `cols * rows <= 32`, so a page fits in a `u32` mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Cell(u8);

impl Cell {
    /// `None` when `n >= 32`.
    pub const fn new(n: u8) -> Option<Self> {
        if n < 32 { Some(Self(n)) } else { None }
    }

    pub const fn get(self) -> u8 {
        self.0
    }
}

/// Hands out fresh [`FolderKey`] and [`PageKey`] values. Keys are never reused within one allocator.
///
/// Keys count up from 1. After `u32::MAX` allocations the counter saturates. That is 4 billion
/// reads of one phone in a single process, so the case is documented and not handled.
#[derive(Clone, Debug)]
pub struct KeyAlloc {
    next_folder: u32,
    next_page: u32,
}

impl Default for KeyAlloc {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyAlloc {
    pub fn new() -> Self {
        Self {
            next_folder: 1,
            next_page: 1,
        }
    }

    pub fn folder(&mut self) -> FolderKey {
        let n = self.next_folder;
        self.next_folder = n.saturating_add(1);
        FolderKey(NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN))
    }

    pub fn page(&mut self) -> PageKey {
        let n = self.next_page;
        self.next_page = n.saturating_add(1);
        PageKey(NonZeroU32::new(n).unwrap_or(NonZeroU32::MIN))
    }

    /// Make sure later keys are larger than `key`. Used when a previous layout came from
    /// another allocator, so a fresh key can never collide with a reused one.
    pub(crate) fn reserve_folder(&mut self, key: FolderKey) {
        self.next_folder = self.next_folder.max(key.get().saturating_add(1));
    }

    pub(crate) fn reserve_page(&mut self, key: PageKey) {
        self.next_page = self.next_page.max(key.get().saturating_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_ids_are_rejected() {
        assert_eq!(BundleId::parse(""), Err(EmptyId));
        assert_eq!(
            DisplayId::parse("com.example.alpha").unwrap().as_str(),
            "com.example.alpha"
        );
    }

    #[test]
    fn alloc_counts_up_from_one() {
        let mut a = KeyAlloc::new();
        assert_eq!(a.folder().get(), 1);
        assert_eq!(a.folder().get(), 2);
        assert_eq!(a.page().get(), 1);
    }

    #[test]
    fn reserve_moves_counter_past_key() {
        let mut a = KeyAlloc::new();
        let mut b = KeyAlloc::new();
        let _ = b.folder();
        let k = b.folder();
        a.reserve_folder(k);
        assert!(a.folder().get() > k.get());
    }

    #[test]
    fn cell_is_bounded() {
        assert!(Cell::new(31).is_some());
        assert!(Cell::new(32).is_none());
    }

    #[test]
    fn anon_id_keeps_occurrence() {
        let a = AnonId::from_hash(7, 0);
        let b = AnonId::from_hash(7, 3);
        assert_ne!(a, b);
        assert_eq!(b.occurrence(), 3);
    }
}
