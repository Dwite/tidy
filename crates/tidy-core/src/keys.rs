//! Key reuse across reads (O§2.5 with G5).
//!
//! A new folder or page reuses an old key only when the match is unambiguous in both
//! directions. Ties and weak matches get a fresh key, so an annotation is orphaned rather than
//! attached to the wrong thing.

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::id::ItemId;

/// Closeness of a new thing to an old one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Score {
    /// Same name (folders only). Outranks overlap.
    name_same: bool,
    /// Members in both.
    inter: u32,
    /// Members in either.
    union: u32,
}

impl Score {
    pub(crate) fn of(new: &HashSet<ItemId>, old: &HashSet<ItemId>, name_same: bool) -> Self {
        let inter = new.intersection(old).count();
        let union = new.len() + old.len() - inter;
        Self {
            name_same,
            inter: u32::try_from(inter).unwrap_or(u32::MAX),
            union: u32::try_from(union).unwrap_or(u32::MAX),
        }
    }

    /// Jaccard index is at least 0.5. Two empty member sets do not overlap: with no member
    /// there is nothing to match on, so the caller decides (a folder name, a page's raw items).
    pub(crate) fn strong_overlap(self) -> bool {
        self.union > 0 && u64::from(self.inter) * 2 >= u64::from(self.union)
    }

    /// Both member sets are empty.
    pub(crate) fn both_empty(self) -> bool {
        self.union == 0
    }

    /// Same name, and some shared member or both empty.
    pub(crate) fn named_overlap(self) -> bool {
        self.name_same && (self.inter > 0 || self.union == 0)
    }

    fn cmp(self, other: Self) -> Ordering {
        self.name_same.cmp(&other.name_same).then_with(|| {
            // inter/union compared by cross multiplication. A zero union only meets another zero
            // union (an empty set never overlaps a non-empty one), and the two compare equal.
            (u64::from(self.inter) * u64::from(other.union))
                .cmp(&(u64::from(other.inter) * u64::from(self.union)))
        })
    }
}

/// Best candidate and whether it stands alone at the top.
fn best_of(scores: impl Iterator<Item = (usize, Option<Score>)>) -> Option<usize> {
    let mut best: Option<(usize, Score)> = None;
    let mut tied = false;
    for (i, s) in scores {
        let Some(s) = s else { continue };
        match best {
            None => best = Some((i, s)),
            Some((_, b)) => match s.cmp(b) {
                Ordering::Greater => {
                    best = Some((i, s));
                    tied = false;
                }
                Ordering::Equal => tied = true,
                Ordering::Less => {}
            },
        }
    }
    best.filter(|_| !tied).map(|(i, _)| i)
}

/// Most folders or pages scored per side. The score table is `n_new * n_old`, so a hostile reply
/// with tens of thousands of folders would cost billions of scores. Real phones have far fewer
/// `[inf]`. When either side has more, nothing is scored and every new thing gets a fresh key:
/// scoring only some of them could hide a tie with one left out, and mis-attach (G5).
pub(crate) const MAX_SCORED: usize = 512;

