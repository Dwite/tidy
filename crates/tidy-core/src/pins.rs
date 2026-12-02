//! The pin book (G12, C§4): the pins tidy sent to one phone, by page content.
//!
//! A read never shows pins or gaps (P18), so the editor cannot learn them from the phone. The
//! book records the pins a draft carried when a write of it landed. Writes carry no pins unless
//! the draft pins (user decision 2026-12-01): the book records only what the user or the draft
//! set, never every icon.
//!
//! - One book per UDID. Its text names the UDID, and [`PinBook::decode`] refuses a book of
//!   another phone.
//! - An entry keys on the grid it was written on ([`GridDigest`]) and on the page's content
//!   signature: the fingerprint of the page's canonical keys in screen order. A pinned draft
//!   page and the read of it (in cell order, P19) give the same signature. A cell means
//!   something on its grid only: an entry of another grid is never reattached, and while the
//!   book holds one, no layout is settled.
//! - [`PinBook::reattach`] gives pins back to a page of a read only when exactly one page of the
//!   read has the entry's signature. Two pages with one signature get nothing.
//! - An entry is known or unknown. Unknown means a write with these pins may or may not have
//!   landed (a pin-only change with an uncertain send, G13, or an apply cut short). Before a
//!   send, every entry and every page of the target, pinned or not, is unknown. Unknown pins
//!   are never reattached, and while the book holds an unknown entry, no layout is settled.
//! - A corrupt book or an older format blocks writes. A human checks the phone and keeps the
//!   old book as evidence. See [`PinBookError`].
//!
//! The text holds display ids (app ids), so the engine keeps it in a private file. `Debug`
//! shows counts only.

use std::collections::BTreeMap;
use std::fmt;

use sha2::{Digest, Sha256};

use crate::canon::{Fingerprint, non_empty, page_fingerprint};
use crate::device::Udid;
use crate::id::{Cell, DisplayId, ItemId, PageKey};
use crate::layout::{GridDigest, Layout};

/// The pins of one page: display ids and cells, sorted by id.
pub type PagePins = Vec<(DisplayId, Cell)>;

#[derive(Clone, PartialEq, Eq)]
struct Entry {
    pins: PagePins,
    known: bool,
}

/// The pins tidy sent to one phone. See the module docs.
#[derive(Clone, PartialEq, Eq)]
pub struct PinBook {
    udid: Udid,
    /// By the grid the entry was written on, then by page signature.
    entries: BTreeMap<(GridDigest, Fingerprint), Entry>,
}

impl fmt::Debug for PinBook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PinBook {{ pages: {}, unknown: {} }}",
            self.entries.len(),
            self.entries.values().filter(|e| !e.known).count()
        )
    }
}

/// The pin book cannot be used. Fixed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PinBookError {
    /// The text does not check or parse. Writes stay blocked until it is repaired.
    #[error("the pin book is corrupt")]
    Corrupt,
    /// The pin book uses an older format. The error reports only the file kind and version.
    /// Check the phone, then move the book aside and keep it as evidence.
    /// Plan PR 9 will add a CLI command for this procedure.
    #[error("unsupported pin book format tidy-pins-{0}")]
    UnsupportedVersion(u8),
    /// The book is another phone's.
    #[error("the pin book belongs to another phone")]
    OtherPhone,
}

