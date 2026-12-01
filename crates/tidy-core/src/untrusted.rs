//! Untrusted text in messages (G17).
//!
//! Names, ids and URLs come from a phone, and the phone's owner or an installed app picks them. They
//! are data. An error message that carries one must not let it break out: no control characters,
//! no quote that ends the shown text early, no unbounded length. [`shown`] makes that form.

use std::fmt::{self, Write as _};

/// Most characters of untrusted text a message shows. The rest is replaced by `…`.
pub const MAX_SHOWN: usize = 48;

/// Untrusted text for display: quoted, escaped, bounded. Made by [`shown`].
#[derive(Clone, Copy)]
pub struct Shown<'a>(&'a str);

/// `text` in a form that is safe to put in a message: wrapped in double quotes, with `"` and `\`
/// backslash-escaped, every control or non-ASCII character as `\u{..}`, and at most
/// [`MAX_SHOWN`] characters.
pub fn shown(text: &str) -> Shown<'_> {
    Shown(text)
}

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for (n, c) in self.0.chars().enumerate() {
            if n == MAX_SHOWN {
                f.write_char('…')?;
                break;
            }
            match c {
                '"' | '\\' => {
                    f.write_char('\\')?;
                    f.write_char(c)?;
                }
                ' '..='~' => f.write_char(c)?,
                other => write!(f, "\\u{{{:x}}}", u32::from(other))?,
            }
        }
        f.write_char('"')
    }
}

impl fmt::Debug for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_quoted() {
        assert_eq!(
            shown("com.example.alpha").to_string(),
            "\"com.example.alpha\""
        );
    }

    #[test]
    fn quotes_backslashes_controls_and_non_ascii_are_escaped() {
        assert_eq!(shown("a\"b\\c").to_string(), r#""a\"b\\c""#);
        assert_eq!(shown("x\ny\u{7}").to_string(), "\"x\\u{a}y\\u{7}\"");
        assert_eq!(shown("é\u{202e}").to_string(), "\"\\u{e9}\\u{202e}\"");
    }

    #[test]
    fn long_text_is_cut() {
        let long = "a".repeat(500);
        let out = shown(&long).to_string();
        assert_eq!(out.chars().count(), MAX_SHOWN + 3);
        assert!(out.ends_with("…\""));
    }

    #[test]
    fn debug_shows_the_same_text() {
        assert_eq!(format!("{:?}", shown("a\nb")), shown("a\nb").to_string());
    }
}
