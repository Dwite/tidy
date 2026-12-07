//! Binding marks to a layout: content signatures for the stored form, and the carry of
//! [`ItemId::Anon`] ids across a read.
//!
//! A *signature* names a page or a folder by content, never by its session key: SHA-256 over a
//! tag, the grid digest and the canonical fingerprint of the page ([`page_fingerprint`], the
//! pin book's page signature) or of the folder ([`folder_fingerprint`]). The stored form is scoped
//! to one phone (`device`, see `disk`), and the grid digest scopes a signature to that phone's
//! grid. A signature binds only when exactly one page or folder of the layout has it.
//!
//! An identical item ([`ItemId::Anon`]) is named by the content part of its id (`base`), whether
//! it was the only item of that content (`alone`), and the surface it was on. It binds to the
//! only item of that content when it was alone and still is, else to the only one of that content
//! on the same surface.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::canon::{folder_fingerprint, page_fingerprint};
use crate::id::{AnonId, FolderKey, ItemId, PageKey};
use crate::layout::{GridDigest, Layout};

use super::disk::{self, DocMark};
use super::resolve::{Gone, items};
use super::{Anchor, Annotation, AnnotationKind, Annotations, Body, Surface, Taken};

/// A content signature of a page or a folder.
pub(super) type Sig = [u8; 32];

fn sig(tag: &[u8], grid: &GridDigest, fp: &[u8; 32]) -> Sig {
    let mut h = Sha256::new();
    h.update(tag);
    h.update(grid.as_bytes());
    h.update(fp);
    h.finalize().into()
}

/// A mark that no layout since the read matched: its stored form, and why it does not bind.
#[derive(Clone, PartialEq)]
pub(super) struct Unbound {
    doc: DocMark,
    gone: Gone,
}

impl Unbound {
    pub(super) fn new(doc: DocMark, gone: Gone) -> Self {
        Self { doc, gone }
    }

    pub(super) fn doc(&self) -> &DocMark {
        &self.doc
    }

    pub(super) fn gone(&self) -> Gone {
        self.gone
    }

    pub(super) fn kind_name(&self) -> &'static str {
        self.doc.kind_name()
    }
}

impl fmt::Debug for Unbound {
    /// The kind and what is gone: the stored form holds notes, which are private text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Unbound")
            .field("kind", &self.kind_name())
            .field("gone", &self.gone)
            .finish_non_exhaustive()
    }
}

/// The signatures and items of one layout.
pub(super) struct Index {
    pages: Vec<(PageKey, Sig)>,
    /// Each folder, its signature and its page count.
    folders: Vec<(FolderKey, Sig, usize)>,
    items: Vec<(ItemId, Surface)>,
}

impl Index {
    pub(super) fn new(layout: &Layout) -> Self {
        let grid = layout.grid();
        let digest = grid.digest();
        let pages = layout
            .pages()
            .iter()
            .map(|p| {
                let fp = page_fingerprint(grid, p);
                (p.key(), sig(b"tidy-annot-page-1\0", &digest, fp.as_bytes()))
            })
            .collect();
        let in_dock = layout.dock().iter().filter_map(|t| match t {
            crate::item::DockTile::Folder(f) => Some(f),
            crate::item::DockTile::Icon(_) => None,
        });
        let in_pages = layout
            .pages()
            .iter()
            .flat_map(|p| p.tiles())
            .filter_map(|t| match t {
                crate::item::Tile::Folder(f) => Some(f),
                _ => None,
            });
        let folders = in_dock
            .chain(in_pages)
            .map(|f| {
                let fp = folder_fingerprint(f);
                let s = sig(b"tidy-annot-folder-1\0", &digest, fp.as_bytes());
                (f.key(), s, f.pages().len())
            })
            .collect();
        Self {
            pages,
            folders,
            items: items(layout),
        }
    }

    pub(super) fn page_sig(&self, key: PageKey) -> Option<Sig> {
        self.pages.iter().find(|(k, _)| *k == key).map(|(_, s)| *s)
    }

    pub(super) fn folder_sig(&self, key: FolderKey) -> Option<Sig> {
        self.folders
            .iter()
            .find(|(k, ..)| *k == key)
            .map(|(_, s, _)| *s)
    }

    /// The surface `id` is on, if it is in the layout.
    pub(super) fn surface_of(&self, id: &ItemId) -> Option<Surface> {
        self.items.iter().find(|(i, _)| i == id).map(|(_, s)| *s)
    }

