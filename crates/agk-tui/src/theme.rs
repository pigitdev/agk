use std::cell::Cell;

use serde::{Deserialize, Serialize};

use crate::surface::{Rgb, blend};

/// Every color the terminal draws with, by role.
///
/// Amber `accent` marks the user and whatever needs the user. `ok` and `fault`
/// carry state. `beam` marks paths and links. Readable roles keep 4.5:1 contrast
/// on both the canvas and raised panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub raised: Rgb,
    pub line: Rgb,
    pub dim: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub accent_background: Rgb,
    pub ok: Rgb,
    pub ok_background: Rgb,
    pub fault: Rgb,
    pub fault_background: Rgb,
    pub beam: Rgb,
    pub syntax: Syntax,
}

/// Syntax roles shared by code blocks, diffs, and shell commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Syntax {
    pub keyword: Rgb,
    pub function: Rgb,
    pub kind: Rgb,
    pub string: Rgb,
    pub number: Rgb,
    pub punctuation: Rgb,
    pub comment: Rgb,
}

impl Syntax {
    #[cfg(test)]
    pub(crate) fn roles(&self) -> [(&'static str, Rgb); 7] {
        [
            ("keyword", self.keyword),
            ("function", self.function),
            ("type", self.kind),
            ("string", self.string),
            ("number", self.number),
            ("punctuation", self.punctuation),
            ("comment", self.comment),
        ]
    }
}

/// The colors a theme chooses. The rest of the palette is derived from them.
struct Base {
    background: Rgb,
    foreground: Rgb,
    muted: Rgb,
    accent: Rgb,
    ok: Rgb,
    fault: Rgb,
    beam: Rgb,
    syntax: Syntax,
}

const READABLE: f64 = 4.5;

impl Base {
    fn palette(&self) -> Palette {
        let (fg, bg) = (self.foreground, self.background);
        let raised = blend(fg, bg, 0.05);
        let tint = |color| blend(color, bg, 0.18);
        let read = |color| readable(color, fg, &[bg, raised]);
        Palette {
            foreground: fg,
            background: bg,
            raised,
            line: blend(fg, bg, 0.14),
            dim: blend(fg, bg, 0.25),
            muted: read(self.muted),
            accent: read(self.accent),
            accent_background: tint(self.accent),
            ok: read(self.ok),
            ok_background: tint(self.ok),
            fault: read(self.fault),
            fault_background: tint(self.fault),
            beam: read(self.beam),
            syntax: Syntax {
                keyword: read(self.syntax.keyword),
                function: read(self.syntax.function),
                kind: read(self.syntax.kind),
                string: read(self.syntax.string),
                number: read(self.syntax.number),
                punctuation: read(self.syntax.punctuation),
                comment: read(self.syntax.comment),
            },
        }
    }
}

/// Blend a color toward the foreground until it reads on every background.
fn readable(color: Rgb, foreground: Rgb, backgrounds: &[Rgb]) -> Rgb {
    (0..=20)
        .map(|step| blend(foreground, color, f32::from(step as u8) / 20.0))
        .find(|candidate| {
            backgrounds
                .iter()
                .all(|background| contrast(*candidate, *background) >= READABLE)
        })
        .unwrap_or(foreground)
}

pub(crate) fn contrast(first: Rgb, second: Rgb) -> f64 {
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

fn luminance((red, green, blue): Rgb) -> f64 {
    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
}

const fn hex(value: u32) -> Rgb {
    ((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// The terminal's appearance. Auto follows the terminal background.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    Auto,
    /// Instrument black with an amber accent.
    #[default]
    #[serde(alias = "dark")]
    Instrument,
    Light,
    CatppuccinMocha,
    CatppuccinLatte,
    TokyoNight,
    GruvboxDark,
    Nord,
    RosePine,
    Dracula,
    Kanagawa,
    SolarizedDark,
    SolarizedLight,
}

impl Theme {
    pub(crate) const ALL: [Self; 13] = [
        Self::Instrument,
        Self::Auto,
        Self::Light,
        Self::CatppuccinMocha,
        Self::CatppuccinLatte,
        Self::TokyoNight,
        Self::GruvboxDark,
        Self::Nord,
        Self::RosePine,
        Self::Dracula,
        Self::Kanagawa,
        Self::SolarizedDark,
        Self::SolarizedLight,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Instrument => "instrument",
            Self::Light => "light",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::TokyoNight => "tokyo-night",
            Self::GruvboxDark => "gruvbox-dark",
            Self::Nord => "nord",
            Self::RosePine => "rose-pine",
            Self::Dracula => "dracula",
            Self::Kanagawa => "kanagawa",
            Self::SolarizedDark => "solarized-dark",
            Self::SolarizedLight => "solarized-light",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (terminal colors)",
            Self::Instrument => "Instrument",
            Self::Light => "Light",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::CatppuccinLatte => "Catppuccin Latte",
            Self::TokyoNight => "Tokyo Night",
            Self::GruvboxDark => "Gruvbox Dark",
            Self::Nord => "Nord",
            Self::RosePine => "Rosé Pine",
            Self::Dracula => "Dracula",
            Self::Kanagawa => "Kanagawa",
            Self::SolarizedDark => "Solarized Dark",
            Self::SolarizedLight => "Solarized Light",
        }
    }

    pub(crate) fn resolved(self, terminal_light: bool) -> Self {
        match self {
            Self::Auto if terminal_light => Self::Light,
            Self::Auto => Self::Instrument,
            theme => theme,
        }
    }

    pub(crate) fn light(self) -> bool {
        matches!(
            self,
            Self::Light | Self::SolarizedLight | Self::CatppuccinLatte
        )
    }

    pub(crate) fn palette(self) -> Palette {
        match self {
            Self::Instrument | Self::Auto => INSTRUMENT,
            theme => theme.base().palette(),
        }
    }

    fn base(self) -> Base {
        match self {
            Self::Instrument | Self::Auto => Base {
                background: INSTRUMENT.background,
                foreground: INSTRUMENT.foreground,
                muted: INSTRUMENT.muted,
                accent: INSTRUMENT.accent,
                ok: INSTRUMENT.ok,
                fault: INSTRUMENT.fault,
                beam: INSTRUMENT.beam,
                syntax: INSTRUMENT.syntax,
            },
            Self::Light => Base {
                background: hex(0xF5F6F8),
                foreground: hex(0x1E2126),
                muted: hex(0x535E6F),
                accent: hex(0xB26A00),
                ok: hex(0x186751),
                fault: hex(0xB4232D),
                beam: hex(0x245B9D),
                syntax: Syntax {
                    keyword: hex(0xA71D5D),
                    function: hex(0x795DA3),
                    kind: hex(0x0086B3),
                    string: hex(0x183691),
                    number: hex(0x994400),
                    punctuation: hex(0x586069),
                    comment: hex(0x6A737D),
                },
            },
            Self::CatppuccinMocha => Base {
                background: hex(0x1E1E2E),
                foreground: hex(0xCDD6F4),
                muted: hex(0x7F849C),
                accent: hex(0xFAB387),
                ok: hex(0xA6E3A1),
                fault: hex(0xF38BA8),
                beam: hex(0x89B4FA),
                syntax: Syntax {
                    keyword: hex(0xCBA6F7),
                    function: hex(0x89B4FA),
                    kind: hex(0xF9E2AF),
                    string: hex(0xA6E3A1),
                    number: hex(0xFAB387),
                    punctuation: hex(0x9399B2),
                    comment: hex(0x6C7086),
                },
            },
            Self::CatppuccinLatte => Base {
                background: hex(0xEFF1F5),
                foreground: hex(0x4C4F69),
                muted: hex(0x6C6F85),
                accent: hex(0xFE640B),
                ok: hex(0x40A02B),
                fault: hex(0xD20F39),
                beam: hex(0x1E66F5),
                syntax: Syntax {
                    keyword: hex(0x8839EF),
                    function: hex(0x1E66F5),
                    kind: hex(0xDF8E1D),
                    string: hex(0x40A02B),
                    number: hex(0xFE640B),
                    punctuation: hex(0x7C7F93),
                    comment: hex(0x8C8FA1),
                },
            },
            Self::TokyoNight => Base {
                background: hex(0x1A1B26),
                foreground: hex(0xC0CAF5),
                muted: hex(0x737AA2),
                accent: hex(0xFF9E64),
                ok: hex(0x9ECE6A),
                fault: hex(0xF7768E),
                beam: hex(0x7AA2F7),
                syntax: Syntax {
                    keyword: hex(0xBB9AF7),
                    function: hex(0x7AA2F7),
                    kind: hex(0x2AC3DE),
                    string: hex(0x9ECE6A),
                    number: hex(0xFF9E64),
                    punctuation: hex(0x89DDFF),
                    comment: hex(0x565F89),
                },
            },
            Self::GruvboxDark => Base {
                background: hex(0x282828),
                foreground: hex(0xEBDBB2),
                muted: hex(0xA89984),
                accent: hex(0xFABD2F),
                ok: hex(0xB8BB26),
                fault: hex(0xFB4934),
                beam: hex(0x83A598),
                syntax: Syntax {
                    keyword: hex(0xFB4934),
                    function: hex(0xB8BB26),
                    kind: hex(0xFABD2F),
                    string: hex(0xB8BB26),
                    number: hex(0xD3869B),
                    punctuation: hex(0xA89984),
                    comment: hex(0x928374),
                },
            },
            Self::Nord => Base {
                background: hex(0x2E3440),
                foreground: hex(0xECEFF4),
                muted: hex(0x9AA3B5),
                accent: hex(0xEBCB8B),
                ok: hex(0xA3BE8C),
                fault: hex(0xBF616A),
                beam: hex(0x88C0D0),
                syntax: Syntax {
                    keyword: hex(0x81A1C1),
                    function: hex(0x88C0D0),
                    kind: hex(0x8FBCBB),
                    string: hex(0xA3BE8C),
                    number: hex(0xB48EAD),
                    punctuation: hex(0xD8DEE9),
                    comment: hex(0x616E88),
                },
            },
            Self::RosePine => Base {
                background: hex(0x191724),
                foreground: hex(0xE0DEF4),
                muted: hex(0x908CAA),
                accent: hex(0xF6C177),
                ok: hex(0x9CCFD8),
                fault: hex(0xEB6F92),
                beam: hex(0xC4A7E7),
                syntax: Syntax {
                    keyword: hex(0x31748F),
                    function: hex(0xEBBCBA),
                    kind: hex(0x9CCFD8),
                    string: hex(0xF6C177),
                    number: hex(0xC4A7E7),
                    punctuation: hex(0x908CAA),
                    comment: hex(0x6E6A86),
                },
            },
            Self::Dracula => Base {
                background: hex(0x282A36),
                foreground: hex(0xF8F8F2),
                muted: hex(0x6272A4),
                accent: hex(0xFFB86C),
                ok: hex(0x50FA7B),
                fault: hex(0xFF5555),
                beam: hex(0x8BE9FD),
                syntax: Syntax {
                    keyword: hex(0xFF79C6),
                    function: hex(0x50FA7B),
                    kind: hex(0x8BE9FD),
                    string: hex(0xF1FA8C),
                    number: hex(0xBD93F9),
                    punctuation: hex(0xF8F8F2),
                    comment: hex(0x6272A4),
                },
            },
            Self::Kanagawa => Base {
                background: hex(0x1F1F28),
                foreground: hex(0xDCD7BA),
                muted: hex(0x727169),
                accent: hex(0xFFA066),
                ok: hex(0x98BB6C),
                fault: hex(0xFF5D62),
                beam: hex(0x7E9CD8),
                syntax: Syntax {
                    keyword: hex(0x957FB8),
                    function: hex(0x7E9CD8),
                    kind: hex(0x7AA89F),
                    string: hex(0x98BB6C),
                    number: hex(0xD27E99),
                    punctuation: hex(0x9CABCA),
                    comment: hex(0x727169),
                },
            },
            Self::SolarizedDark => Base {
                background: hex(0x002B36),
                foreground: hex(0x93A1A1),
                muted: hex(0x586E75),
                accent: hex(0xB58900),
                ok: hex(0x859900),
                fault: hex(0xDC322F),
                beam: hex(0x268BD2),
                syntax: SOLARIZED,
            },
            Self::SolarizedLight => Base {
                background: hex(0xFDF6E3),
                foreground: hex(0x586E75),
                muted: hex(0x657B83),
                accent: hex(0xB58900),
                ok: hex(0x859900),
                fault: hex(0xDC322F),
                beam: hex(0x268BD2),
                syntax: Syntax {
                    comment: hex(0x93A1A1),
                    ..SOLARIZED
                },
            },
        }
    }
}

const SOLARIZED: Syntax = Syntax {
    keyword: hex(0x859900),
    function: hex(0x268BD2),
    kind: hex(0xB58900),
    string: hex(0x2AA198),
    number: hex(0xD33682),
    punctuation: hex(0x839496),
    comment: hex(0x586E75),
};

/// The default palette, set by hand rather than derived.
const INSTRUMENT: Palette = Palette {
    foreground: hex(0xE9E6DF),
    background: hex(0x0F1012),
    raised: hex(0x191A1D),
    line: hex(0x2B2D31),
    dim: hex(0x45464B),
    muted: hex(0x8F8C86),
    accent: hex(0xF5A524),
    accent_background: hex(0x3A2A0E),
    ok: hex(0x5CCB8A),
    ok_background: hex(0x183424),
    fault: hex(0xF2685C),
    fault_background: hex(0x381916),
    beam: hex(0x8DB8F2),
    syntax: Syntax {
        keyword: hex(0xC9A2E8),
        function: hex(0x8DB8F2),
        kind: hex(0x7CCFC4),
        string: hex(0xA9D18E),
        number: hex(0xE6B98A),
        punctuation: hex(0xA9A59E),
        comment: hex(0x88847E),
    },
};

thread_local! {
    static ACTIVE: Cell<Theme> = const { Cell::new(Theme::Instrument) };
}

pub(crate) fn active() -> Theme {
    ACTIVE.get()
}

// A frame is synchronous. Scope its palette to the render thread for the duration
// of that frame so embedded terminals can choose independent themes.
pub(crate) fn with_theme<R>(theme: Theme, draw: impl FnOnce() -> R) -> R {
    struct Restore(Theme);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.set(self.0);
        }
    }
    let _restore = Restore(ACTIVE.replace(theme));
    draw()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_readable_role_keeps_four_and_a_half_to_one_on_canvas_and_panels() {
        for theme in Theme::ALL {
            let palette = theme.palette();
            for background in [palette.background, palette.raised] {
                let roles = [
                    ("foreground", palette.foreground),
                    ("muted", palette.muted),
                    ("accent", palette.accent),
                    ("ok", palette.ok),
                    ("fault", palette.fault),
                    ("beam", palette.beam),
                ]
                .into_iter()
                .chain(palette.syntax.roles());
                for (role, foreground) in roles {
                    let ratio = contrast(foreground, background);
                    assert!(ratio >= READABLE, "{theme:?} {role} contrast is {ratio:.2}");
                }
            }
        }
    }

    #[test]
    fn instrument_is_the_default_and_reads_the_old_dark_name() {
        assert_eq!(Theme::default(), Theme::Instrument);
        assert_eq!(
            serde_json::from_str::<Theme>("\"dark\"").unwrap(),
            Theme::Instrument
        );
        assert_eq!(
            serde_json::to_string(&Theme::TokyoNight).unwrap(),
            "\"tokyo-night\""
        );
        for theme in Theme::ALL {
            let name = serde_json::to_string(&theme).unwrap();
            assert_eq!(name.trim_matches('"'), theme.name());
        }
    }

    #[test]
    fn derived_instrument_matches_the_hand_set_palette() {
        let derived = Theme::Instrument.base().palette();
        let near = |(r1, g1, b1): Rgb, (r2, g2, b2): Rgb| {
            r1.abs_diff(r2) <= 6 && g1.abs_diff(g2) <= 8 && b1.abs_diff(b2) <= 10
        };
        assert!(near(derived.raised, INSTRUMENT.raised));
        assert!(near(derived.line, INSTRUMENT.line));
        assert!(near(derived.dim, INSTRUMENT.dim));
        assert!(near(
            derived.accent_background,
            INSTRUMENT.accent_background
        ));
        assert!(near(derived.ok_background, INSTRUMENT.ok_background));
        assert!(near(derived.fault_background, INSTRUMENT.fault_background));
    }
}
