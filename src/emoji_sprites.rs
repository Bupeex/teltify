use std::collections::HashMap;
use std::sync::OnceLock;

use iced::widget::{image as iced_image, row, text, Container};
use iced::{Alignment, Color, Element, Length};

pub const PICKER_EMOJIS: &[(&str, &str)] = &[
    ("❤️", "Corazón"),
    ("🔥", "Fuego"),
    ("😂", "Risa"),
    ("😍", "Enamorado"),
    ("😭", "Llorando"),
    ("💯", "Cien"),
    ("🤯", "Mente volada"),
    ("🥳", "Fiesta"),
    ("🎧", "Auriculares"),
    ("🎵", "Música"),
    ("🎶", "Notas"),
    ("✨", "Brillos"),
    ("👑", "Corona"),
    ("🙌", "Manos arriba"),
    ("👏", "Aplausos"),
    ("👍", "Pulgar arriba"),
    ("🙏", "Por favor / Gracias"),
    ("💪", "Fuerza"),
    ("😎", "Con gafas"),
    ("🤩", "Estrellas"),
    ("😘", "Beso"),
    ("🥺", "Tierno"),
    ("😱", "Asombro"),
    ("🤔", "Pensando"),
    ("💖", "Corazón brillante"),
    ("💔", "Corazón roto"),
    ("💜", "Corazón morado"),
    ("💙", "Corazón azul"),
    ("🎉", "Confeti"),
    ("💎", "Diamante"),
    ("⚡", "Rayo"),
    ("🌙", "Luna"),
    ("🚀", "Cohete"),
    ("🏆", "Trofeo"),
    ("👻", "Fantasma"),
    ("💀", "Calavera"),
];

pub fn emoji_codepoint_key(em: &str) -> String {
    let parts: Vec<String> = em
        .chars()
        .filter(|&c| c != '\u{FE0F}')
        .map(|c| format!("{:x}", c as u32))
        .collect();
    parts.join("-")
}

