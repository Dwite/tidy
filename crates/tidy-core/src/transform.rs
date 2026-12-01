//! The named transforms of a readback (O§6): exact by default, tolerance by explicit transform.
//!
//! [`Cx::reconcile`] takes a read and the target, both raw trees in a form decode models
//! ([`Split`]). It applies each transform to the read only where the transform's precondition
//! holds exactly, then compares the trees exactly ([`same_content`]). The transforms, in the
//! order they run:
//!
//! 1. `EmptyPagesDropped` (P17): a page that is `[]` is removed.
//! 2. `WebClipsAdded` (G8) and `AppInstalledDuringWrite` (C7): an entry of a page is removed when
//!    the read and the target have the same page count, none of its ids (`displayIdentifier`,
//!    `bundleIdentifier`) is in the write's `ignored`, the entry is a web clip (a non-empty string
//!    `displayIdentifier` and `webClipURL`, no `bundleIdentifier`) or an app not in the inventory
//!    of the write (and the policy allows it), and each of its ids occurs nowhere else in the
//!    read, nowhere in the target and nowhere in `before`. Ids are counted over every string of
//!    the whole tree: values and keys, at any depth, in opaque tiles, stacks and unknown
//!    dictionaries too. Never in the dock or a folder.
//! 3. `SingleWidgetIdMissing` (P26, P12, P14): a single widget of a page whose display id occurs
//!    once in the read and once in the target (nowhere else in either tree) pairs with that
//!    target widget. When both are equal without `uniqueIdentifier` and
//!    `userSelectedElementIdentifier`, each of those is a string or absent, and every one present
//!    on either side names the same id, the read takes the target's two fields.
//! 4. `StackSelectionReset` (P14): the same pairing, for a stack. When both are equal without
//!    `userSelectedElementIdentifier`, it is a string or absent on each side, and in the read it
//!    is absent or names one of the stack's elements, the read takes the target's.
//! 5. `WidgetsReflowed` (P25): on one page, when the non-widget entries are equal in order and
//!    every read widget pairs with a target widget (exactly, or by 3 or 4), the read's widgets
//!    take the target's places. Where SpringBoard puts a widget is inferred, not measured, so
//!    a read equal only through this transform is [`Outcome::Moved`] (`Inconclusive`), never a
//!    match.
//!
//! Before any transform, [`Cx::reconcile`] places every non-empty page of the untransformed read
//! and of the target, widget or not, with tidy's placement model ([`place_shapes`], first fit).
//! Every widget-like entry (a widget, a stack or an opaque tile) of the read must sit at the
//! cell of the target's widget-like entry with the same rank on that page. If one does not, or a
//! cell cannot be established (an entry that cannot be sized, a page that does not place,
//! another count of widget-like entries), a read that the transforms make equal is [`Outcome::Moved`]. So no
//! transform, in any order, can hide a widget that moved: a removed stray before a widget moves
//! that widget on the phone, even when the lists then compare equal. A stray that overflows a
//! full page of icons moves an icon to the next page, so that page does not place either.
//!
//! A widget that needs 3 or 4 but whose display id occurs more than once in either tree is
//! ambiguous: the pairing would be a guess. If the trees are equal once the two id fields of
//! those widgets are left out and their order on a page is ignored, the result is
//! [`Outcome::Ambiguous`] (`Inconclusive`), never a match.

use std::collections::{HashMap, HashSet, VecDeque};

use plist::Value;

use crate::compare::{AddedApps, ReadbackPolicy, Tolerance, WriteFacts};
use crate::id::{BundleId, Cell, DisplayId};
use crate::item::{Class, IconKind, Shape, WidgetBody, classify, widget_display_id};
use crate::layout::Grid;
use crate::place::place_shapes;
use crate::raw::{RawDict, same_content, value_hash, visible};

/// The fields `SingleWidgetIdMissing` may fill.
const WIDGET_IDS: [&str; 2] = ["uniqueIdentifier", "userSelectedElementIdentifier"];
/// The field `StackSelectionReset` may fill.
const STACK_SELECTION: [&str; 1] = ["userSelectedElementIdentifier"];

