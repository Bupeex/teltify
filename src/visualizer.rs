use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

use crate::theme::VisualizerStyle;

pub struct SpectrumCanvas {
    pub spectrum: [f32; 32],
    pub style: VisualizerStyle,
    pub accent: Color,
    pub is_playing: bool,
}

impl<Message> canvas::Program<Message> for SpectrumCanvas {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        if self.style == VisualizerStyle::Off || bounds.width < 4.0 || bounds.height < 4.0 {
            return vec![frame.into_geometry()];
        }

        let w = bounds.width;
        let h = bounds.height;
        let r = self.accent.r;
        let g = self.accent.g;
        let b = self.accent.b;

        match self.style {
            VisualizerStyle::Wave => {
                let mid_y = h * 0.5;
                let mut builder = canvas::path::Builder::new();
                for (i, &val) in self.spectrum.iter().enumerate() {
                    let x = (i as f32 / (self.spectrum.len() - 1) as f32) * w;
                    let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
                    let amp = if self.is_playing {
                        (val * h * 0.44).max(2.0)
                    } else {
                        2.0
                    };
                    let y = mid_y + sign * amp;
                    if i == 0 {
                        builder.move_to(Point::new(x, y));
                    } else {
                        builder.line_to(Point::new(x, y));
                    }
                }
                let path = builder.build();
                frame.stroke(
                    &path,
                    Stroke::default()
                        .with_color(Color::from_rgba(r, g, b, 0.92))
                        .with_width(2.6),
                );
            }
            VisualizerStyle::Bars | VisualizerStyle::Halo => {
                let count = self.spectrum.len();
                let gap = 4.0;
                let bar_w = ((w - gap * (count as f32 - 1.0)) / count as f32).max(3.0);
                let max_h = (h - 4.0).max(4.0);
                for (i, &val) in self.spectrum.iter().enumerate() {
                    let v = if self.is_playing { val } else { 0.06 };
                    let bh = (v * max_h).max(4.0);
                    let x = i as f32 * (bar_w + gap);
                    let y = if self.style == VisualizerStyle::Halo {
                        (h - bh) * 0.5
                    } else {
                        h - bh
                    };
                    let alpha = (0.50 + v * 0.50).clamp(0.4, 1.0);
                    let rect = Path::rounded_rectangle(
                        Point::new(x, y),
                        Size::new(bar_w, bh),
                        iced::border::Radius::from(bar_w * 0.5),
                    );
                    frame.fill(&rect, Color::from_rgba(r, g, b, alpha));
                }
            }
            VisualizerStyle::Off => {}
        }

        vec![frame.into_geometry()]
    }
}

pub fn spectrum_view<'a, Message: 'a>(
    spectrum: [f32; 32],
    style: VisualizerStyle,
    accent: Color,
    is_playing: bool,
) -> Element<'a, Message> {
    Canvas::new(SpectrumCanvas {
        spectrum,
        style,
        accent,
        is_playing,
    })
    .width(Length::Fill)
    .height(Length::Fixed(46.0))
    .into()
}

pub fn blurred_cover_bytes(raw: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(raw).ok()?;
    let small = img.resize_exact(96, 96, image::imageops::FilterType::Triangle);
    let blurred = image::imageops::blur(&small, 7.5);
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    blurred
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;
    Some(out)
}
