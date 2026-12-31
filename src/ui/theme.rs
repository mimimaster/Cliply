use cpui::{Color, Theme};

use crate::contracts::{PanelStyle, ThemeMode, MIN_WINDOW_OPACITY};

/// Inkstone surface palette aligned with `inkstone-kit/packages/tokens/src/tokens.json`.
/// Regions separate strictly by stepped surface fills and subtle wash opacity —
/// zero nested cards and near-zero hairline strokes.
#[derive(Debug, Clone, Copy)]
pub struct InkPalette {
    pub s1: Color,
    pub s2: Color,
    pub s3: Color,
    pub s4: Color,
    pub t1: Color,
    pub t2: Color,
    pub t3: Color,
    pub zhu: Color,
    pub zhu_wash: Color,
    pub hover_wash: Color,
    pub pine: Color,
    pub danger: Color,
    pub danger_wash: Color,
}

pub fn paper_palette() -> InkPalette {
    InkPalette {
        s1: Color::hex(0xefeeeb),
        s2: Color::hex(0xf8f7f5),
        s3: Color::hex(0xfefdfb),
        s4: Color::hex(0xffffff),
        t1: Color::hex(0x1b1b19),
        t2: Color::hex(0x565552),
        t3: Color::hex(0x6c6b68),
        zhu: Color::hex(0xb03a24),
        zhu_wash: Color::hex(0xc6412a).alpha(0.10),
        hover_wash: Color::hex(0x1b1b19).alpha(0.045),
        pine: Color::hex(0x3d7c5e),
        danger: Color::hex(0x9c2e3d),
        danger_wash: Color::hex(0x9c2e3d).alpha(0.10),
    }
}

pub fn ink_palette() -> InkPalette {
    InkPalette {
        s1: Color::hex(0x121211),
        s2: Color::hex(0x171716),
        s3: Color::hex(0x1e1d1c),
        s4: Color::hex(0x272624),
        t1: Color::hex(0xe7e6e3),
        t2: Color::hex(0xa09f9c),
        t3: Color::hex(0x868582),
        zhu: Color::hex(0xe25a3d),
        zhu_wash: Color::hex(0xe25a3d).alpha(0.14),
        hover_wash: Color::hex(0xe7e6e3).alpha(0.06),
        pine: Color::hex(0x5fad85),
        danger: Color::hex(0xd95f6e),
        danger_wash: Color::hex(0xd95f6e).alpha(0.14),
    }
}

pub fn pure_white_palette() -> InkPalette {
    InkPalette {
        s1: Color::hex(0xf4f4f5),
        s2: Color::hex(0xfafafa),
        s3: Color::hex(0xffffff),
        s4: Color::hex(0xffffff),
        t1: Color::hex(0x111113),
        t2: Color::hex(0x52525b),
        t3: Color::hex(0x8e8e93),
        zhu: Color::hex(0x18181b),
        zhu_wash: Color::hex(0x18181b).alpha(0.075),
        hover_wash: Color::hex(0x18181b).alpha(0.04),
        pine: Color::hex(0x16a34a),
        danger: Color::hex(0xdc2626),
        danger_wash: Color::hex(0xdc2626).alpha(0.08),
    }
}

pub fn palette_for(is_dark: bool) -> InkPalette {
    if is_dark {
        ink_palette()
    } else {
        paper_palette()
    }
}

pub fn glass_paper_palette() -> InkPalette {
    // Keep overlays feather-light so native macOS 26 Light `NSGlassEffectView` (`NSAppearanceNameAqua`)
    // drives the authentic Apple Liquid Glass color, refraction, and translucency without milky double-frosting.
    InkPalette {
        s1: Color::hex(0x000000).alpha(0.055),
        s2: Color::hex(0xffffff).alpha(0.04),
        s3: Color::hex(0xffffff).alpha(0.16),
        s4: Color::hex(0xffffff).alpha(0.46),
        t1: Color::hex(0x111114),
        t2: Color::hex(0x3c3c43),
        t3: Color::hex(0x63636a),
        zhu: Color::hex(0xb03a24),
        zhu_wash: Color::hex(0xb03a24).alpha(0.13),
        hover_wash: Color::hex(0x000000).alpha(0.055),
        pine: Color::hex(0x2f7553),
        danger: Color::hex(0x9c2e3d),
        danger_wash: Color::hex(0x9c2e3d).alpha(0.13),
    }
}

