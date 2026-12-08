use std::cell::Cell;

use serde::{Deserialize, Serialize};

use crate::surface::Rgb;

pub(crate) struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub accent: Rgb,
    pub secondary: Rgb,
    pub muted: Rgb,
    pub status_background: Rgb,
    pub usage: Rgb,
}

/// The terminal's appearance. Auto follows the terminal background.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Auto,
    Dark,
    Light,
    SolarizedDark,
    SolarizedLight,
}

impl Theme {
    pub(crate) const ALL: [Self; 5] = [
        Self::Auto,
        Self::Dark,
        Self::Light,
        Self::SolarizedDark,
        Self::SolarizedLight,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::SolarizedDark => "solarized-dark",
            Self::SolarizedLight => "solarized-light",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (terminal colors)",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::SolarizedDark => "Solarized Dark",
            Self::SolarizedLight => "Solarized Light",
        }
    }

    pub(crate) fn resolved(self, terminal_light: bool) -> Self {
        match self {
            Self::Auto if terminal_light => Self::Light,
            Self::Auto => Self::Dark,
            theme => theme,
        }
    }

    pub(crate) fn light(self) -> bool {
        matches!(self, Self::Light | Self::SolarizedLight)
    }

    pub(crate) fn palette(self) -> &'static Palette {
        match self {
            Self::Light => &Palette {
                foreground: (30, 33, 38),
                background: (245, 246, 248),
                accent: (36, 91, 157),
                secondary: (106, 67, 139),
                muted: (83, 94, 111),
                status_background: (231, 235, 246),
                usage: (24, 103, 81),
            },
            Self::Dark | Self::Auto => &Palette {
                foreground: (220, 225, 235),
                background: (17, 20, 28),
                accent: (132, 177, 247),
                secondary: (204, 173, 235),
                muted: (154, 167, 188),
                status_background: (29, 38, 56),
                usage: (139, 214, 191),
            },
            Self::SolarizedDark => &Palette {
                foreground: (183, 198, 194),
                background: (0, 43, 54),
                accent: (95, 203, 194),
                secondary: (188, 181, 249),
                muted: (151, 177, 176),
                status_background: (7, 57, 69),
                usage: (188, 211, 119),
            },
            Self::SolarizedLight => &Palette {
                foreground: (46, 66, 73),
                background: (253, 246, 227),
                accent: (0, 101, 96),
                secondary: (91, 72, 132),
                muted: (82, 99, 94),
                status_background: (238, 229, 203),
                usage: (73, 98, 33),
            },
        }
    }

    pub(crate) fn syntax(self) -> &'static str {
        match self {
            Self::Light => "InspiredGitHub",
            Self::Dark | Self::Auto => "base16-ocean.dark",
            Self::SolarizedDark => "Solarized (dark)",
            Self::SolarizedLight => "Solarized (light)",
        }
    }
}

thread_local! {
    static ACTIVE: Cell<Theme> = const { Cell::new(Theme::Auto) };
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

    #[test]
    fn palette_text_is_readable_on_the_canvas_and_status_line() {
        for theme in Theme::ALL {
            let palette = theme.palette();
            for background in [palette.background, palette.status_background] {
                for (role, foreground) in [
                    ("foreground", palette.foreground),
                    ("accent", palette.accent),
                    ("secondary", palette.secondary),
                    ("muted", palette.muted),
                    ("usage", palette.usage),
                ] {
                    let foreground = luminance(foreground);
                    let background = luminance(background);
                    let contrast =
                        (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05);
                    assert!(
                        contrast >= 4.5,
                        "{theme:?} {role} contrast is {contrast:.2}"
                    );
                }
            }
        }
    }
}