/// A root in a form decode models, split into what the transforms touch.
#[derive(Clone, Debug)]
pub(crate) struct Split {
    /// `None` in the list form. In the dictionary form, the dictionary without `buttonBar` and
    /// `iconLists`. Compared exactly.
    rest: Option<Value>,
    pub(crate) dock: Vec<Value>,
    pub(crate) pages: Vec<Vec<Value>>,
}

impl Split {
    /// `None` unless the root is a non-empty list of lists, or a dictionary whose `buttonBar` is
    /// a list and whose `iconLists` is a list of lists. Such a root compares only as a whole.
    pub(crate) fn of(root: &Value) -> Option<Self> {
        fn lists(v: &[Value]) -> Option<Vec<Vec<Value>>> {
            v.iter().map(|x| x.as_array().cloned()).collect()
        }
        match root {
            Value::Array(all) => {
                let mut all = lists(all)?.into_iter();
                let dock = all.next()?;
                Some(Self {
                    rest: None,
                    dock,
                    pages: all.collect(),
                })
            }
            Value::Dictionary(d) => {
                let dock = d.get("buttonBar")?.as_array()?.clone();
                let pages = lists(d.get("iconLists")?.as_array()?)?;
                let mut rest = plist::Dictionary::new();
                for (k, v) in d {
                    if k != "buttonBar" && k != "iconLists" {
                        rest.insert(k.clone(), v.clone());
                    }
                }
                Some(Self {
                    rest: Some(Value::Dictionary(rest)),
                    dock,
                    pages,
                })
            }
            _ => None,
        }
    }

    /// Whatever is not the dock or a page is the same.
    pub(crate) fn same_rest(&self, other: &Self) -> bool {
        match (&self.rest, &other.rest) {
            (None, None) => true,
            (Some(a), Some(b)) => same_content(a, b),
            _ => false,
        }
    }

    fn same(&self, other: &Self) -> bool {
        self.same_rest(other)
            && same_list(&self.dock, &other.dock)
            && self.pages.len() == other.pages.len()
            && self
                .pages
                .iter()
                .zip(&other.pages)
                .all(|(a, b)| same_list(a, b))
    }
}

pub(crate) fn same_list(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_content(x, y))
}

/// How many times each string occurs in a tree: every string value and every dictionary key, at
/// any depth, apart from the volatile field and all it holds ([`visible`]).
#[derive(Debug, Default)]
pub(crate) struct Census<'a>(HashMap<&'a str, usize>);

impl<'a> Census<'a> {
    pub(crate) fn of(root: &'a Value) -> Self {
        let mut out: HashMap<&'a str, usize> = HashMap::new();
        let mut work = vec![root];
        while let Some(v) = work.pop() {
            match v {
                Value::String(s) => *out.entry(s.as_str()).or_default() += 1,
                Value::Array(a) => work.extend(a),
                Value::Dictionary(d) => {
                    for (k, x) in visible(d) {
                        *out.entry(k.as_str()).or_default() += 1;
                        work.push(x);
                    }
                }
                _ => {}
            }
        }
        Self(out)
    }

    pub(crate) fn count(&self, s: &str) -> usize {
        self.0.get(s).copied().unwrap_or(0)
    }

    pub(crate) fn contains(&self, s: &str) -> bool {
        self.count(s) > 0
    }
}

/// What a read became under the transforms.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// Equal to the target, after the listed transforms. None of them is `WidgetsReflowed`.
    Equal(Vec<Tolerance>),
    /// Equal only once widgets take other places on their page. Never a match.
    Moved(Vec<Tolerance>),
    /// Equal only if an ambiguous widget pairing is guessed. Never a match.
    Ambiguous(Vec<Tolerance>),
    /// Not equal. The read after the transforms that applied, for the mismatch report.
    Differs(Split),
}

/// What the transforms did.
#[derive(Default)]
struct Found {
    empty_pages: usize,
    reflowed: Vec<Tolerance>,
    web_clips: Vec<DisplayId>,
    widget_ids: Vec<DisplayId>,
    selections: Vec<DisplayId>,
    apps: Vec<BundleId>,
    /// Display ids of widgets whose pairing would be a guess.
    ambiguous: HashSet<String>,
}

