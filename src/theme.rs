use serde::{Deserialize, Serialize};
use iced::border::Radius;
use iced::widget::{button, container, slider, text_input};
use iced::{Background, Border, Color, Shadow, Vector};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum AppearanceMode {
    LiquidGlass,
    UltraLight,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum NeonPreset {
    Cover,
    Cyan,
    Magenta,
    Green,
    Violet,
    Orange,
    Gold,
    DynamicRgb,
}

impl NeonPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cover => "Portada",
            Self::Cyan => "Cian",
            Self::Magenta => "Magenta",
            Self::Green => "Verde Neón",
            Self::Violet => "Violeta",
            Self::Orange => "Naranja",
            Self::Gold => "Dorado",
            Self::DynamicRgb => "RGB dinámico",
        }
    }

    pub fn preview_color(self, cover: Color, hue: f32) -> Color {
        match self {
            Self::Cover => cover,
            Self::Cyan => Color::from_rgb8(34, 211, 238),
            Self::Magenta => Color::from_rgb8(236, 72, 153),
            Self::Green => Color::from_rgb8(16, 185, 129),
            Self::Violet => Color::from_rgb8(168, 85, 247),
            Self::Orange => Color::from_rgb8(249, 115, 22),
            Self::Gold => Color::from_rgb8(234, 179, 8),
            Self::DynamicRgb => hsl_to_color(hue, 0.9, 0.58),
        }
    }

    pub const ALL: &'static [NeonPreset] = &[
        Self::Cover,
        Self::Cyan,
        Self::Magenta,
        Self::Green,
        Self::Violet,
        Self::Orange,
        Self::Gold,
        Self::DynamicRgb,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum VisualizerStyle {
    Bars,
    Halo,
    Wave,
    Off,
}

impl VisualizerStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bars => "Barras Glass",
            Self::Halo => "Simétrico Halo",
            Self::Wave => "Onda Fluida",
            Self::Off => "Oculto",
        }
    }
    pub const ALL: &'static [VisualizerStyle] = &[Self::Bars, Self::Halo, Self::Wave, Self::Off];
}

#[derive(Clone, Copy, Debug)]
pub struct UiTheme {
    pub appearance: AppearanceMode,
    pub neon_enabled: bool,
    pub neon_preset: NeonPreset,
    pub ultra_transparent: bool,
    pub cover_accent: Color,
    pub rgb_hue: f32,
}

impl Default for UiTheme {
    fn default() -> Self {
        Self {
            appearance: AppearanceMode::LiquidGlass,
            neon_enabled: false,
            neon_preset: NeonPreset::Cyan,
            ultra_transparent: false,
            cover_accent: Color::from_rgb8(96, 108, 128),
            rgb_hue: 190.0,
        }
    }
}

fn hsl_to_color(h_deg: f32, s: f32, l: f32) -> Color {
    let h = ((h_deg % 360.0) + 360.0) % 360.0 / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r1, g1, b1) = if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c * 0.5;
    Color::from_rgb(r1 + m, g1 + m, b1 + m)
}

impl UiTheme {
    pub fn accent(&self) -> Color {
        if self.neon_enabled {
            match self.neon_preset {
                NeonPreset::Cover => self.cover_accent,
                NeonPreset::Cyan => Color::from_rgb8(34, 211, 238),
                NeonPreset::Magenta => Color::from_rgb8(236, 72, 153),
                NeonPreset::Green => Color::from_rgb8(16, 185, 129),
                NeonPreset::Violet => Color::from_rgb8(168, 85, 247),
                NeonPreset::Orange => Color::from_rgb8(249, 115, 22),
                NeonPreset::Gold => Color::from_rgb8(234, 179, 8),
                NeonPreset::DynamicRgb => hsl_to_color(self.rgb_hue, 0.9, 0.58),
            }
        } else {
            self.cover_accent
        }
    }

    pub fn window_bg(&self) -> Color {
        if self.ultra_transparent {
            Color::from_rgba8(10, 13, 22, 0.10)
        } else {
            Color::from_rgb8(11, 13, 20)
        }
    }

    pub fn panel_bg(&self) -> Color {
        if self.ultra_transparent {
            Color::from_rgba8(18, 22, 36, 0.32)
        } else if self.appearance == AppearanceMode::LiquidGlass {
            Color::from_rgba8(32, 36, 48, 0.44)
        } else {
            Color::from_rgb8(18, 21, 30)
        }
    }

    pub fn sidebar_bg(&self) -> Color {
        if self.ultra_transparent {
            Color::from_rgba8(255, 255, 255, 0.05)
        } else if self.appearance == AppearanceMode::LiquidGlass {
            Color::from_rgba8(255, 255, 255, 0.065)
        } else {
            Color::from_rgb8(14, 17, 25)
        }
    }

    pub fn card_bg(&self) -> Color {
        if self.ultra_transparent {
            Color::from_rgba8(20, 26, 44, 0.52)
        } else if self.appearance == AppearanceMode::LiquidGlass {
            Color::from_rgba8(20, 22, 28, 0.56)
        } else {
            Color::from_rgb8(23, 27, 38)
        }
    }

    pub fn border_color(&self) -> Color {
        if self.neon_enabled {
            let a = self.accent();
            Color::from_rgba(a.r, a.g, a.b, 0.58)
        } else if self.appearance == AppearanceMode::LiquidGlass || self.ultra_transparent {
            Color::from_rgba8(255, 255, 255, 0.14)
        } else {
            Color::from_rgba8(255, 255, 255, 0.07)
        }
    }

    pub fn text_primary(&self) -> Color {
        Color::from_rgb8(245, 247, 252)
    }

