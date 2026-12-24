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

#[derive(Debug, Clone, Copy)]
pub struct ImgAuditInfo {
    pub raw_w: u32,
    pub raw_h: u32,
    pub aspect: f32,
    pub has_alpha: bool,
    pub white_edge_ratio: f32,
    pub flat_canvas_ratio: f32,
}

pub fn audit_dynamic_image(img: &image::DynamicImage) -> ImgAuditInfo {
    let raw_w = img.width().max(1);
    let raw_h = img.height().max(1);
    let aspect = raw_w as f32 / raw_h as f32;
    let has_alpha = img.color().has_alpha();
    let rgba = img.to_rgba8();
    let bx = (raw_w / 16).max(2).min(raw_w / 2);
    let by = (raw_h / 16).max(2).min(raw_h / 2);
    let mut edge_total = 0u32;
    let mut white_cnt = 0u32;
    let mut canvas_total = 0u32;
    let mut flat_cnt = 0u32;
    let p0 = *rgba.get_pixel(0, 0);
    let step_x = (raw_w / 48).max(1);
    let step_y = (raw_h / 48).max(1);
    for y in (0..raw_h).step_by(step_y as usize) {
        for x in (0..raw_w).step_by(step_x as usize) {
            let p = rgba.get_pixel(x, y);
            canvas_total += 1;
            let is_white = p[3] > 200 && p[0] > 245 && p[1] > 245 && p[2] > 245;
            let matches_corner = (p[0] as i16 - p0[0] as i16).abs() <= 8
                && (p[1] as i16 - p0[1] as i16).abs() <= 8
                && (p[2] as i16 - p0[2] as i16).abs() <= 8
                && (p[3] as i16 - p0[3] as i16).abs() <= 8;
            if is_white || matches_corner {
                flat_cnt += 1;
            }
            let on_edge = x < bx || x >= raw_w - bx || y < by || y >= raw_h - by;
            if on_edge {
                edge_total += 1;
                if p[3] > 200 && p[0] > 240 && p[1] > 240 && p[2] > 240 {
                    white_cnt += 1;
                }
            }
        }
    }
    let white_edge_ratio = if edge_total > 0 {
        white_cnt as f32 / edge_total as f32
    } else {
        0.0
    };
    let flat_canvas_ratio = if canvas_total > 0 {
        flat_cnt as f32 / canvas_total as f32
    } else {
        0.0
    };
    ImgAuditInfo {
        raw_w,
        raw_h,
        aspect,
        has_alpha,
        white_edge_ratio,
        flat_canvas_ratio,
    }
}

fn cover_crop_square(img: &image::DynamicImage, size: u32, y_bias: f32) -> image::RgbaImage {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let cropped = if w > h {
        let x0 = (w - h) / 2;
        img.crop_imm(x0, 0, h, h)
    } else if h > w {
        let excess = h - w;
        let y0 = ((excess as f32) * y_bias.clamp(0.0, 1.0)).round() as u32;
        img.crop_imm(0, y0.min(excess), w, w)
    } else {
        img.clone()
    };
    cropped
        .resize_exact(size, size, image::imageops::FilterType::Triangle)
        .to_rgba8()
}

pub fn artist_avatar_rgba(raw: &[u8], size: u32) -> Result<(Vec<u8>, u32, u32, ImgAuditInfo), ImgAuditInfo> {
    let Ok(img) = image::load_from_memory(raw) else {
        return Err(ImgAuditInfo {
            raw_w: 0,
            raw_h: 0,
            aspect: 1.0,
            has_alpha: false,
            white_edge_ratio: 1.0,
            flat_canvas_ratio: 1.0,
        });
    };
    let audit = audit_dynamic_image(&img);
    if audit.flat_canvas_ratio > 0.96 || audit.aspect > 2.5 || audit.aspect < 0.40 {
        return Err(audit);
    }
    let mut rgba = cover_crop_square(&img, size, 0.20);
    let r = (size as f32) * 0.5;
    let cx = r;
    let cy = r;
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - cx;
            let dy = (y as f32 + 0.5) - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > r + 0.8 {
                rgba.get_pixel_mut(x, y)[3] = 0;
            } else if dist > r - 0.8 {
                let alpha = ((r + 0.8 - dist) / 1.6).clamp(0.0, 1.0);
                let p = rgba.get_pixel_mut(x, y);
                p[3] = ((p[3] as f32) * alpha) as u8;
            }
        }
    }
    Ok((rgba.into_raw(), size, size, audit))
}

