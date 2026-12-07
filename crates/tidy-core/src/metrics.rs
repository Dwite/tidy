//! `getHomeScreenIconMetrics` to [`Grid`] (spec §1.3, open question 9). Pure: the device crate
//! reads the reply, this module only parses it.
//!
//! No real reply has been seen (`icon-state.md` §1.3, `[inf: unverified]`). The parser takes only
//! the shape it knows and refuses everything else with a typed [`MetricsError`]; it never fills in
//! a number. A grid it returns has [`GridSource::Metrics`].
//!
//! The shape:
//!
//! - the reply is a dictionary;
//! - five integer keys are required: `homeScreenIconColumns`, `homeScreenIconRows`,
//!   `homeScreenIconDockMaxCount`, `homeScreenIconFolderColumns`, `homeScreenIconFolderRows`
//!   (the keys HM reads, `homescreen/model.py`);
//! - two integer keys are optional: `homeScreenIconMaxPages` (absent: [`DEVICE_MAX_PAGES`], the
//!   cap P15 shows a phone keeps anyway) and `homeScreenIconFolderMaxPages` (absent:
//!   [`MAX_PLACES`], the most pages tidy edits in a folder anyway);
//! - four size keys are optional: `homeScreenWidth`, `homeScreenHeight`, `homeScreenIconWidth`,
//!   `homeScreenIconHeight`, each an integer or a real, finite, above zero. They are checked and
//!   then ignored: a write holds cells, pages and folder pages, never points, so no rule of the
//!   write path has a size to hold;
//! - every other key is refused ([`MetricsError::UnknownKeys`]): an unknown key may change what
//!   the numbers mean.
//!
//! Every count the parser takes is a limit a write is held to, twice: by validation and by the
//! wire self-check of the built payload (`selfcheck` K5, K7, K8).
//!
//! | key | [`Grid`] field | validation | self-check |
//! |---|---|---|---|
//! | columns, rows | `cols`, `rows` | placement (`PageOverflow`, `PlacementUnknown`) | K8 |
//! | dock max count | `dock_slots` | `DockFull` | K7 |
//! | folder columns times folder rows | `folder_page_slots` | `FolderPageOverflow` | K5 |
//! | folder max pages | `folder_max_pages` | `FolderTooManyPages` | K5 |
//! | max pages | `max_pages`, through [`Grid::page_cap`] | `TooManyPages` | K7 |
//!
//! An unknown key may be private: a bundle id used as a key, say. A [`MetricsError`] counts the
//! unknown keys and never holds their text, so no log or error line shows one. The real-phone
//! probe (`tidy-device` `tests/real_phone.rs`) prints the known key names a phone sends and a
//! count of the rest.
//!
//! Limits: every count is at least 1. A page and a folder page hold at most 32 cells (the
//! placement bitmask, [`Layout::new`](crate::Layout::new)); the dock holds at most 32 items; a
//! phone has at most [`DEVICE_MAX_PAGES`] pages (P15) and a folder at most [`MAX_PLACES`] pages.
//! A count is an integer, never a real: `4.0` is refused.
//!
//! The write rule (core-opus §4): a write to a phone takes its grid from this parser, on a fresh
//! read. When the read or the parse fails the write is refused; it never falls back to
//! [`Grid::default`]. Defaults are for the sim and the demo only, and carry
//! [`GridSource::Defaults`] and the `GridFromDefaults` warning.

use plist::Value;

use crate::device::RawMetrics;
use crate::layout::{
    DEVICE_MAX_PAGES, FOLDER_PAGES_UNCAPPED, Grid, GridSource, MAX_PLACES, check_grid,
};
use crate::raw::RawDict;

/// Most cells on a page or a folder page, and most dock items, a metrics reply may give.
const MAX_CELLS: i128 = 32;

/// Largest size, in points, a size key may give.
const MAX_SIZE: i128 = 100_000;

/// An integer of any sign and width as one number: `-1` and `u64::MAX` stay apart.
fn integer(i: plist::Integer) -> i128 {
    i.as_signed()
        .map(i128::from)
        .or_else(|| i.as_unsigned().map(i128::from))
        .expect("a plist integer is an i64 or a u64")
}