    /// The items whose anon id has `base`, in reading order.
    fn copies(&self, base: [u8; 12]) -> impl Iterator<Item = (AnonId, Surface)> + '_ {
        self.items.iter().filter_map(move |(id, s)| match id {
            ItemId::Anon(a) if a.base() == base => Some((*a, *s)),
            _ => None,
        })
    }

    /// Whether `a` is the only item of its content.
    pub(super) fn alone(&self, a: &AnonId) -> bool {
        self.copies(a.base()).count() == 1
    }

    /// The one page with `sig`.
    pub(super) fn page(&self, sig: &Sig) -> Result<PageKey, Gone> {
        one(
            self.pages.iter().filter(|(_, s)| s == sig).map(|(k, _)| *k),
            Gone::Page,
        )
    }

    /// The one folder with `sig`, when it has page `page`.
    pub(super) fn folder(&self, sig: &Sig, page: u16) -> Result<FolderKey, Gone> {
        let (key, pages) = one(
            self.folders
                .iter()
                .filter(|(_, s, _)| s == sig)
                .map(|(k, _, n)| (*k, *n)),
            Gone::Folder,
        )?;
        if usize::from(page) < pages {
            Ok(key)
        } else {
            Err(Gone::Folder)
        }
    }

    /// The one item of content `base`: the only one when it was `alone` and still is, else the
    /// only one on `within`.
    pub(super) fn anon(
        &self,
        base: [u8; 12],
        alone: bool,
        within: Option<Result<Surface, Gone>>,
    ) -> Result<ItemId, Gone> {
        if alone && let Ok((a, _)) = one(self.copies(base), Gone::Item) {
            return Ok(ItemId::Anon(a));
        }
        let on = match within {
            Some(Err(Gone::Ambiguous)) => return Err(Gone::Ambiguous),
            None | Some(Err(_)) => return Err(Gone::Item),
            Some(Ok(on)) => on,
        };
        one(
            self.copies(base).filter(|(_, s)| *s == on).map(|(a, _)| a),
            Gone::Item,
        )
        .map(ItemId::Anon)
    }
}

/// The only element, or `none` when there is none, or [`Gone::Ambiguous`] when there are more.
fn one<T>(mut it: impl Iterator<Item = T>, none: Gone) -> Result<T, Gone> {
    let first = it.next().ok_or(none)?;
    if it.next().is_some() {
        Err(Gone::Ambiguous)
    } else {
        Ok(first)
    }
}

/// Where `x` goes from `before` to `after` within one session. See [`Annotations::follow`].
fn carry_anon(x: &AnonId, before: &Index, after: &Index) -> Result<AnonId, Gone> {
    let was: Vec<(AnonId, Surface)> = before.copies(x.base()).collect();
    let now: Vec<(AnonId, Surface)> = after.copies(x.base()).collect();
    let Some(on) = was.iter().find(|(a, _)| a == x).map(|(_, s)| *s) else {
        // Not in the layout it was drawn on: what the id names now is unknown.
        return Err(Gone::Item);
    };
    if was == now {
        return Ok(*x);
    }
    if was.len() == 1 && now.len() == 1 {
        return Ok(now[0].0);
    }
    let here = |v: &[(AnonId, Surface)]| v.iter().filter(|(_, s)| *s == on).count();
    if here(&was) == 1 {
        let mut now_here = now.iter().filter(|(_, s)| *s == on);
        match (now_here.next(), now_here.next()) {
            (Some((a, _)), None) => return Ok(*a),
            (None, _) if now.is_empty() => return Err(Gone::Item),
            _ => {}
        }
    }
    if now.is_empty() {
        Err(Gone::Item)
    } else {
        Err(Gone::Ambiguous)
    }
}

/// The anon ids a mark names.
fn anon_ids(kind: &mut AnnotationKind) -> Vec<&mut ItemId> {
    let mut out: Vec<&mut ItemId> = Vec::new();
    match kind {
        AnnotationKind::Item { item, .. } => out.push(item),
        AnnotationKind::Arrow { from, to, .. } => {
            for a in [from, to] {
                if let Anchor::Item(id) = a {
                    out.push(id);
                }
            }
        }
        _ => {}
    }
    out.retain(|id| matches!(id, ItemId::Anon(_)));
    out
}

/// Carry every anon id of `kind`, all or none.
fn carry(kind: &mut AnnotationKind, before: &Index, after: &Index) -> Result<(), Gone> {
    let mut ids = anon_ids(kind);
    let mut to = Vec::with_capacity(ids.len());
    for id in &ids {
        if let ItemId::Anon(a) = &**id {
            to.push(carry_anon(a, before, after)?);
        }
    }
    for (id, a) in ids.iter_mut().zip(to) {
        **id = ItemId::Anon(a);
    }
    Ok(())
}

/// Carry one mark across a read: bound, its anon ids move or it becomes unbound; unbound, it binds
/// again when `now` matches it exactly once.
fn follow_mark(m: &mut Annotation, was: &Index, now: &Index) {
    let id = m.id;
    match &mut m.body {
        Body::Bound(kind) => {
            if let Err(gone) = carry(kind, was, now) {
                let doc = disk::doc_mark(was, id, kind);
                m.body = Body::Unbound(Box::new(Unbound::new(doc, gone)));
            }
        }
        Body::Unbound(u) => {
            if let Ok(Ok(kind)) = disk::bind_mark(u.doc(), now) {
                m.body = Body::Bound(kind);
            }
        }
    }
}

pub(super) fn follow(a: &mut Annotations, before: &Layout, after: &Layout) {
    let (was, now) = (Index::new(before), Index::new(after));
    for m in a.layers.iter_mut().flat_map(|l| l.marks.iter_mut()) {
        follow_mark(m, &was, &now);
    }
}

pub(super) fn follow_taken<'a>(
    taken: impl IntoIterator<Item = &'a mut Taken>,
    before: &Layout,
    after: &Layout,
) {
    let (was, now) = (Index::new(before), Index::new(after));
    for t in taken {
        follow_mark(&mut t.mark, &was, &now);
    }
}
