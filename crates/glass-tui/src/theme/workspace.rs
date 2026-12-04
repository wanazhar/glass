//! One palette for workspace chrome, source, diffs, forms and conversations.
use ratatui::style::Color;
use ratatui::{
    style::{Modifier, Style},
    widgets::{Block, Borders, Padding},
};
use std::sync::atomic::{AtomicU8, Ordering};

static MODE: AtomicU8 = AtomicU8::new(0);
pub const NAMES: [&str; 7] = [
    "Aurora",
    "Amber",
    "Monochrome",
    "Orchid",
    "Ocean",
    "Light",
    "Terminal",
];

#[derive(Clone, Copy)]
pub struct Palette {
    pub accent: Color,
    pub accent_bright: Color,
    pub border: Color,
    pub background: Color,
    pub inset: Color,
    pub selection: Color,
    pub current_line: Color,
    pub text: Color,
    pub muted: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub core: Color,
    pub keyword: Color,
    pub function: Color,
    pub string: Color,
    pub number: Color,
    pub diff_add: Color,
    pub diff_remove: Color,
    pub on_accent: Color,
}
impl Palette {
    /// Pure palette construction, independent of process-wide preferences.
    pub fn for_theme(index: usize, no_color: bool) -> Self {
        use Color::{Reset, Rgb};
        let mut p = Self {
            accent: Rgb(75, 183, 163),
            accent_bright: Rgb(104, 214, 189),
            border: Rgb(57, 68, 82),
            background: Rgb(17, 22, 30),
            inset: Rgb(17, 22, 30),
            selection: Rgb(30, 45, 53),
            current_line: Rgb(25, 33, 44),
            text: Rgb(220, 227, 237),
            muted: Rgb(154, 168, 186),
            success: Rgb(150, 200, 162),
            warning: Rgb(221, 189, 128),
            error: Rgb(232, 162, 162),
            core: Rgb(191, 165, 232),
            keyword: Rgb(191, 165, 232),
            function: Rgb(139, 188, 240),
            string: Rgb(150, 200, 162),
            number: Rgb(221, 189, 128),
            diff_add: Rgb(24, 45, 35),
            diff_remove: Rgb(49, 30, 36),
            on_accent: Rgb(17, 22, 30),
        };
        match index {
            1 => {
                p.accent = Rgb(211, 167, 96);
                p.accent_bright = Rgb(239, 201, 143);
                p.selection = Rgb(49, 41, 30);
            }
            2 => {
                p.accent = p.text;
                p.accent_bright = p.text;
                p.core = p.muted;
                p.keyword = p.text;
                p.function = p.text;
                p.string = p.text;
                p.number = p.text;
                p.success = p.text;
                p.warning = p.text;
                p.error = p.text;
                p.selection = Rgb(48, 54, 63);
                p.diff_add = p.current_line;
                p.diff_remove = p.current_line;
            }
            3 => {
                p.accent = Rgb(174, 144, 215);
                p.accent_bright = Rgb(209, 180, 241);
                p.selection = Rgb(43, 35, 56);
            }
            4 => {
                p.accent = Rgb(105, 166, 211);
                p.accent_bright = Rgb(145, 202, 238);
                p.selection = Rgb(27, 43, 60);
            }
            5 => {
                p.background = Rgb(247, 248, 250);
                p.inset = p.background;
                p.selection = Rgb(219, 234, 231);
                p.current_line = Rgb(232, 237, 243);
                p.text = Rgb(32, 42, 54);
                p.muted = Rgb(80, 94, 111);
                p.border = Rgb(181, 193, 205);
                p.accent = Rgb(8, 112, 96);
                p.accent_bright = Rgb(8, 112, 96);
                p.success = Rgb(42, 106, 64);
                p.warning = Rgb(130, 84, 18);
                p.error = Rgb(168, 57, 57);
                p.core = Rgb(111, 71, 157);
                p.keyword = p.core;
                p.function = Rgb(32, 84, 149);
                p.string = p.success;
                p.number = p.warning;
                p.diff_add = Rgb(223, 240, 225);
                p.diff_remove = Rgb(249, 226, 227);
                p.on_accent = Rgb(255, 255, 255);
            }
            6 => {
                p.background = Reset;
                p.inset = Reset;
                p.text = Reset;
                p.muted = Color::Gray;
                p.border = Color::DarkGray;
                p.accent = Color::Cyan;
                p.accent_bright = Color::Cyan;
                p.selection = Reset;
                p.current_line = Reset;
                p.success = Color::Green;
                p.warning = Color::Yellow;
                p.error = Color::Red;
                p.core = Color::Magenta;
                p.keyword = Color::Magenta;
                p.function = Color::Blue;
                p.string = Color::Green;
                p.number = Color::Yellow;
                p.diff_add = Reset;
                p.diff_remove = Reset;
                p.on_accent = Color::Black;
            }
            _ => {}
        }
        if no_color {
            p = Self {
                accent: Reset,
                accent_bright: Reset,
                border: Reset,
                background: Reset,
                inset: Reset,
                selection: Reset,
                current_line: Reset,
                text: Reset,
                muted: Reset,
                success: Reset,
                warning: Reset,
                error: Reset,
                core: Reset,
                keyword: Reset,
                function: Reset,
                string: Reset,
                number: Reset,
                diff_add: Reset,
                diff_remove: Reset,
                on_accent: Reset,
            };
        }
        p
    }
}
pub fn current() -> usize {
    match MODE.load(Ordering::Relaxed) {
        1 => 5,
        2 => 6,
        _ => super::current(),
    }
}
pub fn colors() -> Palette {
    Palette::for_theme(current(), super::no_color())
}