impl Found {
    /// The pages whose widgets sit at other cells in the read than in the target, as
    /// `WidgetsReflowed`. A page that the reflow transform already lists keeps its entry.
    fn add_displaced(&mut self, displaced: Vec<(usize, Vec<DisplayId>)>) {
        for (page, ids) in displaced {
            let listed = self
                .reflowed
                .iter()
                .any(|t| matches!(t, Tolerance::WidgetsReflowed { page: p, .. } if *p == page));
            if !listed {
                self.reflowed.push(Tolerance::WidgetsReflowed { page, ids });
            }
        }
        self.reflowed.sort_by_key(|t| match t {
            Tolerance::WidgetsReflowed { page, .. } => *page,
            _ => usize::MAX,
        });
    }

    fn into_tolerances(mut self) -> Vec<Tolerance> {
        self.widget_ids.sort();
        self.selections.sort();
        let mut out = self.reflowed;
        if !self.web_clips.is_empty() {
            out.push(Tolerance::WebClipsAdded(self.web_clips));
        }
        if !self.widget_ids.is_empty() {
            out.push(Tolerance::SingleWidgetIdMissing(self.widget_ids));
        }
        if !self.apps.is_empty() {
            out.push(Tolerance::AppInstalledDuringWrite(self.apps));
        }
        if !self.selections.is_empty() {
            out.push(Tolerance::StackSelectionReset(self.selections));
        }
        if self.empty_pages > 0 {
            out.push(Tolerance::EmptyPagesDropped(self.empty_pages));
        }
        out
    }
}

enum Stray {
    WebClip(DisplayId),
    App(BundleId),
}

/// A web clip as a phone sends it: a non-empty string `displayIdentifier` and `webClipURL`,
/// and no `bundleIdentifier`.
fn web_clip_shape(d: &plist::Dictionary) -> bool {
    let text = |k| matches!(d.get(k), Some(Value::String(s)) if !s.is_empty());
    text("displayIdentifier") && text("webClipURL") && !d.contains_key("bundleIdentifier")
}

/// What kind of widget an entry is, with its display id.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WidgetKind {
    Single,
    Stack,
}

fn widget_of(v: &Value) -> Option<(WidgetKind, DisplayId)> {
    let d = v.as_dictionary()?;
    match classify(&RawDict::new(d.clone())) {
        Class::Widget { display, body, .. } => Some((
            match body {
                WidgetBody::Single { .. } => WidgetKind::Single,
                WidgetBody::Stack { .. } => WidgetKind::Stack,
            },
            display,
        )),
        _ => None,
    }
}

/// `v` without `fields`. Only for a dictionary.
fn without(v: &Value, fields: &[&str]) -> Value {
    match v {
        Value::Dictionary(d) => {
            let mut out = plist::Dictionary::new();
            for (k, x) in d {
                if !fields.contains(&k.as_str()) {
                    out.insert(k.clone(), x.clone());
                }
            }
            Value::Dictionary(out)
        }
        other => other.clone(),
    }
}

/// The non-empty string values of `fields` in `v`, or `None` when one of them is present and is
/// not a non-empty string (then no transform may touch it).
fn id_values<'v>(v: &'v Value, fields: &[&str]) -> Option<Vec<&'v str>> {
    let d = v.as_dictionary()?;
    let mut out = Vec::new();
    for f in fields {
        match d.get(f) {
            None => {}
            Some(Value::String(s)) if !s.is_empty() => out.push(s.as_str()),
            Some(_) => return None,
        }
    }
    Some(out)
}

/// The read entry takes the target entry's `fields`: set where the target has them, removed
/// where it does not. Builds a new dictionary, so the other keys keep their order.
fn take_fields(read: &Value, target: &Value, fields: &[&str]) -> Value {
    let (Value::Dictionary(r), Value::Dictionary(t)) = (read, target) else {
        return read.clone();
    };
    let mut out = plist::Dictionary::new();
    for (k, x) in r {
        if !fields.contains(&k.as_str()) {
            out.insert(k.clone(), x.clone());
        }
    }
    for f in fields {
        if let Some(x) = t.get(f) {
            out.insert((*f).to_owned(), x.clone());
        }
    }
    Value::Dictionary(out)
}

