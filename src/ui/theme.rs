use cpui::{Color, Theme};

use crate::contracts::PanelStyle;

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

pub fn palette_for(is_dark: bool) -> InkPalette {
    if is_dark {
        ink_palette()
    } else {
        paper_palette()
    }
}

pub fn glass_paper_palette() -> InkPalette {
    InkPalette {
        s1: Color::hex(0x1b1b19).alpha(0.06),
        s2: Color::hex(0xffffff).alpha(0.22),
        s3: Color::hex(0xffffff).alpha(0.42),
        s4: Color::hex(0xffffff).alpha(0.58),
        t1: Color::hex(0x161618),
        t2: Color::hex(0x46464a),
        t3: Color::hex(0x68686e),
        zhu: Color::hex(0xb03a24),
        zhu_wash: Color::hex(0xb03a24).alpha(0.14),
        hover_wash: Color::hex(0x1b1b19).alpha(0.06),
        pine: Color::hex(0x3d7c5e),
        danger: Color::hex(0x9c2e3d),
        danger_wash: Color::hex(0x9c2e3d).alpha(0.14),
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

pub fn palette_for_style(is_dark: bool, style: PanelStyle) -> InkPalette {
    match style {
        PanelStyle::Inkstone => palette_for(is_dark),
        PanelStyle::LiquidGlass => {
            if is_dark {
                glass_ink_palette()
            } else {
                glass_paper_palette()
            }
        }
    }
}

pub fn themes_for_style(style: PanelStyle) -> (Theme, Theme) {
    match style {
        PanelStyle::Inkstone => (paper_theme(), ink_theme()),
        PanelStyle::LiquidGlass => (glass_paper_theme(), glass_ink_theme()),
    }
}

pub fn glass_paper_theme() -> Theme {
    let p = glass_paper_palette();
    let mut t = paper_theme();
    t.background = Color::hex(0x000000).alpha(0.0);
    t.surface = p.s3;
    t.muted = p.s1;
    t.foreground = p.t1;
    t.muted_foreground = p.t3;
    t.border = Color::hex(0x1b1b19).alpha(0.06);
    t.border_strong = Color::hex(0x1b1b19).alpha(0.14);
    t.accent = p.zhu;
    t.selection = p.zhu_wash;
    t.secondary = p.s1;
    t.secondary_foreground = p.t2;
    t.danger = p.danger;
    t.success = p.pine;
    t
}

pub fn glass_ink_theme() -> Theme {
    let p = glass_ink_palette();
    let mut t = ink_theme();
    t.background = Color::hex(0x000000).alpha(0.0);
    t.surface = p.s3;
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
    t
}

pub fn paper_theme() -> Theme {
    let p = paper_palette();
    let mut t = Theme::light();
    t.background = p.s2;
    t.surface = p.s3;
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
    t.shadow = Color::hex(0x1b1b19).alpha(0.06);
    t.radius_sm = 5.0;
    t.radius = 8.0;
    t.radius_lg = 12.0;
    t.row_height = 50.0;
    t.control_height_sm = 26.0;
    t.control_height = 30.0;
    t
}

pub fn ink_theme() -> Theme {
    let p = ink_palette();
    let mut t = Theme::dark();
    t.background = p.s2;
    t.surface = p.s3;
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
    t.shadow = Color::hex(0x000000).alpha(0.28);
    t.radius_sm = 5.0;
    t.radius = 8.0;
    t.radius_lg = 12.0;
    t.row_height = 50.0;
    t.control_height_sm = 26.0;
    t.control_height = 30.0;
    t
}
