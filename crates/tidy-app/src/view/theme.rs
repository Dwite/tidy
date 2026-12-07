//! Colours and type, as macOS Sonoma and Sequoia draw their system apps: quiet neutrals, one
//! blue accent, hairline separators, and a type scale that steps by whole points.

use rune::{Color, TextStyle, oklch, oklcha};

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    /// Behind everything, where the sidebar material is unavailable.
    pub window: Color,
    pub canvas: Color,
    pub canvas_glow: Color,
    pub sidebar: Color,
    pub inspector: Color,
    pub separator: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_tertiary: Color,
    pub accent: Color,
    /// The fill of the primary button: dark enough that its white label reads at 4.5:1 or more.
    pub accent_fill: Color,
    pub accent_text: Color,
    pub accent_soft: Color,
    /// A selected sidebar row while the window is in the background.
    pub selection_inactive: Color,
    pub control: Color,
    pub control_border: Color,
    pub hover: Color,
    pub pressed: Color,
    pub card: Color,
    pub scrim: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub bezel: Color,
    pub frame: Color,
    pub wallpaper: [Color; 2],
    pub glow: [Color; 2],
    pub glass: Color,
    pub glass_edge: Color,
    pub label: Color,
    pub shadow: Color,
}

impl Theme {
    #[must_use]
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                window: oklch(0.2, 0.004, 270.0),
                canvas: oklch(0.185, 0.004, 270.0),
                canvas_glow: oklcha(0.4, 0.05, 265.0, 0.28),
                sidebar: oklcha(0.275, 0.006, 270.0, 0.82),
                inspector: oklch(0.235, 0.005, 270.0),
                separator: oklcha(0.0, 0.0, 0.0, 0.55),
                text: oklch(0.96, 0.002, 270.0),
                text_secondary: oklcha(0.96, 0.002, 270.0, 0.62),
                text_tertiary: oklcha(0.96, 0.002, 270.0, 0.38),
                accent: oklch(0.64, 0.19, 256.0),
                accent_fill: oklch(0.55, 0.19, 256.0),
                accent_text: oklch(0.75, 0.15, 250.0),
                accent_soft: oklcha(0.64, 0.19, 256.0, 0.22),
                selection_inactive: oklcha(1.0, 0.0, 0.0, 0.12),
                control: oklcha(1.0, 0.0, 0.0, 0.1),
                control_border: oklcha(1.0, 0.0, 0.0, 0.12),
                hover: oklcha(1.0, 0.0, 0.0, 0.07),
                pressed: oklcha(1.0, 0.0, 0.0, 0.13),
                card: oklch(0.285, 0.006, 270.0),
                scrim: oklcha(0.0, 0.0, 0.0, 0.5),
                success: oklch(0.74, 0.17, 150.0),
                warning: oklch(0.8, 0.15, 75.0),
                danger: oklch(0.68, 0.2, 25.0),
                bezel: oklch(0.1, 0.0, 0.0),
                frame: oklch(0.36, 0.006, 270.0),
                wallpaper: [oklch(0.4, 0.13, 275.0), oklch(0.22, 0.09, 330.0)],
                glow: [
                    oklcha(0.62, 0.17, 230.0, 0.55),
                    oklcha(0.55, 0.18, 350.0, 0.4),
                ],
                glass: oklcha(1.0, 0.0, 0.0, 0.16),
                glass_edge: oklcha(1.0, 0.0, 0.0, 0.14),
                label: oklch(0.98, 0.0, 0.0),
                shadow: oklcha(0.0, 0.0, 0.0, 0.5),
            }
        } else {
            Self {
                dark,
                window: oklch(0.96, 0.002, 260.0),
                canvas: oklch(0.955, 0.004, 262.0),
                canvas_glow: oklcha(0.99, 0.01, 250.0, 0.9),
                sidebar: oklcha(0.945, 0.004, 262.0, 0.8),
                inspector: oklch(0.985, 0.001, 260.0),
                separator: oklcha(0.0, 0.0, 0.0, 0.09),
                text: oklch(0.22, 0.008, 265.0),
                text_secondary: oklcha(0.22, 0.008, 265.0, 0.62),
                text_tertiary: oklcha(0.22, 0.008, 265.0, 0.4),
                accent: oklch(0.6, 0.2, 257.0),
                accent_fill: oklch(0.54, 0.2, 257.0),
                accent_text: oklch(0.55, 0.2, 257.0),
                accent_soft: oklcha(0.6, 0.2, 257.0, 0.13),
                selection_inactive: oklcha(0.0, 0.0, 0.0, 0.1),
                control: oklch(1.0, 0.0, 0.0),
                control_border: oklcha(0.0, 0.0, 0.0, 0.12),
                hover: oklcha(0.0, 0.0, 0.0, 0.055),
                pressed: oklcha(0.0, 0.0, 0.0, 0.1),
                card: oklch(1.0, 0.0, 0.0),
                scrim: oklcha(0.15, 0.01, 265.0, 0.32),
                success: oklch(0.62, 0.17, 150.0),
                warning: oklch(0.7, 0.16, 70.0),
                danger: oklch(0.6, 0.22, 25.0),
                bezel: oklch(0.18, 0.0, 0.0),
                frame: oklch(0.78, 0.004, 262.0),
                wallpaper: [oklch(0.74, 0.12, 235.0), oklch(0.68, 0.14, 330.0)],
                glow: [
                    oklcha(0.9, 0.12, 200.0, 0.6),
                    oklcha(0.85, 0.14, 350.0, 0.5),
                ],
                glass: oklcha(1.0, 0.0, 0.0, 0.3),
                glass_edge: oklcha(1.0, 0.0, 0.0, 0.4),
                label: oklch(1.0, 0.0, 0.0),
                shadow: oklcha(0.2, 0.02, 265.0, 0.28),
            }
        }
    }
}

/// The type scale. Sizes follow macOS: 13 body, 11 caption, 15 title.
pub mod ty {
    use super::TextStyle;

    /// A sheet's title.
    pub const SHEET_TITLE: TextStyle = TextStyle::new(15.0, 700.0);
    pub const TITLE: TextStyle = TextStyle::new(15.0, 650.0);
    pub const HEADLINE: TextStyle = TextStyle::new(13.0, 650.0);
    pub const BODY: TextStyle = TextStyle::new(13.0, 450.0);
    pub const BODY_EMPHASIS: TextStyle = TextStyle::new(13.0, 590.0);
    pub const CALLOUT: TextStyle = TextStyle::new(12.0, 450.0);
    pub const CALLOUT_EMPHASIS: TextStyle = TextStyle::new(12.0, 590.0);
    pub const CAPTION: TextStyle = TextStyle::new(11.0, 500.0);
    pub const SECTION: TextStyle = TextStyle::new(11.0, 650.0);
}