/// The pins of `p` that a pin book can hold: those with a display id, sorted. A pin on a folder
/// or an item with no id cannot go on the wire anyway (`PayloadError::PinWithoutId`).
fn page_pins(p: &crate::layout::Page) -> PagePins {
    let mut out: PagePins = p
        .pins()
        .iter()
        .filter_map(|(id, cell)| match id {
            ItemId::Display(d) => Some((d.clone(), *cell)),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// The second format: every entry names its grid. The first format has no grid.
const MAGIC: &str = "tidy-pins-2";

/// The signature and pins of every non-empty page of `l`, in order.
fn pages(l: &Layout) -> Vec<(Fingerprint, PagePins)> {
    non_empty(l)
        .map(|p| (page_fingerprint(l.grid(), p), page_pins(p)))
        .collect()
}

impl PinBook {
    /// An empty book: no pin was ever sent to `udid`.
    pub fn new(udid: Udid) -> Self {
        Self {
            udid,
            entries: BTreeMap::new(),
        }
    }

    pub fn udid(&self) -> &Udid {
        &self.udid
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the phone holds exactly the pins of `l`, as far as the book knows. Every entry is
    /// known, on `l`'s grid, and a page of `l` with exactly its pins; every page of `l` with pins
    /// has its entry. An unknown entry (G13, or a write cut short) or an entry of another grid
    /// makes nothing settled: the phone's pins are not known.
    pub fn settled(&self, l: &Layout) -> bool {
        let grid = l.grid().digest();
        let pages = pages(l);
        let entries_hold = self.entries.iter().all(|((g, sig), e)| {
            e.known && *g == grid && pages.iter().any(|(s, pins)| s == sig && *pins == e.pins)
        });
        entries_hold
            && pages.iter().all(|(sig, pins)| {
                self.entries
                    .get(&(grid, *sig))
                    .map_or(pins.is_empty(), |e| e.pins == *pins)
            })
    }

    /// Before a write of `l`. A write sends the whole layout, so it can change the cells of
    /// every page the phone holds, and a page it removes may come back later with the same
    /// signature. So every entry is now unknown, and every page of `l`, pinned or not, gets an
    /// unknown entry with `l`'s pins: after a crash, no read of the phone is settled until a
    /// write lands again.
    pub fn mark_pending(&mut self, l: &Layout) {
        for e in self.entries.values_mut() {
            e.known = false;
        }
        let grid = l.grid().digest();
        for (sig, pins) in pages(l) {
            self.entries
                .insert((grid, sig), Entry { pins, known: false });
        }
    }

    /// A write of `l` landed: the phone's pages are `l`'s, on `l`'s grid, and every other
    /// entry is dropped.
    ///
    /// - `known`: the book holds `l`'s pins, known.
    /// - not `known` (G13): every page of `l` gets an unknown entry, also a page with no pins.
    ///   An unpin whose send was uncertain may not have landed, so its page is not settled, and
    ///   the next apply of it writes again instead of calling it already applied.
    pub fn settle(&mut self, l: &Layout, known: bool) {
        let grid = l.grid().digest();
        self.entries = pages(l)
            .into_iter()
            .filter(|(_, pins)| !known || !pins.is_empty())
            .map(|(sig, pins)| ((grid, sig), Entry { pins, known }))
            .collect();
    }

    /// The known pins of the pages of a read, for the editor to show. A page gets pins only
    /// when its signature has a known entry on the read's grid and no other page of `l` has
    /// that signature.
    pub fn reattach(&self, l: &Layout) -> Vec<(PageKey, PagePins)> {
        let grid = l.grid().digest();
        let sigs: Vec<(PageKey, Fingerprint)> = non_empty(l)
            .map(|p| (p.key(), page_fingerprint(l.grid(), p)))
            .collect();
        sigs.iter()
            .filter(|(_, sig)| sigs.iter().filter(|(_, s)| s == sig).count() == 1)
            .filter_map(|(key, sig)| {
                let e = self.entries.get(&(grid, *sig))?;
                (e.known && !e.pins.is_empty()).then(|| (*key, e.pins.clone()))
            })
            .collect()
    }

    /// The book as text: a header with the UDID, one line per page, and a checksum line.
    pub fn encode(&self) -> String {
        use fmt::Write;
        let mut body = format!("{MAGIC} {}\n", self.udid.as_str());
        for ((grid, sig), e) in &self.entries {
            body.push_str(&grid.to_hex());
            body.push(' ');
            body.push_str(&sig.to_hex());
            body.push_str(if e.known { " known" } else { " unknown" });
            for (id, cell) in &e.pins {
                // Hex: an id may hold any character, a newline too.
                let _ = write!(
                    body,
                    " {}:{}",
                    cell.get(),
                    hex_bytes(id.as_str().as_bytes())
                );
            }
            body.push('\n');
        }
        let sum = hex(&Sha256::digest(body.as_bytes()).into());
        format!("{body}sum {sum}\n")
    }

    /// The book of `udid` from its text. Refuses a corrupt book, an older format, or another
    /// phone's book.
    pub fn decode(udid: &Udid, text: &str) -> Result<Self, PinBookError> {
        let corrupt = PinBookError::Corrupt;
        let body_end = text
            .strip_suffix('\n')
            .and_then(|t| t.rfind('\n'))
            .ok_or(corrupt)?
            + 1;
        let (body, last) = text.split_at(body_end);
        let sum = last
            .strip_prefix("sum ")
            .and_then(|s| s.strip_suffix('\n'))
            .ok_or(corrupt)?;
        if sum != hex(&Sha256::digest(body.as_bytes()).into()) {
            return Err(corrupt);
        }
        let mut lines = body.lines();
        let header = lines.next().ok_or(corrupt)?;
        let (magic, owner) = header.split_once(' ').unwrap_or((header, ""));
        match magic {
            MAGIC => {}
            "tidy-pins-1" => return Err(PinBookError::UnsupportedVersion(1)),
            _ => return Err(corrupt),
        }
        let owner = Udid::parse(owner).map_err(|_| corrupt)?;
        if !owner.same_device(udid) {
            return Err(PinBookError::OtherPhone);
        }
        let mut entries = BTreeMap::new();
        for line in lines {
            let (sig, entry) = parse_entry(line).ok_or(corrupt)?;
            if entries.insert(sig, entry).is_some() {
                return Err(corrupt);
            }
        }
        Ok(Self {
            udid: udid.clone(),
            entries,
        })
    }
}

fn parse_entry(line: &str) -> Option<((GridDigest, Fingerprint), Entry)> {
    let (grid, rest) = line.split_once(' ')?;
    let grid = GridDigest::from_hex(grid)?;
    let (sig, rest) = rest.split_once(' ')?;
    let sig = Fingerprint::from_hex(sig)?;
    let (known, mut rest) = if let Some(r) = rest.strip_prefix("known") {
        (true, r)
    } else {
        (false, rest.strip_prefix("unknown")?)
    };
    let mut pins = PagePins::new();
    while let Some(r) = rest.strip_prefix(' ') {
        let (text, r) = r.split_once(':')?;
        let end = r.find(' ').unwrap_or(r.len());
        let id = String::from_utf8(unhex(&r[..end])?).ok()?;
        let cell = Cell::new(text.parse().ok()?)?;
        if text != cell.get().to_string() {
            return None;
        }
        pins.push((DisplayId::parse(&id).ok()?, cell));
        rest = &r[end..];
    }
    if !rest.is_empty() || !pins.is_sorted() {
        return None;
    }
    Some(((grid, sig), Entry { pins, known }))
}

fn hex(b: &[u8; 32]) -> String {
    hex_bytes(b)
}

fn hex_bytes(b: &[u8]) -> String {
    use fmt::Write;
    b.iter()
        .fold(String::with_capacity(2 * b.len()), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

/// Lowercase hex to bytes.
fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn udid() -> Udid {
        Udid::parse("00000000-0000000000000000").unwrap()
    }

    fn id(s: &str) -> DisplayId {
        DisplayId::parse(s).unwrap()
    }

    fn book() -> PinBook {
        let mut b = PinBook::new(udid());
        let grid = GridDigest::from_hex(&"05".repeat(32)).unwrap();
        b.entries.insert(
            (grid, Fingerprint::from_hex(&"ab".repeat(32)).unwrap()),
            Entry {
                pins: vec![
                    (id("com.example.a"), Cell::new(3).unwrap()),
                    (id("com.example.b c:9:x\nnew line"), Cell::new(7).unwrap()),
                ],
                known: true,
            },
        );
        b.entries.insert(
            (grid, Fingerprint::from_hex(&"cd".repeat(32)).unwrap()),
            Entry {
                pins: vec![(id("com.example.c"), Cell::new(0).unwrap())],
                known: false,
            },
        );
        b
    }

    #[test]
    fn the_text_round_trips() {
        let b = book();
        assert_eq!(PinBook::decode(&udid(), &b.encode()).unwrap(), b);
        let empty = PinBook::new(udid());
        assert_eq!(PinBook::decode(&udid(), &empty.encode()).unwrap(), empty);
    }

    #[test]
    fn any_changed_byte_is_corrupt() {
        let text = book().encode().into_bytes();
        for i in 0..text.len() {
            let mut bad = text.clone();
            bad[i] = if bad[i] == b'1' { b'2' } else { b'1' };
            if let Ok(t) = String::from_utf8(bad) {
                assert!(PinBook::decode(&udid(), &t).is_err(), "byte {i}");
            }
        }
        for cut in 0..text.len() {
            let t = std::str::from_utf8(&text[..cut]).unwrap();
            assert!(PinBook::decode(&udid(), t).is_err(), "cut {cut}");
        }
    }

    #[test]
    fn another_phones_book_is_refused() {
        let other = Udid::parse("00000001-0000000000000000").unwrap();
        assert_eq!(
            PinBook::decode(&other, &book().encode()),
            Err(PinBookError::OtherPhone)
        );
    }

    #[test]
    fn an_ambiguous_signature_gets_no_pins() {
        use std::sync::Arc;

        use crate::id::KeyAlloc;
        use crate::layout::{Grid, TopForm};
        use crate::testkit::{icon, page};

        let grid = Arc::new(Grid::default());
        let mut keys = KeyAlloc::new();
        let first = page(&mut keys, vec![icon(1)]);
        let second = page(&mut keys, vec![icon(1)]);
        let sig = page_fingerprint(&grid, &first);
        assert_eq!(page_fingerprint(&grid, &second), sig);
        assert_ne!(first.key(), second.key());

        let mut book = PinBook::new(udid());
        book.entries.insert(
            (grid.digest(), sig),
            Entry {
                pins: vec![(id(&crate::testkit::name(1)), Cell::new(3).unwrap())],
                known: true,
            },
        );
        // Decode gives repeated icons distinct anonymous IDs. Give the pin book two pages
        // with equal signatures directly so the test exercises the uniqueness guard.
        let read = |pages| {
            Layout::from_decoded(
                Arc::clone(&grid),
                Arc::default(),
                pages,
                None,
                None,
                None,
                TopForm::List,
            )
        };
        let single = read(vec![Arc::clone(&first)]);
        assert_eq!(book.reattach(&single).len(), 1);
        assert_eq!(book.reattach(&read(vec![first, second])), vec![]);
    }

    #[test]
    fn a_book_of_the_first_format_fails_closed() {
        let body = format!("tidy-pins-1 {}\n", udid().as_str());
        let sum = hex(&Sha256::digest(body.as_bytes()).into());
        let error = PinBook::decode(&udid(), &format!("{body}sum {sum}\n")).unwrap_err();
        assert_eq!(error, PinBookError::UnsupportedVersion(1));
        assert_eq!(error.to_string(), "unsupported pin book format tidy-pins-1");
    }

    /// A first-format header with no owner is still the first format, not a corrupt book.
    #[test]
    fn a_bare_header_of_the_first_format_fails_closed() {
        let body = "tidy-pins-1\n";
        let sum = hex(&Sha256::digest(body.as_bytes()).into());
        let error = PinBook::decode(&udid(), &format!("{body}sum {sum}\n")).unwrap_err();
        assert_eq!(error, PinBookError::UnsupportedVersion(1));
        let body = "tidy-pins-2\n";
        let sum = hex(&Sha256::digest(body.as_bytes()).into());
        let error = PinBook::decode(&udid(), &format!("{body}sum {sum}\n")).unwrap_err();
        assert_eq!(error, PinBookError::Corrupt);
    }

    /// A cell reads only in the form the encoder writes it.
    #[test]
    fn a_cell_parses_only_as_written() {
        let text = book().encode();
        for bad in ["+3", "03"] {
            let body = text[..text.rfind("sum ").unwrap()].replacen(" 3:", &format!(" {bad}:"), 1);
            assert_ne!(body, text[..text.rfind("sum ").unwrap()], "{bad}");
            let sum = hex(&Sha256::digest(body.as_bytes()).into());
            assert_eq!(
                PinBook::decode(&udid(), &format!("{body}sum {sum}\n")),
                Err(PinBookError::Corrupt),
                "{bad}"
            );
        }
    }

    #[test]
    fn debug_shows_counts_only() {
        let shown = format!("{:?}", book());
        assert_eq!(shown, "PinBook { pages: 2, unknown: 1 }");
    }
}
