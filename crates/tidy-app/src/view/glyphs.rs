//! Line glyphs drawn from path data (24 × 24 grid, round caps), so they scale and take any
//! colour. The shapes are the common "undo", "check" and "folder" forms.

use rune::{Color, El, LineCap, Shape, canvas};

pub const UNDO: &[&str] = &[
    "M9 14 4 9l5-5",
    "M4 9h10.5a5.5 5.5 0 0 1 5.5 5.5a5.5 5.5 0 0 1-5.5 5.5H11",
];
pub const REDO: &[&str] = &[
    "m15 14 5-5-5-5",
    "M20 9H9.5A5.5 5.5 0 0 0 4 14.5A5.5 5.5 0 0 0 9.5 20H13",
];
pub const CHECK: &[&str] = &["M20 6 9 17l-5-5"];
pub const PHONE: &[&str] = &[
    "M7 2h10a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2z",
    "M11 18h2",
];
pub const FOLDER: &[&str] = &[
    "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z",
];
pub const MOVE: &[&str] = &[
    "m5 9-3 3 3 3",
    "m9 5 3-3 3 3",
    "m15 19-3 3-3-3",
    "m19 9 3 3-3 3",
    "M2 12h20",
    "M12 2v20",
];
pub const REORDER: &[&str] = &["m21 16-4 4-4-4", "M17 20V4", "m3 8 4-4 4 4", "M7 4v16"];
pub const PAGE: &[&str] = &[
    "M6 2h9l5 5v13a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2z",
    "M15 2v5h5",
];
pub const ALERT: &[&str] = &[
    "m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3",
    "M12 9v4",
    "M12 17h.01",
];
pub const RESTORE: &[&str] = &[
    "M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8",
    "M3 3v5h5",
];
pub const PLUS: &[&str] = &["M5 12h14", "M12 5v14"];
pub const LIBRARY: &[&str] = &["m16 6 4 14", "M12 6v14", "M8 8v12", "M4 4v16"];
pub const PIN: &[&str] = &[
    "M12 17v5",
    "M9 10.76V7a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v3.76l2 1.5V15H7v-2.74z",
];
pub const PENCIL: &[&str] = &["M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"];
pub const INFO: &[&str] = &[
    "M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20z",
    "M12 16v-4",
    "M12 8h.01",
];
pub const ARC: &[&str] = &["M21 12a9 9 0 1 1-6.22-8.56"];

/// A glyph `size` points square, stroked `width` points wide on the 24-point grid.
#[must_use]
pub fn glyph(paths: &[&str], size: f32, width: f32, color: Color) -> El {
    let mut shape = Shape::new().view_box(24.0, 24.0);
    for d in paths {
        shape = shape.stroke_svg(d, width, LineCap::Round, color);
    }
    canvas(shape).size(size, size)
}