const COLUMNS: &str = "homeScreenIconColumns";
const ROWS: &str = "homeScreenIconRows";
const DOCK: &str = "homeScreenIconDockMaxCount";
const FOLDER_COLUMNS: &str = "homeScreenIconFolderColumns";
const FOLDER_ROWS: &str = "homeScreenIconFolderRows";
const MAX_PAGES: &str = "homeScreenIconMaxPages";
const FOLDER_MAX_PAGES: &str = "homeScreenIconFolderMaxPages";
const SIZES: [&str; 4] = [
    "homeScreenWidth",
    "homeScreenHeight",
    "homeScreenIconWidth",
    "homeScreenIconHeight",
];

/// Every key the parser knows.
pub const METRICS_KEYS: [&str; 11] = [
    COLUMNS,
    ROWS,
    DOCK,
    FOLDER_COLUMNS,
    FOLDER_ROWS,
    MAX_PAGES,
    FOLDER_MAX_PAGES,
    SIZES[0],
    SIZES[1],
    SIZES[2],
    SIZES[3],
];

/// A metrics reply tidy does not know. Every one refuses a write on a phone.
///
/// `Display` and `Debug` print fixed text, a known key name, or a count. An unknown key's text is
/// never kept: it may be private.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MetricsError {
    #[error("the metrics reply is not a dictionary")]
    NotADictionary,
    #[error("the metrics reply has no {0}")]
    Missing(&'static str),
    /// A count that is not an integer, or a size that is not a number.
    #[error("{0} has the wrong type")]
    WrongType(&'static str),
    /// Zero, negative, or over the limit of the module docs.
    #[error("{0} is out of range")]
    OutOfRange(&'static str),
    /// Columns times rows of the page or of a folder page is over 32.
    #[error("{0} times its rows is over 32 cells")]
    TooManyCells(&'static str),
    /// Keys the parser does not know, and how many. Their text is not kept.
    #[error("the metrics reply has {0} unknown keys")]
    UnknownKeys(usize),
}

impl std::fmt::Debug for MetricsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MetricsError({self})")
    }
}

impl Grid {
    /// The grid of a `getHomeScreenIconMetrics` reply, or why tidy cannot use it. See the
    /// [module docs](crate::metrics) for the shape and the limits.
    pub fn from_metrics(m: &RawMetrics) -> Result<Self, MetricsError> {
        grid_from_value(m.reply().value())
    }
}

/// [`Grid::from_metrics`] on a parsed value.
pub(crate) fn grid_from_value(v: &Value) -> Result<Grid, MetricsError> {
    let d = v.as_dictionary().ok_or(MetricsError::NotADictionary)?;
    let unknown = d
        .keys()
        .filter(|k| !METRICS_KEYS.contains(&k.as_str()))
        .count();
    if unknown > 0 {
        return Err(MetricsError::UnknownKeys(unknown));
    }
    let count = |key: &'static str, max: i128| -> Result<Option<i128>, MetricsError> {
        let Some(v) = d.get(key) else {
            return Ok(None);
        };
        let Value::Integer(i) = v else {
            return Err(MetricsError::WrongType(key));
        };
        let n = integer(*i);
        if (1..=max).contains(&n) {
            Ok(Some(n))
        } else {
            Err(MetricsError::OutOfRange(key))
        }
    };
    let required =
        |key: &'static str, max: i128| count(key, max)?.ok_or(MetricsError::Missing(key));
    let cols = required(COLUMNS, MAX_CELLS)?;
    let rows = required(ROWS, MAX_CELLS)?;
    let dock_slots = required(DOCK, MAX_CELLS)?;
    let folder_cols = required(FOLDER_COLUMNS, MAX_CELLS)?;
    let folder_rows = required(FOLDER_ROWS, MAX_CELLS)?;
    let max_pages =
        count(MAX_PAGES, i128::from(DEVICE_MAX_PAGES))?.unwrap_or(i128::from(DEVICE_MAX_PAGES));
    let folder_max_pages =
        count(FOLDER_MAX_PAGES, MAX_PLACES as i128)?.unwrap_or(i128::from(FOLDER_PAGES_UNCAPPED));
    for key in SIZES {
        let ok = match d.get(key) {
            None => true,
            Some(Value::Integer(i)) => (1..=MAX_SIZE).contains(&integer(*i)),
            Some(Value::Real(r)) => r.is_finite() && *r > 0.0 && *r <= 100_000.0,
            Some(_) => return Err(MetricsError::WrongType(key)),
        };
        if !ok {
            return Err(MetricsError::OutOfRange(key));
        }
    }
    if cols * rows > MAX_CELLS {
        return Err(MetricsError::TooManyCells(COLUMNS));
    }
    if folder_cols * folder_rows > MAX_CELLS {
        return Err(MetricsError::TooManyCells(FOLDER_COLUMNS));
    }
    // Every value is in 1..=32 or 1..=15 now: each fits a `u8`. Folder pages are in 1..=256.
    let byte = |n: i128| u8::try_from(n).expect("checked above");
    let grid = Grid {
        cols: byte(cols),
        rows: byte(rows),
        dock_slots: byte(dock_slots),
        folder_page_slots: byte(folder_cols * folder_rows),
        folder_max_pages: u16::try_from(folder_max_pages).expect("checked above"),
        max_pages: byte(max_pages),
        source: GridSource::Metrics(RawDict::new(d.clone())),
    };
    debug_assert!(
        check_grid(&grid).is_ok(),
        "the limits above imply check_grid"
    );
    Ok(grid)
}