pub fn glass_ink_palette() -> InkPalette {
    InkPalette {
        s1: Color::hex(0x000000).alpha(0.18),
        s2: Color::hex(0x141416).alpha(0.18),
        s3: Color::hex(0xffffff).alpha(0.075),
        s4: Color::hex(0xffffff).alpha(0.12),
        t1: Color::hex(0xf5f5f7),
        t2: Color::hex(0xc8c8ce),
        t3: Color::hex(0x9898a0),
        zhu: Color::hex(0xe86346),
        zhu_wash: Color::hex(0xe25a3d).alpha(0.24),
        hover_wash: Color::hex(0xffffff).alpha(0.08),
        pine: Color::hex(0x5fad85),
        danger: Color::hex(0xf0717f),
        danger_wash: Color::hex(0xd95f6e).alpha(0.22),
    }
}

fn scale_surface_alpha(color: Color, factor: f32) -> Color {
    color.alpha((color.a * factor).clamp(0.0, 1.0))
}

fn clamp_opacity(opacity: f32) -> f32 {
    opacity.clamp(f32::from(MIN_WINDOW_OPACITY) / 100.0, 1.0)
}

pub fn palette_for_style(is_dark: bool, style: PanelStyle, opacity: f32) -> InkPalette {
    let factor = clamp_opacity(opacity);
    let mut palette = match style {
        PanelStyle::Inkstone => palette_for(is_dark),
        PanelStyle::PureWhite => pure_white_palette(),
        PanelStyle::LiquidGlass => {
            if is_dark {
                glass_ink_palette()
            } else {
                glass_paper_palette()
            }
        }
    };
    if factor < 1.0 {
        palette.s1 = scale_surface_alpha(palette.s1, factor);
        palette.s2 = scale_surface_alpha(palette.s2, factor);
        palette.s3 = scale_surface_alpha(palette.s3, factor);
        palette.s4 = scale_surface_alpha(palette.s4, factor);
    }
    palette
}

pub fn themes_for_style(style: PanelStyle) -> (Theme, Theme) {
    themes_for_appearance(style, ThemeMode::System, 1.0)
}

pub fn themes_for_appearance(style: PanelStyle, mode: ThemeMode, opacity: f32) -> (Theme, Theme) {
    let factor = clamp_opacity(opacity);
    let (light, dark) = match style {
        PanelStyle::Inkstone => (
            paper_theme_with_opacity(factor),
            ink_theme_with_opacity(factor),
        ),
        PanelStyle::PureWhite => {
            let pure = pure_white_theme_with_opacity(factor);
            return (pure.clone(), pure);
        }
        PanelStyle::LiquidGlass => (
            glass_paper_theme_with_opacity(factor),
            glass_ink_theme_with_opacity(factor),
        ),
    };
    match mode {
        ThemeMode::System => (light, dark),
        ThemeMode::Light => (light, light),
        ThemeMode::Dark => (dark, dark),
    }
}

pub fn glass_paper_theme() -> Theme {
    glass_paper_theme_with_opacity(1.0)
}

fn glass_paper_theme_with_opacity(opacity: f32) -> Theme {
    let p = palette_for_style(false, PanelStyle::LiquidGlass, opacity);
    let mut t = paper_theme();
    // Use white RGB with alpha 0 so `Theme::is_dark()` (luminance < 0.5) stays `false`
    // and CPUI text antialiasing targets light glass backgrounds.
    t.background = Color::hex(0xffffff).alpha(0.0);
    // Keep overlay/control surface at base glass opacity so selects, toasts, and pills stay legible.
    t.surface = glass_paper_palette().s4;
    t.muted = p.s1;
    t.foreground = p.t1;
    t.muted_foreground = p.t3;
    t.border = Color::hex(0x000000).alpha(0.06);
    t.border_strong = Color::hex(0x000000).alpha(0.14);
    t.accent = p.zhu;
    t.selection = p.zhu_wash;
    t.secondary = p.s1;
    t.secondary_foreground = p.t2;
    t.danger = p.danger;
    t.success = p.pine;
    // CPUI 0.4.3 passes `covered` inner-rect to shadow rendering unconditionally, which
    // produces 4 dark corner notches behind translucent pills; disable widget drop shadow on glass.
    t.shadow = Color::hex(0x000000).alpha(0.0);
    t
}