fn embedded_bytes(code: &str) -> Option<&'static [u8]> {
    Some(match code {
        "2764" => include_bytes!("../assets/emojis/2764.png"),
        "1f525" => include_bytes!("../assets/emojis/1f525.png"),
        "1f602" => include_bytes!("../assets/emojis/1f602.png"),
        "1f60d" => include_bytes!("../assets/emojis/1f60d.png"),
        "1f3a7" => include_bytes!("../assets/emojis/1f3a7.png"),
        "1f3b5" => include_bytes!("../assets/emojis/1f3b5.png"),
        "1f973" => include_bytes!("../assets/emojis/1f973.png"),
        "1f64c" => include_bytes!("../assets/emojis/1f64c.png"),
        "1f62d" => include_bytes!("../assets/emojis/1f62d.png"),
        "2728" => include_bytes!("../assets/emojis/2728.png"),
        "1f4af" => include_bytes!("../assets/emojis/1f4af.png"),
        "1f451" => include_bytes!("../assets/emojis/1f451.png"),
        "1f60a" => include_bytes!("../assets/emojis/1f60a.png"),
        "1f92f" => include_bytes!("../assets/emojis/1f92f.png"),
        "1f60e" => include_bytes!("../assets/emojis/1f60e.png"),
        "1f618" => include_bytes!("../assets/emojis/1f618.png"),
        "1f929" => include_bytes!("../assets/emojis/1f929.png"),
        "1f605" => include_bytes!("../assets/emojis/1f605.png"),
        "1f606" => include_bytes!("../assets/emojis/1f606.png"),
        "1f609" => include_bytes!("../assets/emojis/1f609.png"),
        "1f60c" => include_bytes!("../assets/emojis/1f60c.png"),
        "1f614" => include_bytes!("../assets/emojis/1f614.png"),
        "1f622" => include_bytes!("../assets/emojis/1f622.png"),
        "1f621" => include_bytes!("../assets/emojis/1f621.png"),
        "1f97a" => include_bytes!("../assets/emojis/1f97a.png"),
        "1f631" => include_bytes!("../assets/emojis/1f631.png"),
        "1f914" => include_bytes!("../assets/emojis/1f914.png"),
        "1f92b" => include_bytes!("../assets/emojis/1f92b.png"),
        "1f92d" => include_bytes!("../assets/emojis/1f92d.png"),
        "1f917" => include_bytes!("../assets/emojis/1f917.png"),
        "1f44f" => include_bytes!("../assets/emojis/1f44f.png"),
        "1f44d" => include_bytes!("../assets/emojis/1f44d.png"),
        "1f44e" => include_bytes!("../assets/emojis/1f44e.png"),
        "1f64f" => include_bytes!("../assets/emojis/1f64f.png"),
        "1f4aa" => include_bytes!("../assets/emojis/1f4aa.png"),
        "270c" => include_bytes!("../assets/emojis/270c.png"),
        "1f91f" => include_bytes!("../assets/emojis/1f91f.png"),
        "1f919" => include_bytes!("../assets/emojis/1f919.png"),
        "1f496" => include_bytes!("../assets/emojis/1f496.png"),
        "1f494" => include_bytes!("../assets/emojis/1f494.png"),
        "1f49c" => include_bytes!("../assets/emojis/1f49c.png"),
        "1f499" => include_bytes!("../assets/emojis/1f499.png"),
        "1f49a" => include_bytes!("../assets/emojis/1f49a.png"),
        "1f9e1" => include_bytes!("../assets/emojis/1f9e1.png"),
        "1f5a4" => include_bytes!("../assets/emojis/1f5a4.png"),
        "1f90d" => include_bytes!("../assets/emojis/1f90d.png"),
        "1f3b6" => include_bytes!("../assets/emojis/1f3b6.png"),
        "1f3a4" => include_bytes!("../assets/emojis/1f3a4.png"),
        "1f3b8" => include_bytes!("../assets/emojis/1f3b8.png"),
        "1f3b9" => include_bytes!("../assets/emojis/1f3b9.png"),
        "1f941" => include_bytes!("../assets/emojis/1f941.png"),
        "1f4bf" => include_bytes!("../assets/emojis/1f4bf.png"),
        "1f389" => include_bytes!("../assets/emojis/1f389.png"),
        "1f38a" => include_bytes!("../assets/emojis/1f38a.png"),
        "1f388" => include_bytes!("../assets/emojis/1f388.png"),
        "1f48e" => include_bytes!("../assets/emojis/1f48e.png"),
        "26a1" => include_bytes!("../assets/emojis/26a1.png"),
        "1f31f" => include_bytes!("../assets/emojis/1f31f.png"),
        "1f319" => include_bytes!("../assets/emojis/1f319.png"),
        "2600" => include_bytes!("../assets/emojis/2600.png"),
        "1f308" => include_bytes!("../assets/emojis/1f308.png"),
        "1f339" => include_bytes!("../assets/emojis/1f339.png"),
        "1f340" => include_bytes!("../assets/emojis/1f340.png"),
        "1f37e" => include_bytes!("../assets/emojis/1f37e.png"),
        "1f37b" => include_bytes!("../assets/emojis/1f37b.png"),
        "2615" => include_bytes!("../assets/emojis/2615.png"),
        "1f47b" => include_bytes!("../assets/emojis/1f47b.png"),
        "1f480" => include_bytes!("../assets/emojis/1f480.png"),
        "1f47d" => include_bytes!("../assets/emojis/1f47d.png"),
        "1f680" => include_bytes!("../assets/emojis/1f680.png"),
        "1f3c6" => include_bytes!("../assets/emojis/1f3c6.png"),
        "1f947" => include_bytes!("../assets/emojis/1f947.png"),
        _ => return None,
    })
}