pub fn rounded_cover_rgba_with_radius(raw: &[u8], r_px: f32) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(raw).ok()?;
    let size = 128u32;
    let y_bias = if r_px >= 80.0 { 0.20 } else { 0.50 };
    let mut rgba = cover_crop_square(&img, size, y_bias);
    let r = r_px.clamp(4.0, (size as f32) * 0.5);
    let max = size as f32;
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = if fx < r {
                r - fx
            } else if fx > max - r {
                fx - (max - r)
            } else {
                0.0
            };
            let dy = if fy < r {
                r - fy
            } else if fy > max - r {
                fy - (max - r)
            } else {
                0.0
            };
            if dx > 0.0 && dy > 0.0 {
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > r + 0.8 {
                    rgba.get_pixel_mut(x, y)[3] = 0;
                } else if dist > r - 0.8 {
                    let alpha = ((r + 0.8 - dist) / 1.6).clamp(0.0, 1.0);
                    let p = rgba.get_pixel_mut(x, y);
                    p[3] = ((p[3] as f32) * alpha) as u8;
                }
            }
        }
    }
    Some((rgba.into_raw(), size, size))
}

pub fn rounded_cover_rgba(raw: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    rounded_cover_rgba_with_radius(raw, 24.0)
}

pub fn rounded_cover_rgba_hd(raw: &[u8]) -> Option<(Vec<u8>, u32, u32, u32, u32)> {
    let img = image::load_from_memory(raw).ok()?;
    let raw_w = img.width().max(1);
    let raw_h = img.height().max(1);
    let size = raw_w.min(raw_h).clamp(560, 720);
    let cropped = if raw_w > raw_h {
        let x0 = (raw_w - raw_h) / 2;
        img.crop_imm(x0, 0, raw_h, raw_h)
    } else if raw_h > raw_w {
        let y0 = (raw_h - raw_w) / 2;
        img.crop_imm(0, y0, raw_w, raw_w)
    } else {
        img
    };
    let mut rgba = cropped
        .resize_exact(size, size, image::imageops::FilterType::CatmullRom)
        .to_rgba8();
    let r = (size as f32 * 0.055).clamp(16.0, 48.0);
    let max = size as f32;
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = if fx < r {
                r - fx
            } else if fx > max - r {
                fx - (max - r)
            } else {
                0.0
            };
            let dy = if fy < r {
                r - fy
            } else if fy > max - r {
                fy - (max - r)
            } else {
                0.0
            };
            if dx > 0.0 && dy > 0.0 {
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > r + 0.8 {
                    rgba.get_pixel_mut(x, y)[3] = 0;
                } else if dist > r - 0.8 {
                    let alpha = ((r + 0.8 - dist) / 1.6).clamp(0.0, 1.0);
                    let p = rgba.get_pixel_mut(x, y);
                    p[3] = ((p[3] as f32) * alpha) as u8;
                }
            }
        }
    }
    Some((rgba.into_raw(), size, size, raw_w, raw_h))
}

pub fn blurred_cover_bytes(raw: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(raw).ok()?;
    let small = img.resize_exact(200, 200, image::imageops::FilterType::Triangle);
    let mut blurred = image::imageops::blur(&small, 6.5);
    // Vivid controlled saturation (1.22x) + balanced exposure (0.80x) so blurred cover shapes stay clearly recognizable
    for px in blurred.pixels_mut() {
        let r = px[0] as f32;
        let g = px[1] as f32;
        let b = px[2] as f32;
        let l = 0.299 * r + 0.587 * g + 0.114 * b;
        let sat = 1.22;
        let exp = 0.80;
        px[0] = ((l + (r - l) * sat) * exp).clamp(0.0, 255.0) as u8;
        px[1] = ((l + (g - l) * sat) * exp).clamp(0.0, 255.0) as u8;
        px[2] = ((l + (b - l) * sat) * exp).clamp(0.0, 255.0) as u8;
    }
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    image::DynamicImage::ImageRgba8(blurred)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;
    Some(out)
}