/// Quiet, shared pane chrome. Geometry callers must use this block's inner area.
pub fn pane(title: impl Into<String>) -> Block<'static> {
    let p = colors();
    Block::default()
        .title(title.into())
        .title_style(Style::default().fg(p.muted).add_modifier(Modifier::BOLD))
        .borders(Borders::TOP)
        .border_style(Style::default().fg(p.border))
        .style(Style::default().fg(p.text).bg(p.background))
        .padding(Padding::horizontal(1))
}

/// Floating surfaces keep a full outline so their bounds remain legible.
pub fn floating(title: impl Into<String>) -> Block<'static> {
    pane(title).borders(Borders::ALL)
}
pub fn select(name: &str) -> Result<&'static str, String> {
    let index = NAMES
        .iter()
        .position(|n| n.eq_ignore_ascii_case(name))
        .or_else(|| name.eq_ignore_ascii_case("graphite").then_some(0))
        .ok_or_else(|| format!("Choose a workspace theme: {}", NAMES.join(", ")))?;
    MODE.store(
        if index == 5 {
            1
        } else if index == 6 {
            2
        } else {
            0
        },
        Ordering::Relaxed,
    );
    // The shared transcript's indexed palette must stay deterministic when
    // leaving Monochrome for a workspace-only Light or Terminal palette.
    super::select(if index < 5 { index } else { 0 });
    Ok(NAMES[index])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_palettes_keep_text_legible_and_semantic_roles_distinct() {
        fn luminance(color: Color) -> f64 {
            let Color::Rgb(r, g, b) = color else {
                panic!("RGB palette expected")
            };
            let linear = |v: u8| {
                let v = f64::from(v) / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        }
        for index in 0..6 {
            let p = Palette::for_theme(index, false);
            for (fg, bg) in [
                (p.text, p.background),
                (p.muted, p.background),
                (p.text, p.selection),
                (p.text, p.current_line),
                (p.text, p.diff_add),
                (p.text, p.diff_remove),
                (p.accent_bright, p.background),
            ] {
                let a = luminance(fg);
                let b = luminance(bg);
                assert!(
                    (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5,
                    "theme {index}: {fg:?} on {bg:?}"
                );
            }
            assert_ne!(p.text, p.background);
            if index != 2 {
                assert_ne!(p.success, p.error);
            }
        }
        for index in 0..7 {
            let p = Palette::for_theme(index, true);
            assert_eq!(p.background, Color::Reset);
            assert_eq!(p.text, Color::Reset);
            assert_eq!(p.selection, Color::Reset);
        }
    }
}
