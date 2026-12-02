//! Freehand strokes and their simplification (O§10).
//!
//! A canvas tool collects many points while a finger or a pointer moves. A stroke keeps few: the
//! points go through Ramer-Douglas-Peucker once, at the stroke's end, and a stroke never holds
//! more than [`MAX_STROKE_POINTS`].
//!
//! Simplification is deterministic: the same points and the same `eps` always keep the same
//! points. It runs with an explicit stack, so a long input cannot overflow the call stack. Every
//! entry point refuses more than [`MAX_RAW_POINTS`] points, so the worst case (quadratic: at most
//! `n * (n - 1) / 2` distance tests for `n` points) stays bounded. [`Stroke::new`] makes one pass
//! whatever the tolerance it ends at.
//!
//! A closed stroke stays a loop: its thinning keeps the first point, the last point and the point
//! farthest from the first, so a lasso of three points or more never becomes a line.

use std::sync::Arc;

use super::geom::GridPt;
use super::{Note, Surface};

/// Most points a stored stroke has.
pub const MAX_STROKE_POINTS: usize = 128;

/// Most points [`Stroke::new`] and [`simplify`] take. A tool that collects more thins the points
/// first.
pub const MAX_RAW_POINTS: usize = 4096;

/// The tolerance [`Stroke::new`] starts with, in cells: a point that lies within this distance of
/// the line its neighbours make is dropped. A fifth of an icon's radius.
pub const DEFAULT_EPS: f32 = 0.05;

/// The width of a stroke that did not ask for one, in cells.
pub const DEFAULT_WIDTH: f32 = 0.08;

/// The widest stroke, in cells.
pub const MAX_WIDTH: f32 = 2.0;

/// Why a stroke cannot be made, or points cannot be simplified.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StrokeError {
    #[error("a stroke needs at least one point")]
    Empty,
    #[error("a stroke takes at most {MAX_RAW_POINTS} points, thin them first")]
    TooManyPoints,
    #[error("stroke width must be a number above 0 and at most {MAX_WIDTH}")]
    BadWidth,
}

/// A freehand line or loop on one surface.
#[derive(Clone, Debug, PartialEq)]
pub struct Stroke {
    on: Surface,
    points: Arc<[GridPt]>,
    width: f32,
    closed: bool,
    note: Option<Note>,
}

impl Stroke {
    /// A stroke from the points a tool collected, thinned to at most [`MAX_STROKE_POINTS`].
    ///
    /// The thinning starts at [`DEFAULT_EPS`] and doubles the tolerance until the points fit, so
    /// the first and the last point always stay.
    pub fn new(on: Surface, raw: &[GridPt], closed: bool) -> Result<Self, StrokeError> {
        if raw.is_empty() {
            return Err(StrokeError::Empty);
        }
        if raw.len() > MAX_RAW_POINTS {
            return Err(StrokeError::TooManyPoints);
        }
        let mut work = 0;
        let rank = if closed {
            loop_rank(raw, DEFAULT_EPS, &mut work)
        } else {
            rank(raw, DEFAULT_EPS, &mut work)
        };
        let mut eps = f64::from(DEFAULT_EPS);
        // Past the diagonal of the biggest grid only the kept ends are left.
        while rank.iter().filter(|r| **r > eps).count() > MAX_STROKE_POINTS {
            eps *= 2.0;
        }
        Ok(Self {
            on,
            points: pick(raw, &rank, eps).into(),
            width: DEFAULT_WIDTH,
            closed,
            note: None,
        })
    }

    /// A stroke read back from a stored form: the points are the stored ones, not thinned again.
    pub(crate) fn stored(
        on: Surface,
        points: Vec<GridPt>,
        width: f32,
        closed: bool,
        note: Option<Note>,
    ) -> Result<Self, StrokeError> {
        if points.is_empty() {
            return Err(StrokeError::Empty);
        }
        if points.len() > MAX_STROKE_POINTS {
            return Err(StrokeError::TooManyPoints);
        }
        let stroke = Self {
            on,
            points: points.into(),
            width: DEFAULT_WIDTH,
            closed,
            note,
        };
        stroke.with_width(width)
    }

    /// The same stroke with a width in cells, above `0` and at most [`MAX_WIDTH`].
    pub fn with_width(mut self, width: f32) -> Result<Self, StrokeError> {
        if width.is_finite() && width > 0.0 && width <= MAX_WIDTH {
            self.width = width;
            Ok(self)
        } else {
            Err(StrokeError::BadWidth)
        }
    }

    /// The same stroke with a note.
    #[must_use]
    pub fn with_note(mut self, note: Note) -> Self {
        self.note = Some(note);
        self
    }

    pub fn on(&self) -> Surface {
        self.on
    }