fn sprite_cache() -> &'static std::sync::Mutex<HashMap<String, iced_image::Handle>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, iced_image::Handle>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub fn get_emoji_handle(em: &str) -> Option<iced_image::Handle> {
    let key = emoji_codepoint_key(em);
    if key.is_empty() {
        return None;
    }
    if let Ok(guard) = sprite_cache().lock() {
        if let Some(h) = guard.get(&key) {
            return Some(h.clone());
        }
    }
    if let Some(bytes) = embedded_bytes(&key) {
        let h = iced_image::Handle::from_bytes(bytes);
        if let Ok(mut guard) = sprite_cache().lock() {
            guard.insert(key, h.clone());
        }
        return Some(h);
    }
    // Check disk cache in app_cache_dir/emojis/
    if let Some(cdir) = dirs::cache_dir() {
        let p = cdir.join("Teltify").join("emojis").join(format!("{}.png", key));
        if let Ok(bytes) = std::fs::read(p) {
            let h = iced_image::Handle::from_bytes(bytes);
            if let Ok(mut guard) = sprite_cache().lock() {
                guard.insert(key, h.clone());
            }
            return Some(h);
        }
    }
    None
}

pub fn render_emoji<'a, M: 'a>(em: &str, size: f32) -> Element<'a, M> {
    if let Some(handle) = get_emoji_handle(em) {
        Container::new(
            iced_image::Image::new(handle)
                .width(Length::Fixed(size))
                .height(Length::Fixed(size))
                .content_fit(iced::ContentFit::Contain),
        )
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .into()
    } else {
        text(em.to_string())
            .font(iced::Font {
                family: iced::font::Family::Name("Segoe UI Emoji"),
                ..iced::Font::DEFAULT
            })
            .size(size)
            .into()
    }
}

pub fn render_chat_text_with_emojis<'a, M: 'a>(txt: &str, size: f32, color: Color) -> Element<'a, M> {
    let chars: Vec<char> = txt.chars().collect();
    let mut tokens: Vec<(bool, String)> = Vec::new();
    let mut i = 0usize;
    let mut buf = String::new();
    let mut has_emoji = false;
    let mut has_non_emoji = false;

    while i < chars.len() {
        let c = chars[i];
        // Try 2-char sequence (e.g. char + U+FE0F) then 1-char
        let two = if i + 1 < chars.len() && chars[i + 1] == '\u{FE0F}' {
            let mut s = String::new();
            s.push(c);
            s.push('\u{FE0F}');
            Some(s)
        } else {
            None
        };
        if let Some(ref s2) = two {
            if get_emoji_handle(s2).is_some() {
                if !buf.is_empty() {
                    if !buf.trim().is_empty() {
                        has_non_emoji = true;
                    }
                    tokens.push((false, std::mem::take(&mut buf)));
                }
                has_emoji = true;
                tokens.push((true, s2.clone()));
                i += 2;
                continue;
            }
        }
        let s1 = c.to_string();
        if (c as u32) >= 0x2600 && get_emoji_handle(&s1).is_some() {
            if !buf.is_empty() {
                if !buf.trim().is_empty() {
                    has_non_emoji = true;
                }
                tokens.push((false, std::mem::take(&mut buf)));
            }
            has_emoji = true;
            tokens.push((true, s1));
            i += 1;
            continue;
        }
        if !c.is_whitespace() && c != '\u{FE0F}' {
            has_non_emoji = true;
        }
        buf.push(c);
        i += 1;
    }
    if !buf.is_empty() {
        tokens.push((false, buf));
    }
    if !has_emoji {
        return text(txt.to_string()).size(size).color(color).into();
    }
    let emoji_sz = if !has_non_emoji { (size + 10.0).min(28.0) } else { size + 2.0 };
    let mut r = row![].spacing(3).align_y(Alignment::Center);
    for (is_em, val) in tokens {
        if is_em {
            r = r.push(render_emoji(&val, emoji_sz));
        } else if !val.trim().is_empty() || has_non_emoji {
            r = r.push(text(val).size(size).color(color));
        }
    }
    r.into()
}