/// The shared inputs of one comparison.
pub(crate) struct Cx<'a> {
    pub(crate) target: &'a Split,
    /// The grid the target was laid out on. Widget cells are placed on it.
    pub(crate) grid: &'a Grid,
    pub(crate) target_census: Census<'a>,
    pub(crate) before_census: Census<'a>,
    pub(crate) used: &'a WriteFacts,
    pub(crate) policy: &'a ReadbackPolicy,
}

impl Cx<'_> {
    /// Apply every transform whose precondition holds to `read`, then compare it with the
    /// target. `census` counts the strings of the whole read.
    pub(crate) fn reconcile(&self, read: &Split, census: &Census<'_>) -> Outcome {
        let t = self.target;
        // On the read as the phone sent it, before any transform can hide a move.
        let displaced = self.displaced_widgets(read);
        let mut r = read.clone();
        let mut found = Found::default();

        let pages = r.pages.len();
        r.pages.retain(|p| !p.is_empty());
        found.empty_pages = pages - r.pages.len();

        if r.pages.len() == t.pages.len() {
            for p in &mut r.pages {
                p.retain(|e| match self.stray(e, census) {
                    Some(Stray::WebClip(d)) => {
                        found.web_clips.push(d);
                        false
                    }
                    Some(Stray::App(b)) => {
                        found.apps.push(b);
                        false
                    }
                    None => true,
                });
            }
            for (i, (rp, tp)) in r.pages.iter_mut().zip(&t.pages).enumerate() {
                if !same_list(rp, tp) {
                    self.widgets(i, rp, tp, census, &mut found);
                }
            }
        }

        if r.same(t) {
            found.add_displaced(displaced);
            let moved = !found.reflowed.is_empty();
            let tolerated = found.into_tolerances();
            return if moved {
                Outcome::Moved(tolerated)
            } else {
                Outcome::Equal(tolerated)
            };
        }
        if !found.ambiguous.is_empty() && self.loosely_same(&r, &found.ambiguous) {
            return Outcome::Ambiguous(found.into_tolerances());
        }
        Outcome::Differs(r)
    }

    /// P25, before any transform: the pages (0-based among non-empty pages) whose widget-like
    /// entries sit at other cells in `read` than in the target, or whose cells cannot be
    /// established, with the display ids of those entries. Empty when every widget-like entry
    /// keeps its cell, or when the read has another count of non-empty pages (such a read is
    /// never equal to the target). See the module docs.
    fn displaced_widgets(&self, read: &Split) -> Vec<(usize, Vec<DisplayId>)> {
        let full = |p: &&Vec<Value>| !p.is_empty();
        let rp: Vec<&Vec<Value>> = read.pages.iter().filter(full).collect();
        let tp: Vec<&Vec<Value>> = self.target.pages.iter().filter(full).collect();
        if rp.len() != tp.len() {
            return Vec::new();
        }
        rp.into_iter()
            .zip(tp)
            .enumerate()
            .filter_map(|(i, (r, t))| {
                let moved = displaced_on_page(r, t, self.grid)?;
                Some((
                    i,
                    moved
                        .iter()
                        .filter_map(|&j| entry_display_id(&r[j]))
                        .collect(),
                ))
            })
            .collect()
    }

    /// G8, C7: `e` is a stray the target may lack. See the module docs.
    fn stray(&self, e: &Value, census: &Census<'_>) -> Option<Stray> {
        let d = e.as_dictionary()?;
        let Class::Icon(kind) = classify(&RawDict::new(d.clone())) else {
            return None;
        };
        let ids: Vec<&str> = ["displayIdentifier", "bundleIdentifier"]
            .iter()
            .filter_map(|k| match d.get(k) {
                Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
                _ => None,
            })
            .collect();
        if ids.iter().any(|s| self.used.is_ignored(s)) {
            // P1, P2: the write hid this app. Never a stray, whatever its shape.
            return None;
        }
        let own = Census::of(e);
        let fresh = |s: &str| {
            census.count(s) == own.count(s)
                && !self.target_census.contains(s)
                && !self.before_census.contains(s)
        };
        let first = *ids.first()?;
        if !ids.iter().all(|s| fresh(s)) {
            return None;
        }
        match kind {
            IconKind::WebClip if web_clip_shape(d) => {
                DisplayId::parse(first).ok().map(Stray::WebClip)
            }
            IconKind::App { bundle }
                if self.policy.added_apps == AddedApps::InstalledDuringWrite
                    && !self.used.inventory().contains(&bundle) =>
            {
                Some(Stray::App(bundle))
            }
            // G6: an offloaded icon is not confirmed by the inventory, so it is never a stray.
            _ => None,
        }
    }

    /// P26, P14, P25 on page `i`. See the module docs.
    fn widgets(
        &self,
        i: usize,
        rp: &mut Vec<Value>,
        tp: &[Value],
        census: &Census<'_>,
        found: &mut Found,
    ) {
        let rk: Kinds = rp.iter().map(widget_of).collect();
        let tk: Kinds = tp.iter().map(widget_of).collect();
        let rest = |k: &Kinds| -> Vec<usize> { (0..k.len()).filter(|&j| k[j].is_none()).collect() };
        let (rn, tn) = (rest(&rk), rest(&tk));
        if rn.len() != tn.len()
            || !rn
                .iter()
                .zip(&tn)
                .all(|(&a, &b)| same_content(&rp[a], &tp[b]))
        {
            return;
        }
        let rw: Vec<usize> = (0..rp.len()).filter(|&j| rk[j].is_some()).collect();
        let tw: Vec<usize> = (0..tp.len()).filter(|&j| tk[j].is_some()).collect();
        if rw.len() != tw.len() {
            return;
        }

        // Exact pairs first: equal widgets are interchangeable, so any pairing is right.
        let mut buckets: HashMap<u128, VecDeque<usize>> = HashMap::new();
        for &j in &tw {
            buckets.entry(value_hash(&tp[j])).or_default().push_back(j);
        }
        let mut pair: Vec<Option<usize>> = vec![None; rw.len()];
        for (n, &ri) in rw.iter().enumerate() {
            if let Some(q) = buckets.get_mut(&value_hash(&rp[ri]))
                && let Some(k) = q.iter().position(|&j| same_content(&rp[ri], &tp[j]))
            {
                pair[n] = q.remove(k);
            }
        }
        let left_t: Vec<usize> = buckets.into_values().flatten().collect();
        let page = Widgets {
            rk: &rk,
            tk: &tk,
            rw: &rw,
        };
        self.relax(&page, rp, tp, &left_t, &mut pair, census, found);

        let Some(pair) = pair.into_iter().collect::<Option<Vec<usize>>>() else {
            return;
        };
        reflow(i, &page, rp, &rn, &pair, found);
    }

    /// The relaxed pairs (P26, P14) of the widgets `pair` leaves unpaired. `left_t` holds the
    /// unpaired target widgets. Groups them by display id: a display id that occurs anywhere
    /// else in either tree makes every pairing of it a guess.
    #[allow(clippy::too_many_arguments)]
    fn relax(
        &self,
        page: &Widgets<'_>,
        rp: &mut [Value],
        tp: &[Value],
        left_t: &[usize],
        pair: &mut [Option<usize>],
        census: &Census<'_>,
        found: &mut Found,
    ) {
        let (rk, tk, rw) = (page.rk, page.tk, page.rw);
        let mut left: HashMap<&str, (Vec<usize>, Vec<usize>)> = HashMap::new();
        for (n, &ri) in rw.iter().enumerate() {
            if pair[n].is_none()
                && let Some((_, d)) = &rk[ri]
            {
                left.entry(d.as_str()).or_default().0.push(n);
            }
        }
        for &j in left_t {
            if let Some((_, d)) = &tk[j] {
                left.entry(d.as_str()).or_default().1.push(j);
            }
        }
        for (d, (rs, ts)) in left {
            let alone = |c: &Census<'_>, v: &Value| c.count(d) == Census::of(v).count(d);
            let unique = rs.iter().all(|&n| alone(census, &rp[rw[n]]))
                && ts.iter().all(|&j| alone(&self.target_census, &tp[j]));
            if !unique {
                found.ambiguous.insert(d.to_owned());
                continue;
            }
            let ([n], [j]) = (rs.as_slice(), ts.as_slice()) else {
                continue;
            };
            let (ri, j) = (rw[*n], *j);
            let single = match (&rk[ri], &tk[j]) {
                (Some((WidgetKind::Single, _)), Some((WidgetKind::Single, _))) => true,
                (Some((WidgetKind::Stack, _)), Some((WidgetKind::Stack, _))) => false,
                _ => continue,
            };
            let (fields, relaxed): (&[&str], bool) = if single {
                (&WIDGET_IDS, relaxed_same(&rp[ri], &tp[j], &WIDGET_IDS))
            } else {
                (&STACK_SELECTION, reset_selection(&rp[ri], &tp[j]))
            };
            if !relaxed {
                continue;
            }
            rp[ri] = take_fields(&rp[ri], &tp[j], fields);
            let id = DisplayId::parse(d).expect("a display id is not empty");
            if single {
                found.widget_ids.push(id);
            } else {
                found.selections.push(id);
            }
            pair[*n] = Some(j);
        }
    }

    /// Equal once the ambiguous widgets lose their id fields and their order on a page.
    fn loosely_same(&self, r: &Split, ambiguous: &HashSet<String>) -> bool {
        let t = self.target;
        r.same_rest(t)
            && same_list(&r.dock, &t.dock)
            && r.pages.len() == t.pages.len()
            && r.pages
                .iter()
                .zip(&t.pages)
                .all(|(a, b)| same_list(a, b) || loose_page(a, b, ambiguous))
    }
}