    /// The kept points: at least one, at most [`MAX_STROKE_POINTS`].
    pub fn points(&self) -> &[GridPt] {
        &self.points
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    /// A closed stroke is a loop: its last point joins its first.
    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn note(&self) -> Option<&Note> {
        self.note.as_ref()
    }
}

/// Distance from `p` to the segment `a b`.
fn distance(p: GridPt, a: GridPt, b: GridPt) -> f64 {
    let (px, py) = (f64::from(p.x()), f64::from(p.y()));
    let (ax, ay) = (f64::from(a.x()), f64::from(a.y()));
    let (bx, by) = (f64::from(b.x()), f64::from(b.y()));
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
    };
    let (qx, qy) = (ax + t * dx, ay + t * dy);
    ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
}

/// A negative or non-finite tolerance counts as `0`.
fn tolerance(eps: f32) -> f64 {
    if eps.is_finite() && eps > 0.0 {
        f64::from(eps)
    } else {
        0.0
    }
}

/// The rank of every point under Ramer-Douglas-Peucker: the point is kept at tolerance `e` when
/// its rank is above `e`. The ends rank infinite. `floor` prunes: a run whose farthest point is
/// within it is not split, so its points rank `0`.
///
/// A run is split at its farthest point, the first of equal distance. The point ranks the smaller
/// of its distance and the rank of the split that made its run, so a point is kept at `e` exactly
/// when every split above it is kept at `e`: one pass gives the result of every tolerance.
///
/// `work` grows by one per distance test: at most `n * (n - 1) / 2` for `n` points.
fn rank(points: &[GridPt], floor: f32, work: &mut u64) -> Vec<f64> {
    let n = points.len();
    let mut out = vec![0.0; n];
    if n == 0 {
        return out;
    }
    out[0] = f64::INFINITY;
    out[n - 1] = f64::INFINITY;
    let floor = tolerance(floor);
    let mut runs = vec![(0usize, n - 1, f64::INFINITY)];
    while let Some((lo, hi, cap)) = runs.pop() {
        let mut far = 0.0;
        let mut at = None;
        for i in lo + 1..hi {
            *work += 1;
            let d = distance(points[i], points[lo], points[hi]);
            if d > far {
                far = d;
                at = Some(i);
            }
        }
        if let Some(i) = at
            && far > floor
        {
            let r = far.min(cap);
            out[i] = r;
            runs.push((lo, i, r));
            runs.push((i, hi, r));
        }
    }
    out
}

/// [`rank`] of a loop: the point farthest from the first (the first of equal distance, never an
/// end) ranks infinite too, and each half ranks on its own. A loop of three points or more keeps
/// three.
fn loop_rank(points: &[GridPt], floor: f32, work: &mut u64) -> Vec<f64> {
    let n = points.len();
    if n < 3 {
        return rank(points, floor, work);
    }
    let mut far = -1.0;
    let mut split = 1;
    for (i, p) in points.iter().enumerate().take(n - 1).skip(1) {
        *work += 1;
        let d = distance(*p, points[0], points[0]);
        if d > far {
            far = d;
            split = i;
        }
    }
    let mut out = rank(&points[..=split], floor, work);
    out.pop();
    out.extend(rank(&points[split..], floor, work));
    out
}

fn pick(points: &[GridPt], rank: &[f64], eps: f64) -> Vec<GridPt> {
    points
        .iter()
        .zip(rank)
        .filter_map(|(p, r)| (*r > eps).then_some(*p))
        .collect()
}

/// Ramer-Douglas-Peucker: the points of `points` that matter at tolerance `eps` (cells).
///
/// The result is a subsequence of `points`: it never has more points, never reorders them, and
/// always keeps the first and the last. A point is dropped when it lies within `eps` of the
/// segment between the kept points around it. A negative or non-finite `eps` counts as `0`, which
/// drops only points on a straight line.
///
/// The farthest point of a run wins, and the first one of equal distance, so the result is the
/// same on every run.
///
/// # Errors
///
/// [`StrokeError::TooManyPoints`] for more than [`MAX_RAW_POINTS`] points, before any work.
pub fn simplify(points: &[GridPt], eps: f32) -> Result<Vec<GridPt>, StrokeError> {
    let mut work = 0;
    simplify_counted(points, eps, &mut work)
}

/// [`simplify`], counting distance tests in `work`.
pub(crate) fn simplify_counted(
    points: &[GridPt],
    eps: f32,
    work: &mut u64,
) -> Result<Vec<GridPt>, StrokeError> {
    if points.len() > MAX_RAW_POINTS {
        return Err(StrokeError::TooManyPoints);
    }
    let r = rank(points, eps, work);
    Ok(pick(points, &r, tolerance(eps)))
}

/// [`Stroke::new`]'s work: distance tests for `raw`, closed or not.
#[cfg(test)]
pub(crate) fn thin_work(raw: &[GridPt], closed: bool) -> u64 {
    let mut work = 0;
    if closed {
        loop_rank(raw, DEFAULT_EPS, &mut work);
    } else {
        rank(raw, DEFAULT_EPS, &mut work);
    }
    work
}
