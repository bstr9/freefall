//! Freefall design tokens for the Windows and Linux UI: the same palette,
//! radii and motion as the macOS app's `Theme.swift` (light and dark).

use egui::{Color32, CornerRadius};

fn hex(v: u32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied((v >> 16) as u8, (v >> 8) as u8, v as u8, a)
}

/// Light/dark colour from two hex values (alpha optional), resolved by whether
/// egui's active theme is dark.
#[derive(Debug, Clone, Copy)]
pub struct Dyn {
    pub light: u32,
    pub dark: u32,
    pub la: u8,
    pub da: u8,
}

impl Dyn {
    pub const fn new(light: u32, dark: u32) -> Self {
        Dyn {
            light,
            dark,
            la: 255,
            da: 255,
        }
    }
    pub const fn alpha(light: u32, dark: u32, la: u8, da: u8) -> Self {
        Dyn { light, dark, la, da }
    }
    pub fn get(&self, dark: bool) -> Color32 {
        if dark {
            hex(self.dark, self.da)
        } else {
            hex(self.light, self.la)
        }
    }
}

/// The palette from `Theme.Palette` in the macOS app.
pub mod palette {
    use super::Dyn;

    pub const CANOPY: Dyn = Dyn::new(0xFF6233, 0xFF7246);
    pub const CANOPY_HI: Dyn = Dyn::new(0xFF8F61, 0xFF9C73);
    pub const CANOPY_DEEP: Dyn = Dyn::new(0xE34A1C, 0xF0582B);
    pub const CANOPY_SOFT: Dyn = Dyn::alpha(0xFF6233, 0xFF7246, 31, 41);
    pub const SKY: Dyn = Dyn::new(0x5E9BFF, 0x7EAFFF);
    pub const HOLD: Dyn = Dyn::new(0xF2A600, 0xFFBB2E);
    pub const HOLD_DEEP: Dyn = Dyn::new(0xD48A00, 0xE8A010);
    pub const CUTAWAY: Dyn = Dyn::new(0xE3365A, 0xFF5577);
    pub const LANDED: Dyn = Dyn::new(0x1FA971, 0x38C98B);
    pub const INK: Dyn = Dyn::new(0x15171C, 0xF3F4F7);
    pub const INK2: Dyn = Dyn::new(0x5A606C, 0xA4A9B5);
    pub const INK3: Dyn = Dyn::new(0x8C919C, 0x6D7380);
    pub const HAIRLINE: Dyn = Dyn::alpha(0x15171C, 0xFFFFFF, 26, 23);
    pub const HAIRLINE_STRONG: Dyn = Dyn::alpha(0x15171C, 0xFFFFFF, 41, 41);
    pub const SURFACE: Dyn = Dyn::new(0xFFFFFF, 0x1D1F26);
    pub const SURFACE_SUNKEN: Dyn = Dyn::new(0xF2F3F5, 0x15171C);
    pub const MATERIAL_TINT: Dyn = Dyn::alpha(0xFFFFFF, 0x1E2028, 184, 199);
}

/// Radius tokens from `Theme.Radius`.
pub mod radius {
    pub const BUBBLE: u8 = 14;
    pub const POPOVER: u8 = 14;
    pub const CARD: u8 = 10;
    pub const FIELD: u8 = 8;
    pub const BUTTON: u8 = 7;
    pub const SEGMENT: u8 = 7;
    pub const KEYCAP: u8 = 8;
}

/// Motion and companion constants from `Theme.Buddy` / `Theme.Motion`.
pub mod buddy {
    pub const SIZE: f32 = 28.0;
    /// Tip of the drop in its own 28x28 box.
    pub const TIP: (f32, f32) = (3.0, 3.0);
    pub const TIP_TO_CENTER: (f32, f32) = (13.0, 13.0);
    pub const REST_OFFSET: (f32, f32) = (24.0, 20.0);
    pub const BREATH_PERIOD: f64 = 3.6;
    pub const TRAIL_SAMPLES: usize = 12;
    pub const TRAIL_STEP: f64 = 0.022;
    pub const MAX_TILT: f64 = 40.0;
    pub const PILL_GAP: f32 = 22.0;

    /// How long the companion takes to fly `d` points (0.55-1.2 s).
    pub fn flight_duration(d: f32) -> f64 {
        (d / 900.0).clamp(0.55, 1.2) as f64
    }
    /// Arc height for a flight of `d` points.
    pub fn arc_lift(d: f32) -> f32 {
        (d * 0.22).min(110.0)
    }
}

/// Build a rounded-corner value.
pub fn corner(r: u8) -> CornerRadius {
    CornerRadius::same(r)
}
