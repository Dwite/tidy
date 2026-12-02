//! Freehand strokes and their simplification (O§10).
//!
//! A canvas tool collects many points while a finger or a pointer moves. A stroke keeps few: the
//! points go through [`simplify`] (Ramer-Douglas-Peucker) once, at the stroke's end, and a stroke
//! never holds more than [`MAX_STROKE_POINTS`].
//!
//! Simplification is deterministic: the same points and the same `eps` always keep the same
//! points. It runs with an explicit stack, so a long input cannot overflow the call stack, and the
//! input is capped at [`MAX_RAW_POINTS`], so the worst case (quadratic) stays bounded.

use std::sync::Arc;

use super::geom::GridPt;
use super::{Note, Surface};

/// Most points a stored stroke has.
pub const MAX_STROKE_POINTS: usize = 128;

/// Most points [`Stroke::new`] takes. A tool that collects more thins the points first.
pub const MAX_RAW_POINTS: usize = 4096;

/// The tolerance [`Stroke::new`] starts with, in cells: a point that lies within this distance of
/// the line its neighbours make is dropped. A fifth of an icon's radius.
pub const DEFAULT_EPS: f32 = 0.05;

/// The width of a stroke that did not ask for one, in cells.
pub const DEFAULT_WIDTH: f32 = 0.08;

/// The widest stroke, in cells.
pub const MAX_WIDTH: f32 = 2.0;

/// Why a stroke cannot be made.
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
        let mut eps = DEFAULT_EPS;
        let mut points = simplify(raw, eps);
        while points.len() > MAX_STROKE_POINTS {
            // Past the diagonal of the biggest grid only the two ends are left.
            eps *= 2.0;
            points = simplify(raw, eps);
        }
        Ok(Self {
            on,
            points: points.into(),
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

/// Ramer-Douglas-Peucker: the points of `points` that matter at tolerance `eps` (cells).
///
/// The result is a subsequence of `points`: it never has more points, never reorders them, and
/// always keeps the first and the last. A point is dropped when it lies within `eps` of the
/// segment between the kept points around it. A negative or non-finite `eps` counts as `0`, which
/// drops only points on a straight line.
///
/// The farthest point of a run wins, and the first one of equal distance, so the result is the
/// same on every run.
pub fn simplify(points: &[GridPt], eps: f32) -> Vec<GridPt> {
    let n = points.len();
    if n <= 2 {
        return points.to_vec();
    }
    let eps = if eps.is_finite() && eps > 0.0 {
        f64::from(eps)
    } else {
        0.0
    };
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut runs = vec![(0usize, n - 1)];
    while let Some((lo, hi)) = runs.pop() {
        let mut far = 0.0;
        let mut at = None;
        for i in lo + 1..hi {
            let d = distance(points[i], points[lo], points[hi]);
            if d > far {
                far = d;
                at = Some(i);
            }
        }
        if let Some(i) = at
            && far > eps
        {
            keep[i] = true;
            runs.push((lo, i));
            runs.push((i, hi));
        }
    }
    points
        .iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(*p))
        .collect()
}
