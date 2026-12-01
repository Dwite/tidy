//! Private text (G17).
//!
//! Bundle ids, display ids, widget ids, app labels, folder names, web clip URLs and titles, the
//! keys and strings of a reply, and the error text of the phone or of a parser all name the
//! phone, its owner or an installed app. Core holds each such string in a private-text type:
//! [`PrivateText`], [`BundleId`](crate::BundleId), [`DisplayId`](crate::DisplayId),
//! [`NoteKey`](crate::NoteKey) or [`Udid`](crate::Udid), or in a [`Detail`](crate::Detail) for
//! error text.
//!
//! `Debug` and `Display` of a private-text type show its kind and its length in bytes, never the
//! text. A type that holds one, at any depth, can derive `Debug` and stay free of private text.
//!
//! The text leaves in two ways, both by name:
//!
//! - `as_str` for program logic: compare, hash, encode, look up.
//! - `reveal` for text a person asks to see: the change list, a rejection the user reads, a UI
//!   label. Every place that puts private text in front of a person calls `reveal`, so a search
//!   for `reveal` finds them all.

/// Define a private-text newtype over `Arc<str>`: `Debug` and `Display` show the kind and the
/// length, `as_str` and `reveal` give the text.
macro_rules! private_text {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        ///
        /// `Debug` and `Display` show the kind and the length in bytes, never the text (G17, see
        /// [`crate::text`]). `as_str` gives the text to program logic, `reveal` to a person.
        #[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(::std::sync::Arc<str>);

        impl ::std::fmt::Debug for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                write!(f, concat!(stringify!($name), "(<{} bytes>)"), self.0.len())
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                ::std::fmt::Debug::fmt(self, f)
            }
        }

        impl $name {
            /// The text, for program logic: compare, hash, encode. Never for a message.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The text, for a person who asked to see it. The only way private text goes into
            /// text for people.
            pub fn reveal(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl ::std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

pub(crate) use private_text;

use std::sync::Arc;

private_text! {
    /// Text of the phone, of an installed app or of a user that is not an id: an app label, a
    /// folder name, a widget's `uniqueIdentifier` or `widgetIdentifier`. May be empty.
    PrivateText
}

impl PrivateText {
    pub fn new(text: impl Into<Arc<str>>) -> Self {
        Self(text.into())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<&str> for PrivateText {
    fn from(text: &str) -> Self {
        Self(Arc::from(text))
    }
}

impl From<String> for PrivateText {
    fn from(text: String) -> Self {
        Self(Arc::from(text))
    }
}

impl From<Arc<str>> for PrivateText {
    fn from(text: Arc<str>) -> Self {
        Self(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_show_kind_and_length_only() {
        let t = PrivateText::from("Secret Folder");
        assert_eq!(format!("{t:?}"), "PrivateText(<13 bytes>)");
        assert_eq!(format!("{t}"), "PrivateText(<13 bytes>)");
        assert_eq!(format!("{t:#?}"), "PrivateText(<13 bytes>)");
        assert_eq!(t.reveal(), "Secret Folder");
        assert_eq!(t.as_str(), "Secret Folder");
    }
}