/// The folder page's columns and rows as the metrics of `grid` give them: `None` for a grid
/// without metrics, or when they do not make its `folder_page_slots`.
pub(crate) fn folder_dims(grid: &Grid) -> Option<(u8, u8)> {
    let GridSource::Metrics(raw) = &grid.source else {
        return None;
    };
    let get = |key| match raw.get(key) {
        Some(Value::Integer(i)) => u8::try_from(integer(*i)).ok().filter(|n| *n > 0),
        _ => None,
    };
    let (cols, rows) = (get(FOLDER_COLUMNS)?, get(FOLDER_ROWS)?);
    (u16::from(cols) * u16::from(rows) == u16::from(grid.folder_page_slots)).then_some((cols, rows))
}

#[cfg(test)]
mod tests {
    use plist::{Dictionary, Integer};

    use super::*;

    fn int(n: i64) -> Value {
        Value::Integer(Integer::from(n))
    }

    /// The five keys HM reads, for a 4 x 6 iPhone.
    fn iphone() -> Dictionary {
        let mut d = Dictionary::new();
        for (k, n) in [
            (COLUMNS, 4),
            (ROWS, 6),
            (DOCK, 4),
            (FOLDER_COLUMNS, 3),
            (FOLDER_ROWS, 3),
        ] {
            d.insert(k.into(), int(n));
        }
        d
    }

    fn parse(d: Dictionary) -> Result<Grid, MetricsError> {
        grid_from_value(&Value::Dictionary(d))
    }

    #[test]
    fn the_five_keys_give_the_grid_and_its_source() {
        let g = parse(iphone()).unwrap();
        assert_eq!(
            (
                g.cols,
                g.rows,
                g.dock_slots,
                g.folder_page_slots,
                g.max_pages
            ),
            (4, 6, 4, 9, DEVICE_MAX_PAGES)
        );
        assert_eq!(g.source, GridSource::Metrics(RawDict::new(iphone())));
        assert!(check_grid(&g).is_ok());
    }

    #[test]
    fn optional_keys_are_checked_and_max_pages_is_used() {
        let mut d = iphone();
        d.insert(MAX_PAGES.into(), int(11));
        d.insert(FOLDER_MAX_PAGES.into(), int(15));
        d.insert("homeScreenWidth".into(), Value::Real(390.0));
        d.insert("homeScreenIconHeight".into(), int(60));
        let g = parse(d).unwrap();
        assert_eq!((g.max_pages, g.folder_max_pages), (11, 15));
        assert_eq!(
            parse(iphone()).unwrap().folder_max_pages,
            u16::try_from(MAX_PLACES).unwrap()
        );
    }