/// The read page's widget-like entries (by position) that do not sit at the cell of the target's
/// widget-like entry of the same rank. `None` when every one does. When a cell cannot be
/// established, every widget-like entry of the read page.
fn displaced_on_page(r: &[Value], t: &[Value], grid: &Grid) -> Option<Vec<usize>> {
    match (widget_cells(r, grid), widget_cells(t, grid)) {
        (Some(rc), Some(tc)) if rc.len() == tc.len() => {
            let moved: Vec<usize> = rc
                .iter()
                .zip(&tc)
                .filter(|(a, b)| a.1 != b.1)
                .map(|(a, _)| a.0)
                .collect();
            (!moved.is_empty()).then_some(moved)
        }
        _ => Some((0..r.len()).filter(|&j| entry_size(&r[j]).0).collect()),
    }
}

/// Where tidy's placement model ([`place_shapes`]) puts each widget-like entry of a page:
/// `(position, cell)`, in page order. Empty for a page without one. `None` when an entry cannot
/// be sized or the page does not place on `grid`, with or without a widget: a stray that
/// overflows a page of icons moves an icon to another page on the phone.
fn widget_cells(page: &[Value], grid: &Grid) -> Option<Vec<(usize, Cell)>> {
    let sized: Vec<(bool, Option<Shape>)> = page.iter().map(entry_size).collect();
    let shapes: Vec<Shape> = sized.iter().map(|(_, s)| *s).collect::<Option<_>>()?;
    let cells = place_shapes(grid, &shapes).ok()?;
    Some(
        sized
            .iter()
            .zip(cells)
            .enumerate()
            .filter(|(_, ((widget, _), _))| *widget)
            .map(|(j, (_, c))| (j, c))
            .collect(),
    )
}