pub fn glass_ink_theme() -> Theme {
    glass_ink_theme_with_opacity(1.0)
}

fn glass_ink_theme_with_opacity(opacity: f32) -> Theme {
    let p = palette_for_style(true, PanelStyle::LiquidGlass, opacity);
    let mut t = ink_theme();
    t.background = Color::hex(0x000000).alpha(0.0);
    t.surface = Color::hex(0xffffff).alpha(0.16);
    t.muted = p.s1;
    t.foreground = p.t1;
    t.muted_foreground = p.t3;
    t.border = Color::hex(0xffffff).alpha(0.06);
    t.border_strong = Color::hex(0xffffff).alpha(0.14);
    t.accent = p.zhu;
    t.selection = p.zhu_wash;
    t.secondary = p.s4;
    t.secondary_foreground = p.t2;
    t.danger = p.danger;
    t.success = p.pine;
    t.shadow = Color::hex(0x000000).alpha(0.0);
    t
}

pub fn pure_white_theme() -> Theme {
    pure_white_theme_with_opacity(1.0)
}

fn pure_white_theme_with_opacity(opacity: f32) -> Theme {
    let p = palette_for_style(false, PanelStyle::PureWhite, opacity);
    let mut t = Theme::light();
    t.background = if opacity < 1.0 {
        Color::hex(0xffffff).alpha(0.0)
    } else {
        p.s3
    };
    // Keep popup/select/toast/slider-thumb surfaces opaque pure white.
    t.surface = pure_white_palette().s3;
    t.muted = p.s1;
    t.foreground = p.t1;
    t.muted_foreground = p.t3;
    t.border = Color::hex(0x18181b).alpha(0.06);
    t.border_strong = Color::hex(0x18181b).alpha(0.14);
    t.accent = p.zhu;
    t.accent_hover = Color::hex(0x27272a);
    t.accent_active = p.zhu;
    t.accent_foreground = Color::hex(0xffffff);
    t.secondary = p.s1;
    t.secondary_foreground = p.t2;
    t.danger = p.danger;
    t.danger_hover = p.danger;
    t.danger_active = p.danger;
    t.danger_foreground = Color::hex(0xffffff);
    t.success = p.pine;
    t.ring = p.zhu.alpha(0.35);
    t.selection = p.zhu_wash;
    t.shadow = if opacity < 1.0 {
        Color::hex(0x000000).alpha(0.0)
    } else {
        Color::hex(0x18181b).alpha(0.06)
    };
    t.radius_sm = 5.0;
    t.radius = 8.0;
    t.radius_lg = 12.0;
    t.row_height = 50.0;
    t.control_height_sm = 26.0;
    t.control_height = 30.0;
    t
}

pub fn paper_theme() -> Theme {
    paper_theme_with_opacity(1.0)
}

fn paper_theme_with_opacity(opacity: f32) -> Theme {
    let p = palette_for_style(false, PanelStyle::Inkstone, opacity);
    let mut t = Theme::light();
    t.background = if opacity < 1.0 {
        Color::hex(0xffffff).alpha(0.0)
    } else {
        p.s2
    };
    // Keep popup/select/toast/slider-thumb surfaces opaque so overlays never bleed into content below.
    t.surface = paper_palette().s3;
    t.muted = p.s1;
    t.foreground = p.t1;
    t.muted_foreground = p.t3;
    // Ultra-subtle border so built-in CPUI widgets stay crisp without cluttering layout.
    t.border = Color::hex(0x1b1b19).alpha(0.05);
    t.border_strong = Color::hex(0x1b1b19).alpha(0.12);
    t.accent = p.zhu;
    t.accent_hover = Color::hex(0xd4553d);
    t.accent_active = p.zhu;
    t.accent_foreground = Color::hex(0xfff7f0);
    t.secondary = p.s1;
    t.secondary_foreground = p.t2;
    t.danger = p.danger;
    t.danger_hover = p.danger;
    t.danger_active = p.danger;
    t.danger_foreground = Color::hex(0xffffff);
    t.success = p.pine;
    t.ring = p.zhu.alpha(0.45);
    t.selection = p.zhu_wash;
    t.shadow = if opacity < 1.0 {
        Color::hex(0x000000).alpha(0.0)
    } else {
        Color::hex(0x1b1b19).alpha(0.06)
    };
    t.radius_sm = 5.0;
    t.radius = 8.0;
    t.radius_lg = 12.0;
    t.row_height = 50.0;
    t.control_height_sm = 26.0;
    t.control_height = 30.0;
    t
}