    #[test]
    fn a_missing_required_key_is_refused() {
        for k in [COLUMNS, ROWS, DOCK, FOLDER_COLUMNS, FOLDER_ROWS] {
            let mut d = iphone();
            d.remove(k);
            assert_eq!(parse(d), Err(MetricsError::Missing(k)), "{k}");
        }
    }

    #[test]
    fn a_count_of_another_type_is_refused() {
        for bad in [
            Value::Real(4.0),
            Value::String("4".into()),
            Value::Boolean(true),
        ] {
            let mut d = iphone();
            d.insert(COLUMNS.into(), bad.clone());
            assert_eq!(parse(d), Err(MetricsError::WrongType(COLUMNS)), "{bad:?}");
        }
        let mut d = iphone();
        d.insert("homeScreenWidth".into(), Value::String("390".into()));
        assert_eq!(parse(d), Err(MetricsError::WrongType("homeScreenWidth")));
    }

    #[test]
    fn out_of_range_values_are_refused() {
        let cases: Vec<(&str, Value)> = vec![
            (COLUMNS, int(0)),
            (ROWS, int(-6)),
            (DOCK, int(33)),
            (DOCK, Value::Integer(Integer::from(u64::MAX))),
            (FOLDER_ROWS, int(i64::MIN)),
            (MAX_PAGES, int(16)),
            (MAX_PAGES, int(0)),
            (FOLDER_MAX_PAGES, int(257)),
            (FOLDER_MAX_PAGES, int(0)),
            ("homeScreenWidth", Value::Real(f64::NAN)),
            ("homeScreenWidth", Value::Real(-1.0)),
            ("homeScreenIconWidth", Value::Real(1e9)),
            ("homeScreenIconHeight", int(0)),
        ];
        for (k, v) in cases {
            let mut d = iphone();
            d.insert(k.into(), v.clone());
            assert_eq!(parse(d), Err(MetricsError::OutOfRange(k)), "{k} = {v:?}");
        }
    }

    #[test]
    fn more_than_32_cells_is_refused() {
        let mut d = iphone();
        d.insert(ROWS.into(), int(9));
        assert_eq!(parse(d), Err(MetricsError::TooManyCells(COLUMNS)));
        let mut d = iphone();
        d.insert(FOLDER_COLUMNS.into(), int(32));
        d.insert(FOLDER_ROWS.into(), int(32));
        assert_eq!(parse(d), Err(MetricsError::TooManyCells(FOLDER_COLUMNS)));
    }

    /// Review round 1, finding 1: an unknown key may be private (a bundle id used as a key). The
    /// error counts the unknown keys and holds none of their text, in `Display` and in `Debug`.
    #[test]
    fn an_unknown_key_is_refused_and_counted_never_shown() {
        let private = [
            "com.example.syntheticprivate",
            "SyntheticPrivateName",
            "homeScreenIconColumnsV2\n",
        ];
        let mut d = iphone();
        for k in private {
            d.insert(k.into(), int(4));
        }
        let e = parse(d).unwrap_err();
        assert_eq!(e, MetricsError::UnknownKeys(3));
        let shown = [e.to_string(), format!("{e:?}"), format!("{e:#?}")];
        assert_eq!(shown[0], "the metrics reply has 3 unknown keys");
        assert_eq!(shown[1], format!("MetricsError({e})"));
        for text in &shown {
            for k in private {
                assert!(!text.contains(k.trim()), "{text}");
            }
            for part in ["example", "synthetic", "Synthetic", "Private", "V2"] {
                assert!(!text.contains(part), "{text}");
            }
        }
    }

    #[test]
    fn not_a_dictionary_is_refused() {
        for v in [Value::Array(vec![]), int(4), Value::String("x".into())] {
            assert_eq!(grid_from_value(&v), Err(MetricsError::NotADictionary));
        }
    }
}
