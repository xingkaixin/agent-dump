use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};
use std::sync::LazyLock;

pub struct Palette {
    pub base: Style,
    pub side: Color,
    pub bar: Color,
    pub line: Color,
    pub dim: Color,
    pub accent: Color,
    pub selection: Color,
    pub passive: Color,
    pub hit: Color,
    pub error: Color,
}

pub static UI: LazyLock<Palette> = LazyLock::new(|| {
    let light = std::env::var("COLORFGBG").is_ok_and(|value| {
        matches!(value.rsplit(';').next(), Some("7" | "15"))
    });
    let color =
        |dark, bright| Color::from_u32(if light { bright } else { dark });
    Palette {
        base: Style::new()
            .fg(color(0xe0_e9_e5, 0x17_24_21))
            .bg(color(0x10_15_13, 0xfc_fd_fc)),
        side: color(0x15_1c_1a, 0xf1_f5_f3),
        bar: color(0x1b_24_21, 0xe9_ef_ec),
        line: color(0x35_43_3e, 0xc8_d4_ce),
        dim: color(0x9b_ad_a6, 0x51_64_5e),
        accent: color(0x72_e6_bd, 0x00_6b_54),
        selection: color(0x20_44_3a, 0xd4_ee_e3),
        passive: color(0x24_31_2d, 0xe3_eb_e7),
        hit: color(0xf2_c4_7a, 0x87_4b_00),
        error: color(0xff_91_8e, 0x00b8_3132),
    }
});

pub fn dim() -> Style {
    Style::new().fg(UI.dim)
}

pub const fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub fn badge(label: &str, color: Color) -> Span<'static> {
    Span::styled(
        format!(" {label} "),
        bold().fg(color).add_modifier(Modifier::REVERSED),
    )
}