pub fn ink_theme() -> Theme {
    ink_theme_with_opacity(1.0)
}

fn ink_theme_with_opacity(opacity: f32) -> Theme {
    let p = palette_for_style(true, PanelStyle::Inkstone, opacity);
    let mut t = Theme::dark();
    t.background = if opacity < 1.0 {
        Color::hex(0x000000).alpha(0.0)
    } else {
        p.s2
    };
    t.surface = ink_palette().s3;
    t.muted = p.s1;
    t.foreground = p.t1;
    t.muted_foreground = p.t3;
    t.border = Color::hex(0xe7e6e3).alpha(0.055);
    t.border_strong = Color::hex(0xe7e6e3).alpha(0.14);
    t.accent = p.zhu;
    t.accent_hover = Color::hex(0xf07054);
    t.accent_active = p.zhu;
    t.accent_foreground = Color::hex(0x1c0b07);
    t.secondary = p.s4;
    t.secondary_foreground = p.t2;
    t.danger = p.danger;
    t.danger_hover = p.danger;
    t.danger_active = p.danger;
    t.danger_foreground = Color::hex(0x1c0b07);
    t.success = p.pine;
    t.ring = p.zhu.alpha(0.5);
    t.selection = p.zhu_wash;
    t.shadow = if opacity < 1.0 {
        Color::hex(0x000000).alpha(0.0)
    } else {
        Color::hex(0x000000).alpha(0.28)
    };
    t.radius_sm = 5.0;
    t.radius = 8.0;
    t.radius_lg = 12.0;
    t.row_height = 50.0;
    t.control_height_sm = 26.0;
    t.control_height = 30.0;
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_light_theme_reports_light_luminance_and_mode_overrides_work() {
        assert!(!glass_paper_theme().is_dark());
        assert!(glass_ink_theme().is_dark());
        let (l, d) = themes_for_appearance(PanelStyle::LiquidGlass, ThemeMode::Light, 1.0);
        assert!(!l.is_dark() && !d.is_dark());
        let (l, d) = themes_for_appearance(PanelStyle::LiquidGlass, ThemeMode::Dark, 0.30);
        assert!(l.is_dark() && d.is_dark());
        assert!((l.surface.a - 0.16).abs() < 1e-4);
        let (gl, _) = themes_for_appearance(PanelStyle::LiquidGlass, ThemeMode::Light, 0.30);
        assert!((gl.surface.a - glass_paper_palette().s4.a).abs() < 1e-4);
        let (il, id) = themes_for_appearance(PanelStyle::Inkstone, ThemeMode::System, 0.30);
        assert!(!il.is_dark() && id.is_dark());
        assert_eq!(il.background.a, 0.0);
        assert_eq!(id.background.a, 0.0);
        assert_eq!(il.surface.a, 1.0);
        assert_eq!(id.surface.a, 1.0);
        let p = palette_for_style(false, PanelStyle::Inkstone, 0.5);
        assert!((p.s2.a - 0.5).abs() < 1e-4);
        assert_eq!(p.t1.a, 1.0);
        let (pw_l, pw_d) = themes_for_appearance(PanelStyle::PureWhite, ThemeMode::Dark, 1.0);
        assert!(!pw_l.is_dark() && !pw_d.is_dark());
        assert_eq!(pw_l.surface, Color::hex(0xffffff));
        let (pw_t, _) = themes_for_appearance(PanelStyle::PureWhite, ThemeMode::System, 0.65);
        assert_eq!(pw_t.background.a, 0.0);
        assert_eq!(pw_t.surface.a, 1.0);
    }
}