/// For each of `n_new` things, the index of the old thing it reuses the key of.
///
/// `score(i, j)` is `None` when old `j` is not an eligible match for new `i`. A pair matches
/// only when each side's best eligible candidate is the other and that best score is strictly
/// above its runner-up. The result is one to one and does not depend on input order. Past
/// [`MAX_SCORED`] on either side nothing matches.
pub(crate) fn unambiguous_matches(
    n_new: usize,
    n_old: usize,
    score: impl Fn(usize, usize) -> Option<Score>,
) -> Vec<Option<usize>> {
    if n_new > MAX_SCORED || n_old > MAX_SCORED {
        return vec![None; n_new];
    }
    let table: Vec<Vec<Option<Score>>> = (0..n_new)
        .map(|i| (0..n_old).map(|j| score(i, j)).collect())
        .collect();
    let best_new_for_old: Vec<Option<usize>> = (0..n_old)
        .map(|j| best_of((0..n_new).map(|i| (i, table[i][j]))))
        .collect();
    table
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let j = best_of(row.iter().copied().enumerate())?;
            (best_new_for_old[j] == Some(i)).then_some(j)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::DisplayId;

    fn set(ids: &[&str]) -> HashSet<ItemId> {
        ids.iter()
            .map(|s| ItemId::Display(DisplayId::parse(s).unwrap()))
            .collect()
    }

    fn page_scores(new: &[HashSet<ItemId>], old: &[HashSet<ItemId>]) -> Vec<Option<usize>> {
        unambiguous_matches(new.len(), old.len(), |i, j| {
            let s = Score::of(&new[i], &old[j], false);
            s.strong_overlap().then_some(s)
        })
    }

    #[test]
    fn identical_sets_match_one_to_one() {
        let old = [set(&["a", "b"]), set(&["c", "d"])];
        let new = [set(&["c", "d"]), set(&["a", "b"])];
        assert_eq!(page_scores(&new, &old), [Some(1), Some(0)]);
    }

    #[test]
    fn weak_overlap_gets_a_fresh_key() {
        let old = [set(&["a", "b", "c", "d"])];
        let new = [set(&["a", "x", "y", "z"])];
        assert_eq!(page_scores(&new, &old), [None]);
    }

    #[test]
    fn tie_between_old_candidates_is_ambiguous() {
        // New page shares 2 of 4 with each old page: equal score, no winner.
        let old = [set(&["a", "b"]), set(&["c", "d"])];
        let new = [set(&["a", "b", "c", "d"])];
        assert_eq!(page_scores(&new, &old), [None]);
    }

    #[test]
    fn split_page_does_not_double_claim_one_old_key() {
        // One old page split into two new pages: each new page is a strong match for the old
        // one, but the old page's best new candidate is a tie. Neither new page reuses the key.
        let old = [set(&["a", "b", "c", "d"])];
        let new = [set(&["a", "b", "c"]), set(&["b", "c", "d"])];
        assert_eq!(page_scores(&new, &old), [None, None]);
    }

    #[test]
    fn one_clear_winner_among_several() {
        let old = [set(&["a", "b", "c", "d"])];
        let new = [set(&["a", "b", "c", "d", "e"]), set(&["a", "q"])];
        assert_eq!(page_scores(&new, &old), [Some(0), None]);
    }

    #[test]
    fn past_the_cap_nothing_is_scored_and_every_key_is_fresh() {
        for (n_new, n_old) in [(MAX_SCORED + 1, 3), (3, MAX_SCORED + 1)] {
            let scored = std::cell::Cell::new(0usize);
            let m = unambiguous_matches(n_new, n_old, |i, j| {
                scored.set(scored.get() + 1);
                let s = Score::of(&set(&[&format!("p{i}")]), &set(&[&format!("p{j}")]), false);
                s.strong_overlap().then_some(s)
            });
            assert_eq!(scored.get(), 0);
            assert_eq!(m.len(), n_new);
            assert!(m.iter().all(Option::is_none));
        }
    }

    #[test]
    fn a_tie_past_the_cap_does_not_hand_the_key_to_the_first_candidate() {
        // New 0 and new MAX_SCORED both equal old 0. Scoring only the first MAX_SCORED new
        // things would hide the tie and give old 0's key to new 0.
        let same = set(&["a", "b"]);
        let m = unambiguous_matches(MAX_SCORED + 1, 1, |i, _| {
            let new = if i == 0 || i == MAX_SCORED {
                same.clone()
            } else {
                set(&[&format!("p{i}")])
            };
            let s = Score::of(&new, &same, false);
            s.strong_overlap().then_some(s)
        });
        assert_eq!(m[0], None);
    }

    #[test]
    fn name_outranks_overlap() {
        let old = [set(&["a", "b", "c", "d"]), set(&["a", "b"])];
        let new = [set(&["a", "b", "c", "d"])];
        // Old 0 is a perfect overlap. Old 1 has the same name but less overlap. Name wins.
        let m = unambiguous_matches(1, 2, |_, j| {
            let s = Score::of(&new[0], &old[j], j == 1);
            (s.strong_overlap() || s.named_overlap()).then_some(s)
        });
        assert_eq!(m, [Some(1)]);
    }
}
