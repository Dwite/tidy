//! Branded identifiers (O§2.1). Only the ones PR 1 needs.
//!
//! Fields are private. Constructors validate, so a value of these types is always well formed.
//!
//! [`BundleId`] and [`DisplayId`] are private text ([`crate::text`]). What holds, and what the
//! `canary` test checks on every public operation of core:
//!
//! - `Debug` (`{:?}`, `{:#?}`) and `Display` of an id print its kind and its length in bytes,
//!   such as `DisplayId(<17 bytes>)`, never the id. So does every type that holds one, at any
//!   depth, through a derived or a hand-written `Debug`: [`ItemId`], the layout types, the
//!   canonical keys, the change list, the verdicts, the violations and the errors.
//! - The other text of the phone is private text too, or a [`Detail`](crate::Detail) in an
//!   error, and prints the same way; a raw dictionary prints every key by its length and every
//!   value by its kind and size.
//! - The id leaves only by name: `as_str` for program logic (compare, hash, encode) and
//!   `reveal` for text a person asked to see ([`ChangeSet::describe`](crate::ChangeSet::describe),
//!   [`Violation::reveal`](crate::Violation::reveal)).
//!
//! The ids without text ([`FolderKey`], [`PageKey`], [`AnonId`], [`Cell`]) are session numbers
//! or hashes and print as they are.

use std::num::NonZeroU32;
use std::sync::Arc;

/// A string id was empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("identifier must not be empty")]
pub struct EmptyId;

macro_rules! str_id {
    ($(#[$meta:meta])* $name:ident) => {
        crate::text::private_text! {
            $(#[$meta])*
            $name
        }

        impl $name {
            /// Parse an id. Rejects the empty string.
            pub fn parse(s: &str) -> Result<Self, EmptyId> {
                if s.is_empty() {
                    Err(EmptyId)
                } else {
                    Ok(Self(Arc::from(s)))
                }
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

    /// A key for a unit test. Only the allocator makes keys: no stored form holds one.
    #[cfg(test)]
    pub(crate) fn for_test(n: u32) -> Option<Self> {
        NonZeroU32::new(n).map(Self)
    }
}

/// Session-local page identity. A read carries no page id (spec §2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageKey(NonZeroU32);

impl PageKey {
    pub fn get(self) -> u32 {
        self.0.get()
    }

    /// A key for a unit test. Only the allocator makes keys: no stored form holds one.
    #[cfg(test)]
    pub(crate) fn for_test(n: u32) -> Option<Self> {
        NonZeroU32::new(n).map(Self)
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

/// A session handed out every page key or every folder key there is (`u32::MAX` of one kind).
///
/// The session cannot make another page or folder. Reads and edits that need one fail with this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("this session has no {0:?} keys left")]
pub struct KeysExhausted(pub KeyKind);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Page,
    Folder,
}

/// Hands out fresh [`FolderKey`] and [`PageKey`] values. Keys are never reused within one allocator.
///
/// Crate-private: a [`Session`](crate::Session) owns the only allocator of a session, so no
/// caller can make a second one that hands out the same keys again.
///
/// Keys count up from 1 to `u32::MAX`. After that the kind is exhausted and every request fails
/// with [`KeysExhausted`]. It never repeats a key.
///
/// `Clone` lets a session try a read on a copy and keep exactly one of the two: the copy on
/// success, the original on failure.
#[derive(Clone, Debug)]
pub(crate) struct KeyAlloc {
    /// The next key of each kind. `None` once `u32::MAX` was handed out.
    next_folder: Option<NonZeroU32>,
    next_page: Option<NonZeroU32>,
}

fn take(next: &mut Option<NonZeroU32>, kind: KeyKind) -> Result<NonZeroU32, KeysExhausted> {
    let n = next.ok_or(KeysExhausted(kind))?;
    *next = n.checked_add(1);
    Ok(n)
}

impl KeyAlloc {
    pub(crate) fn new() -> Self {
        Self {
            next_folder: Some(NonZeroU32::MIN),
            next_page: Some(NonZeroU32::MIN),
        }
    }

    /// An allocator whose next key of both kinds is `n`.
    #[cfg(test)]
    pub(crate) fn starting_at(n: NonZeroU32) -> Self {
        Self {
            next_folder: Some(n),
            next_page: Some(n),
        }
    }

    pub(crate) fn folder(&mut self) -> Result<FolderKey, KeysExhausted> {
        take(&mut self.next_folder, KeyKind::Folder).map(FolderKey)
    }

    pub(crate) fn page(&mut self) -> Result<PageKey, KeysExhausted> {
        take(&mut self.next_page, KeyKind::Page).map(PageKey)
    }

    /// Run `f` on a copy of the allocator, and keep the copy only when `f` succeeds. A read or
    /// an edit that fails then hands out no key: its keys are in no layout, and the next
    /// request gets them.
    pub(crate) fn attempt<T, E>(
        &mut self,
        f: impl FnOnce(&mut KeyAlloc) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut copy = KeyAlloc {
            next_folder: self.next_folder,
            next_page: self.next_page,
        };
        let out = f(&mut copy)?;
        *self = copy;
        Ok(out)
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
        assert_eq!(a.folder().unwrap().get(), 1);
        assert_eq!(a.folder().unwrap().get(), 2);
        assert_eq!(a.page().unwrap().get(), 1);
    }

    #[test]
    fn alloc_never_repeats_the_last_key() {
        let mut a = KeyAlloc::starting_at(NonZeroU32::MAX);
        assert_eq!(a.folder().unwrap().get(), u32::MAX);
        assert_eq!(a.folder(), Err(KeysExhausted(KeyKind::Folder)));
        assert_eq!(a.folder(), Err(KeysExhausted(KeyKind::Folder)));
        assert_eq!(a.page().unwrap().get(), u32::MAX);
        assert_eq!(a.page(), Err(KeysExhausted(KeyKind::Page)));
    }

    #[test]
    fn a_failed_attempt_hands_out_no_key() {
        let mut a = KeyAlloc::starting_at(NonZeroU32::MAX);
        let r: Result<(), KeysExhausted> = a.attempt(|k| {
            k.page()?;
            k.page()?;
            Ok(())
        });
        assert_eq!(r, Err(KeysExhausted(KeyKind::Page)));
        assert_eq!(a.page().unwrap().get(), u32::MAX);
        let kept = a.attempt(KeyAlloc::folder).unwrap();
        assert_eq!(kept.get(), u32::MAX);
        assert_eq!(a.folder(), Err(KeysExhausted(KeyKind::Folder)));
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
