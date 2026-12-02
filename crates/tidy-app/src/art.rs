//! Placeholder icon art (O§12, "Icon pipeline"): a coloured rounded square with the app's
//! initials. The colour and the second tone come from a hash of the item's id, so an icon looks
//! the same on every run and on every Mac. Demo icons are always these; a real phone's icons
//! replace them one by one as the icon fetch lands, and these stay for what has none (widgets,
//! offloaded apps).
//!
//! The art never carries a real app's artwork.

use std::collections::HashMap;
use std::sync::Arc;

use tidy_core::ItemId;

/// What an icon looks like, in numbers: [`crate::view`] turns it into colours.
#[derive(Clone, PartialEq)]
pub struct IconArt {
    /// Hue of the top tone, in degrees.
    pub hue: f32,
    /// Hue of the bottom tone: a step away, so the gradient has direction.
    pub hue_end: f32,
    /// Lightness of the top tone, 0.70 to 0.82.
    pub light: f32,
    /// One to two letters.
    pub initials: Arc<str>,
}

/// The initials are letters of an app's name (G17): `Debug` shows how many, not which.
impl std::fmt::Debug for IconArt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IconArt")
            .field("hue", &self.hue)
            .field("hue_end", &self.hue_end)
            .field("light", &self.light)
            .field("initials", &format_args!("<{} bytes>", self.initials.len()))
            .finish()
    }
}

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The letters an icon shows: the initials of the first two words, or the first two letters of
/// one word.
#[must_use]
pub fn initials(label: &str) -> String {
    let words: Vec<&str> = label.split_whitespace().collect();
    let mut out = String::new();
    match words.as_slice() {
        [] => out.push('?'),
        [one] => {
            let mut letters = one.chars().filter(|c| c.is_alphanumeric());
            if let Some(first) = letters.next() {
                out.extend(first.to_uppercase());
            }
            if let Some(second) = letters.next() {
                out.extend(second.to_lowercase());
            }
        }
        [first, second, ..] => {
            for word in [first, second] {
                if let Some(c) = word.chars().find(|c| c.is_alphanumeric()) {
                    out.extend(c.to_uppercase());
                }
            }
        }
    }
    if out.is_empty() { "?".to_owned() } else { out }
}

impl IconArt {
    /// The art of the item `key` labelled `label`. Pure.
    #[must_use]
    pub fn new(key: &str, label: &str) -> Self {
        let h = fnv1a(key);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a hash split into a few small steps"
        )]
        let (hue, step, light) = (
            (h % 360) as f32,
            24.0 + ((h >> 12) % 40) as f32,
            0.70 + ((h >> 24) % 13) as f32 / 100.0,
        );
        Self {
            hue,
            hue_end: (hue + step) % 360.0,
            light,
            initials: initials(label).into(),
        }
    }
}

/// The art of the items on screen. Bounded: it never holds more than [`IconCache::LIMIT`]
/// entries, and a new phone clears it.
#[derive(Default)]
pub struct IconCache {
    art: HashMap<ItemId, IconArt>,
}

impl IconCache {
    pub const LIMIT: usize = 2048;

    /// The art of `id`, made on first use.
    pub fn get(&mut self, id: &ItemId, key: &str, label: &str) -> &IconArt {
        if self.art.len() >= Self::LIMIT && !self.art.contains_key(id) {
            self.art.clear();
        }
        self.art
            .entry(id.clone())
            .or_insert_with(|| IconArt::new(key, label))
    }

    /// The art of `id` if it was made.
    #[must_use]
    pub fn peek(&self, id: &ItemId) -> Option<&IconArt> {
        self.art.get(id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.art.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.art.is_empty()
    }

    pub fn clear(&mut self) {
        self.art.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_of_one_and_two_words() {
        assert_eq!(initials("Notes 2"), "N2");
        assert_eq!(initials("Weather Lab"), "WL");
        assert_eq!(initials("Calls"), "Ca");
        assert_eq!(initials("  "), "?");
        assert_eq!(initials("ärger"), "Är");
    }

    #[test]
    fn art_is_a_pure_function_of_the_key() {
        let a = IconArt::new("app.tidy.demo.notes-2", "Notes 2");
        assert_eq!(a, IconArt::new("app.tidy.demo.notes-2", "Notes 2"));
        assert_ne!(
            a.hue,
            IconArt::new("app.tidy.demo.maps-atlas", "Maps Atlas").hue
        );
        assert!((0.0..360.0).contains(&a.hue) && (0.0..360.0).contains(&a.hue_end));
        assert!((0.70..=0.82).contains(&a.light));
    }

    #[test]
    fn the_cache_is_bounded() {
        let mut cache = IconCache::default();
        for n in 0..IconCache::LIMIT + 10 {
            let id = ItemId::Display(
                tidy_core::DisplayId::parse(&format!("app.tidy.demo.n{n}")).expect("an id"),
            );
            cache.get(&id, &format!("k{n}"), "Label");
        }
        assert!(cache.len() <= IconCache::LIMIT);
    }
}