/// Whether a page entry is widget-like (a widget, a stack or an opaque tile), and its footprint
/// as decode sizes it. No footprint for an entry that is not a dictionary (decode leaves it out)
/// and for a widget-like entry with no known size.
fn entry_size(v: &Value) -> (bool, Option<Shape>) {
    let Some(d) = v.as_dictionary() else {
        return (false, None);
    };
    match classify(&RawDict::new(d.clone())) {
        Class::Folder | Class::Icon(_) => (false, Some(Shape::S1x1)),
        Class::Widget { size, .. } => (true, Some(size.shape())),
        Class::Opaque { footprint } => (true, footprint),
    }
}

fn entry_display_id(v: &Value) -> Option<DisplayId> {
    widget_display_id(&RawDict::new(v.as_dictionary()?.clone()))
}

/// The widget kind of each entry of a page, `None` for an entry that is not a widget.
type Kinds = Vec<Option<(WidgetKind, DisplayId)>>;

/// The widgets of one read page and its target page.
struct Widgets<'p> {
    rk: &'p Kinds,
    tk: &'p Kinds,
    /// Positions of the read's widgets.
    rw: &'p [usize],
}

/// P25: every read widget has a target widget (`pair`, by position in `rw`), and the non-widget
/// entries (`rn`) are equal in order. The read's widgets take the target's places.
fn reflow(
    i: usize,
    page: &Widgets<'_>,
    rp: &mut Vec<Value>,
    rn: &[usize],
    pair: &[usize],
    found: &mut Found,
) {
    let mut at_target: Vec<Option<usize>> = vec![None; page.tk.len()];
    for (&ri, &j) in page.rw.iter().zip(pair) {
        at_target[j] = Some(ri);
    }
    let mut moved = Vec::new();
    let mut others = rn.iter();
    let mut out = Vec::with_capacity(at_target.len());
    for (j, from) in at_target.iter().enumerate() {
        let ri = match from {
            Some(ri) => {
                if *ri != j
                    && let Some((_, d)) = &page.tk[j]
                {
                    moved.push(d.clone());
                }
                *ri
            }
            None => *others.next().expect("as many non-widget entries"),
        };
        out.push(rp[ri].clone());
    }
    *rp = out;
    if !moved.is_empty() {
        found.reflowed.push(Tolerance::WidgetsReflowed {
            page: i,
            ids: moved,
        });
    }
}

