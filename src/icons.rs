use iced::widget::svg::{self, Svg};
use iced::{Color, Length};

fn make_svg(path_data: &str, color: Color, size: f32) -> Svg<'static> {
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        (color.r * 255.0).round() as u8,
        (color.g * 255.0).round() as u8,
        (color.b * 255.0).round() as u8
    );
    let doc = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="{hex}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{path_data}</svg>"#
    );
    svg::Svg::new(svg::Handle::from_memory(doc.into_bytes()))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
}

fn make_filled_svg(path_data: &str, color: Color, size: f32) -> Svg<'static> {
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        (color.r * 255.0).round() as u8,
        (color.g * 255.0).round() as u8,
        (color.b * 255.0).round() as u8
    );
    let doc = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="{hex}" stroke="{hex}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{path_data}</svg>"#
    );
    svg::Svg::new(svg::Handle::from_memory(doc.into_bytes()))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
}

pub fn home(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<path d="M3 9l9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><polyline points="9 22 9 12 15 12 15 22"/>"#, color, size)
}

pub fn disc(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="3"/>"#, color, size)
}

pub fn search(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>"#, color, size)
}

pub fn gem(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<path d="M6 3h12l4 6-10 13L2 9z"/><path d="M2 9h20"/><path d="M12 22V9"/>"#, color, size)
}

pub fn library(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<path d="M4 19.5v-15"/><path d="M9 19.5v-15"/><path d="M14 5l4 14.5"/>"#, color, size)
}

pub fn settings(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/>"#, color, size)
}

pub fn play(color: Color, size: f32) -> Svg<'static> {
    make_filled_svg(r#"<polygon points="6 4 20 12 6 20 6 4"/>"#, color, size)
}

pub fn pause(color: Color, size: f32) -> Svg<'static> {
    make_filled_svg(r#"<rect x="6" y="4" width="4" height="16"/><rect x="14" y="4" width="4" height="16"/>"#, color, size)
}

pub fn prev(color: Color, size: f32) -> Svg<'static> {
    make_filled_svg(r#"<polygon points="19 20 9 12 19 4 19 20"/><line x1="5" y1="19" x2="5" y2="5"/>"#, color, size)
}

pub fn next(color: Color, size: f32) -> Svg<'static> {
    make_filled_svg(r#"<polygon points="5 4 15 12 5 20 5 4"/><line x1="19" y1="5" x2="19" y2="19"/>"#, color, size)
}

pub fn shuffle(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<polyline points="16 3 21 3 21 8"/><line x1="4" y1="20" x2="21" y2="3"/><polyline points="21 16 21 21 16 21"/><line x1="15" y1="15" x2="21" y2="21"/><line x1="4" y1="4" x2="9" y2="9"/>"#, color, size)
}

pub fn repeat(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<polyline points="17 1 21 5 17 9"/><path d="M3 11V9a4 4 0 0 1 4-4h14"/><polyline points="7 23 3 19 7 15"/><path d="M21 13v2a4 4 0 0 1-4 4H3"/>"#, color, size)
}

pub fn heart(color: Color, filled: bool, size: f32) -> Svg<'static> {
    let p = r#"<path d="M20.84 4.61a5.5 5.5 0 0 0-7.78 0L12 5.67l-1.06-1.06a5.5 5.5 0 0 0-7.78 7.78l1.06 1.06L12 21.23l7.78-7.78 1.06-1.06a5.5 5.5 0 0 0 0-7.78z"/>"#;
    if filled {
        make_filled_svg(p, color, size)
    } else {
        make_svg(p, color, size)
    }
}

pub fn volume(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/>"#, color, size)
}

pub fn maximize(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<polyline points="15 3 21 3 21 9"/><polyline points="9 21 3 21 3 15"/><line x1="21" y1="3" x2="14" y2="10"/><line x1="3" y1="21" x2="10" y2="14"/>"#, color, size)
}

pub fn close_x(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/>"#, color, size)
}

pub fn check(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<polyline points="20 6 9 17 4 12"/>"#, color, size)
}

pub fn minus(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<line x1="5" y1="12" x2="19" y2="12"/>"#, color, size)
}