    pub fn text_secondary(&self) -> Color {
        Color::from_rgba8(235, 235, 245, 0.68)
    }
}

pub fn glass_panel_style(t: &UiTheme, radius: f32) -> container::Style {
    let accent = t.accent();
    container::Style {
        background: Some(Background::Color(t.panel_bg())),
        border: Border {
            color: t.border_color(),
            width: 1.0,
            radius: Radius::from(radius),
        },
        shadow: if t.neon_enabled {
            Shadow {
                color: Color::from_rgba(accent.r, accent.g, accent.b, 0.20),
                offset: Vector::new(0.0, 4.0),
                blur_radius: 18.0,
            }
        } else {
            Shadow {
                color: Color::from_rgba8(0, 0, 0, 0.32),
                offset: Vector::new(0.0, 8.0),
                blur_radius: 24.0,
            }
        },
        text_color: Some(t.text_primary()),
    }
}

pub fn card_style(t: &UiTheme, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(t.card_bg())),
        border: Border {
            color: if t.neon_enabled {
                let a = t.accent();
                Color::from_rgba(a.r, a.g, a.b, 0.34)
            } else {
                Color::from_rgba8(255, 255, 255, 0.11)
            },
            width: 1.0,
            radius: Radius::from(radius),
        },
        shadow: Shadow::default(),
        text_color: Some(t.text_primary()),
    }
}

pub fn nav_btn_style(t: &UiTheme, active: bool) -> impl Fn(&iced::Theme, button::Status) -> button::Style + '_ {
    let accent = t.accent();
    let border_c = t.border_color();
    let neon = t.neon_enabled;
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if active {
                if neon {
                    Color::from_rgba(accent.r, accent.g, accent.b, 0.22)
                } else {
                    Color::from_rgba8(255, 255, 255, 0.12)
                }
            } else if hovered {
                Color::from_rgba8(255, 255, 255, 0.06)
            } else {
                Color::TRANSPARENT
            })),
            text_color: if active {
                Color::WHITE
            } else if hovered {
                Color::from_rgba8(255, 255, 255, 0.92)
            } else {
                Color::from_rgba8(255, 255, 255, 0.64)
            },
            border: Border {
                color: if active {
                    if neon {
                        border_c
                    } else {
                        Color::from_rgba8(255, 255, 255, 0.22)
                    }
                } else {
                    Color::TRANSPARENT
                },
                width: if active { 1.0 } else { 0.0 },
                radius: Radius::from(12.0),
            },
            shadow: Shadow::default(),
        }
    }
}

pub fn preset_btn_style(
    preset_color: Color,
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if active {
                Color::from_rgba(preset_color.r, preset_color.g, preset_color.b, 0.28)
            } else if hovered {
                Color::from_rgba(preset_color.r, preset_color.g, preset_color.b, 0.14)
            } else {
                Color::from_rgba8(255, 255, 255, 0.06)
            })),
            text_color: Color::WHITE,
            border: Border {
                color: if active {
                    preset_color
                } else {
                    Color::from_rgba(preset_color.r, preset_color.g, preset_color.b, 0.35)
                },
                width: if active { 1.5 } else { 1.0 },
                radius: Radius::from(999.0),
            },
            shadow: Shadow::default(),
        }
    }
}

pub fn pill_btn_style(t: &UiTheme, primary: bool) -> impl Fn(&iced::Theme, button::Status) -> button::Style + '_ {
    let accent = t.accent();
    let neon = t.neon_enabled;
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let bg = if primary {
            if hovered {
                Color::from_rgba(accent.r, accent.g, accent.b, 0.92)
            } else {
                accent
            }
        } else if hovered {
            Color::from_rgba8(255, 255, 255, 0.14)
        } else {
            Color::from_rgba8(255, 255, 255, 0.07)
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: Color::WHITE,
            border: Border {
                color: if primary && neon {
                    accent
                } else {
                    Color::from_rgba8(255, 255, 255, 0.16)
                },
                width: 1.0,
                radius: Radius::from(999.0),
            },
            shadow: Shadow::default(),
        }
    }
}

pub fn ghost_btn_style() -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hovered {
                Color::from_rgba8(255, 255, 255, 0.08)
            } else {
                Color::TRANSPARENT
            })),
            text_color: Color::from_rgb8(240, 244, 250),
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: Radius::from(10.0),
            },
            shadow: Shadow::default(),
        }
    }
}

pub fn search_input_style(t: &UiTheme) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style + '_ {
    let accent = t.accent();
    let neon = t.neon_enabled;
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused);
        text_input::Style {
            background: Background::Color(Color::from_rgba8(255, 255, 255, 0.07)),
            border: Border {
                color: if focused || neon {
                    Color::from_rgba(accent.r, accent.g, accent.b, if focused { 0.85 } else { 0.42 })
                } else {
                    Color::from_rgba8(255, 255, 255, 0.15)
                },
                width: 1.0,
                radius: Radius::from(999.0),
            },
            icon: Color::from_rgba8(255, 255, 255, 0.55),
            placeholder: Color::from_rgba8(255, 255, 255, 0.45),
            value: Color::WHITE,
            selection: Color::from_rgba(accent.r, accent.g, accent.b, 0.35),
        }
    }
}

pub fn accent_slider_style(t: &UiTheme) -> impl Fn(&iced::Theme, slider::Status) -> slider::Style + '_ {
    let accent = t.accent();
    move |_, _| slider::Style {
        rail: slider::Rail {
            backgrounds: (
                Background::Color(accent),
                Background::Color(Color::from_rgba8(255, 255, 255, 0.16)),
            ),
            width: 4.0,
            border: Border {
                radius: Radius::from(999.0),
                ..Border::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 6.0 },
            background: Background::Color(Color::WHITE),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}