/// Equal except for `fields`, which are absent or non-empty strings on both sides and name at
/// most one id between them.
fn relaxed_same(r: &Value, t: &Value, fields: &[&str]) -> bool {
    let (Some(a), Some(b)) = (id_values(r, fields), id_values(t, fields)) else {
        return false;
    };
    let ids: HashSet<&str> = a.into_iter().chain(b).collect();
    ids.len() <= 1 && same_content(&without(r, fields), &without(t, fields))
}

/// Two stacks equal except for `userSelectedElementIdentifier`, which is a string or absent on
/// both sides, and which in the read is absent or names one of the read stack's elements.
fn reset_selection(r: &Value, t: &Value) -> bool {
    let (Some(a), Some(_)) = (
        id_values(r, &STACK_SELECTION),
        id_values(t, &STACK_SELECTION),
    ) else {
        return false;
    };
    let elements: HashSet<&str> = r
        .as_dictionary()
        .and_then(|d| d.get("elements"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_dictionary()?.get("uniqueIdentifier")?.as_string())
        .collect();
    a.iter().all(|s| elements.contains(s))
        && same_content(&without(r, &STACK_SELECTION), &without(t, &STACK_SELECTION))
}

/// The non-widget entries are equal in order, and the widgets are the same multiset once the
/// ambiguous ones lose their id fields.
fn loose_page(r: &[Value], t: &[Value], ambiguous: &HashSet<String>) -> bool {
    let key = |v: &Value| match widget_of(v) {
        Some((_, d)) if ambiguous.contains(d.as_str()) => Some(without(v, &WIDGET_IDS)),
        Some(_) => Some(v.clone()),
        None => None,
    };
    let rk: Vec<Option<Value>> = r.iter().map(key).collect();
    let tk: Vec<Option<Value>> = t.iter().map(key).collect();
    let rest = |v: &[Value], k: &[Option<Value>]| -> Vec<Value> {
        v.iter()
            .zip(k)
            .filter(|(_, k)| k.is_none())
            .map(|(x, _)| x.clone())
            .collect()
    };
    if !same_list(&rest(r, &rk), &rest(t, &tk)) {
        return false;
    }
    let (rw, tw): (Vec<Value>, Vec<Value>) = (
        rk.into_iter().flatten().collect(),
        tk.into_iter().flatten().collect(),
    );
    if rw.len() != tw.len() {
        return false;
    }
    let mut buckets: HashMap<u128, VecDeque<&Value>> = HashMap::new();
    for w in &tw {
        buckets.entry(value_hash(w)).or_default().push_back(w);
    }
    rw.iter().all(|w| {
        buckets.get_mut(&value_hash(w)).is_some_and(|q| {
            q.iter()
                .position(|x| same_content(w, x))
                .and_then(|k| q.remove(k))
                .is_some()
        })
    })
}