pub fn square(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<rect x="5" y="5" width="14" height="14" rx="2"/>"#, color, size)
}

pub fn sliders(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<line x1="4" y1="21" x2="4" y2="14"/><line x1="4" y1="10" x2="4" y2="3"/><line x1="12" y1="21" x2="12" y2="12"/><line x1="12" y1="8" x2="12" y2="3"/><line x1="20" y1="21" x2="20" y2="16"/><line x1="20" y1="12" x2="20" y2="3"/><line x1="1" y1="14" x2="7" y2="14"/><line x1="9" y1="8" x2="15" y2="8"/><line x1="17" y1="16" x2="23" y2="16"/>"#, color, size)
}

pub fn wallpaper(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<rect x="3" y="3" width="18" height="14" rx="2"/><line x1="8" y1="21" x2="16" y2="21"/><line x1="12" y1="17" x2="12" y2="21"/>"#, color, size)
}

pub fn radio_jam(color: Color, size: f32) -> Svg<'static> {
    make_svg(
        r#"<circle cx="12" cy="12" r="2.2"/><path d="M16.24 7.76a6 6 0 0 1 0 8.49"/><path d="M7.76 16.24a6 6 0 0 1 0-8.49"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/><path d="M4.93 19.07a10 10 0 0 1 0-14.14"/>"#,
        color,
        size,
    )
}

pub fn music_note(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>"#, color, size)
}

pub fn copy(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/>"#, color, size)
}

pub fn palette(color: Color, size: f32) -> Svg<'static> {
    make_svg(
        r#"<circle cx="13.5" cy="6.5" r="1"/><circle cx="17.5" cy="10.5" r="1"/><circle cx="8.5" cy="7.5" r="1"/><circle cx="6.5" cy="12.5" r="1"/><path d="M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.93 0 1.65-.75 1.65-1.69 0-.44-.18-.84-.44-1.13-.26-.29-.44-.69-.44-1.13 0-.93.75-1.69 1.69-1.69h2c3.05 0 5.54-2.49 5.54-5.54C22 6.08 17.52 2 12 2z"/>"#,
        color,
        size,
    )
}

pub fn chevron_left(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<polyline points="15 18 9 12 15 6"/>"#, color, size)
}

pub fn chevron_right(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<polyline points="9 18 15 12 9 6"/>"#, color, size)
}

pub fn arrow_right(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<line x1="5" y1="12" x2="19" y2="12"/><polyline points="12 5 19 12 12 19"/>"#, color, size)
}

pub fn plus(color: Color, size: f32) -> Svg<'static> {
    make_svg(r#"<line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/>"#, color, size)
}

pub fn users(color: Color, size: f32) -> Svg<'static> {
    make_svg(
        r#"<path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M23 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/>"#,
        color,
        size,
    )
}

pub fn list_queue(color: Color, size: f32) -> Svg<'static> {
    make_svg(
        r#"<line x1="8" y1="6" x2="21" y2="6"/><line x1="8" y1="12" x2="21" y2="12"/><line x1="8" y1="18" x2="21" y2="18"/><circle cx="4" cy="6" r="1"/><circle cx="4" cy="12" r="1"/><circle cx="4" cy="18" r="1"/>"#,
        color,
        size,
    )
}

pub fn lyrics_bubble(color: Color, size: f32) -> Svg<'static> {
    make_svg(
        r#"<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/><line x1="8" y1="9" x2="16" y2="9"/><line x1="8" y1="13" x2="13" y2="13"/>"#,
        color,
        size,
    )
}

pub fn more_dots(color: Color, size: f32) -> Svg<'static> {
    make_svg(
        r#"<circle cx="5" cy="12" r="1.4"/><circle cx="12" cy="12" r="1.4"/><circle cx="19" cy="12" r="1.4"/>"#,
        color,
        size,
    )
}

pub fn exit_fullscreen(color: Color, size: f32) -> Svg<'static> {
    make_svg(
        r#"<polyline points="4 14 10 14 10 20"/><polyline points="20 10 14 10 14 4"/><line x1="14" y1="10" x2="21" y2="3"/><line x1="3" y1="21" x2="10" y2="14"/>"#,
        color,
        size,
    )
}
