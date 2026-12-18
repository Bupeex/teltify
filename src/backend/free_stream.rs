use crate::config;
use crate::models::{RgbColor, SearchResults, TrackInfo};
use futures_util::stream::{self, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::Mutex;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

const YTDLP_WIN_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";

static YTDLP_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static STREAM_CACHE: OnceLock<Mutex<HashMap<String, (String, Instant)>>> = OnceLock::new();
static TRENDING_CACHE: OnceLock<Mutex<Option<(Vec<TrackInfo>, Instant)>>> = OnceLock::new();
static GIF_CACHE: OnceLock<Mutex<HashMap<String, (Option<String>, Instant)>>> = OnceLock::new();
static COVER_DISK_CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
static SHARED_HTTP: OnceLock<Client> = OnceLock::new();
static SHARED_STREAM_HTTP: OnceLock<Client> = OnceLock::new();
type InFlightMap = HashMap<String, tokio::sync::watch::Receiver<Option<Result<String, String>>>>;
static IN_FLIGHT_STREAMS: OnceLock<Mutex<InFlightMap>> = OnceLock::new();

fn in_flight_streams() -> &'static Mutex<InFlightMap> {
    IN_FLIGHT_STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn shared_http_client() -> &'static Client {
    SHARED_HTTP.get_or_init(|| {
        Client::builder()
            .timeout(Duration::from_secs(12))
            .pool_max_idle_per_host(6)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_adaptive_window(true)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

pub fn shared_stream_http_client() -> &'static Client {
    SHARED_STREAM_HTTP.get_or_init(|| {
        Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(6)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_adaptive_window(true)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

pub async fn pre_resolve_queue(tracks: Vec<TrackInfo>) -> Vec<(TrackInfo, String)> {
    let list: Vec<TrackInfo> = tracks.into_iter().take(3).collect();
    let lyrics_list = list.clone();
    tokio::spawn(async move {
        stream::iter(lyrics_list)
            .for_each_concurrent(2, |tr| async move {
                let album = if tr.album.is_empty() { None } else { Some(tr.album) };
                let dur = if tr.duration_ms > 0 { Some(tr.duration_ms) } else { None };
                let _ = crate::lyrics::fetch_lyrics(&tr.artist, &tr.title, album.as_deref(), dur).await;
            })
            .await;
    });
    stream::iter(list)
        .map(|tr| async move {
            let dur = if tr.duration_ms > 0 { Some(tr.duration_ms) } else { None };
            match resolve_stream_url_for_track(&tr.uri, &tr.artist, &tr.title, dur).await {
                Ok(url) => Some((tr, url)),
                Err(_) => None,
            }
        })
        .buffer_unordered(2)
        .filter_map(|x| async move { x })
        .collect()
        .await
}

pub async fn invalidate_cached_stream(uri: &str, artist: &str, title: &str) {
    let direct_yt = uri.strip_prefix("yt:video:").map(|id| {
        format!("https://www.youtube.com/watch?v={}", id.trim())
    });
    let search_query = sanitize_track_query(artist, title);
    let cache_key = direct_yt.unwrap_or_else(|| search_query.to_lowercase());
    let mut cache = stream_cache().lock().await;
    cache.remove(&cache_key);
    eprintln!("[AudioDebug] Invalidated expired stream cache for '{}'", cache_key);
}

fn is_derived_version_rejected(requested_query: &str, candidate_text: &str) -> bool {
    let req = requested_query.to_lowercase();
    let cand = candidate_text.to_lowercase();
    const DERIVED_TERMS: &[&str] = &[
        "remix", "rmx", "slowed", "reverb", "sped up", "speed up", "nightcore",
        "8d", "bass boosted", "cover", "live", "en vivo", "directo", "bootleg",
        "mashup", "dj mix", "club mix", "extended", "edit", "flip",
        "instrumental", "karaoke", "acapella", "parody",
    ];
    for term in DERIVED_TERMS {
        if !req.contains(term) && cand.contains(term) {
            return true;
        }
    }
    false
}

fn normalize_match_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.to_lowercase().chars() {
        let mapped = match ch {
            'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        };
        out.push(mapped);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_match_tokens(input: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "official", "audio", "oficial", "video", "videoclip", "feat", "ft",
        "lyrics", "letra", "topic", "vevo", "hd", "4k", "explicit", "the",
    ];
    normalize_match_text(input)
        .split_whitespace()
        .filter(|w| w.len() >= 2 && !STOP.contains(w))
        .map(|w| w.to_string())
        .collect()
}

async fn resolve_ytmusic_song_video_id(artist: &str, title: &str, target_secs: Option<i64>) -> Option<String> {
    let clean_query = sanitize_track_query(artist, title);
    let ytm_query = clean_query.replace(" - ", " ");
    let body = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB_REMIX",
                "clientVersion": "1.20241125.01.00"
            }
        },
        "query": ytm_query,
        "params": "EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D"
    });
    let resp = shared_http_client()
        .post("https://music.youtube.com/youtubei/v1/search?prettyPrint=false")
        .header("Origin", "https://music.youtube.com")
        .timeout(Duration::from_millis(1800))
        .json(&body)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: Value = resp.json().await.ok()?;
    let mut best: Option<(i32, String)> = None;

    fn collect_ytm_items(v: &Value, out: &mut Vec<(String, String, Option<i64>)>) {
        match v {
            Value::Object(map) => {
                if let Some(renderer) = map.get("musicResponsiveListItemRenderer") {
                    let vid = renderer
                        .pointer("/playlistItemData/videoId")
                        .or_else(|| renderer.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    if vid.len() == 11 {
                        let mut text_parts = Vec::new();
                        let mut dur_secs: Option<i64> = None;
                        if let Some(cols) = renderer.get("flexColumns").and_then(|c| c.as_array()) {
                            for col in cols {
                                if let Some(runs) = col.pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs").and_then(|r| r.as_array()) {
                                    for run in runs {
                                        if let Some(t) = run.get("text").and_then(|s| s.as_str()) {
                                            text_parts.push(t.to_string());
                                            // Parse mm:ss duration if present
                                            let parts: Vec<&str> = t.trim().split(':').collect();
                                            if parts.len() == 2 {
                                                if let (Ok(m), Ok(s)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
                                                    if s < 60 {
                                                        dur_secs = Some(m * 60 + s);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        out.push((vid, text_parts.join(" "), dur_secs));
                    }
                }
                for child in map.values() {
                    collect_ytm_items(child, out);
                }
            }
            Value::Array(arr) => {
                for child in arr {
                    collect_ytm_items(child, out);
                }
            }
            _ => {}
        }
    }

    let mut items = Vec::new();
    collect_ytm_items(&val, &mut items);
    let clean_title_only = strip_noise_brackets(title);
    let title_tokens = extract_match_tokens(&clean_title_only);
    let primary_artist = artist
        .split([',', ';'])
        .next()
        .unwrap_or(artist)
        .split(" feat.")
        .next()
        .unwrap_or(artist)
        .split(" ft.")
        .next()
        .unwrap_or(artist)
        .trim();
    let artist_tokens = extract_match_tokens(primary_artist);
    let norm_title = normalize_match_text(&clean_title_only);

    for (vid, meta_text, dur_opt) in items {
        if is_derived_version_rejected(&clean_query, &meta_text) {
            continue;
        }
        if let (Some(t_s), Some(c_s)) = (target_secs, dur_opt) {
            if (t_s - c_s).abs() > 6 {
                continue;
            }
        }
        let norm_meta = normalize_match_text(&meta_text);
        let title_hits = title_tokens.iter().filter(|t| norm_meta.contains(t.as_str())).count();
        if !title_tokens.is_empty() {
            if title_hits == 0 || (title_tokens.len() >= 2 && title_hits * 10 < title_tokens.len() * 6) {
                continue;
            }
        }
        let artist_hits = artist_tokens.iter().filter(|a| norm_meta.contains(a.as_str())).count();
        if !artist_tokens.is_empty() && artist_hits == 0 {
            continue;
        }

        let low = meta_text.to_lowercase();
        let mut sc = (title_hits as i32) * 20 + (artist_hits as i32) * 25;
        if !norm_title.is_empty() && norm_meta.contains(&norm_title) {
            sc += 35;
        }
        if low.contains("official audio") || low.contains("topic") {
            sc += 15;
        }
        if let (Some(t_s), Some(c_s)) = (target_secs, dur_opt) {
            let diff = (t_s - c_s).abs();
            if diff <= 2 {
                sc += 25;
            } else {
                sc += 10;
            }
        }
        if best.as_ref().map(|b| sc > b.0).unwrap_or(true) {
            best = Some((sc, vid));
        }
    }
    best.map(|(_, vid)| vid)
}

pub const DEFAULT_DESKTOP_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";
pub const ANDROID_VR_UA: &str =
    "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";
pub const IOS_YT_UA: &str =
    "com.google.ios.youtube/20.03.02 (iPhone16,2; U; CPU iOS 18_2_1 like Mac OS X;)";

#[derive(Clone, Debug)]
pub struct ValidatedAudioStream {
    pub url: String,
    pub user_agent: String,
    pub content_type: String,
    pub head_bytes: bytes::Bytes,
    pub total_len: Option<u64>,
}

/// Detecta el códec/contenedor real inspeccionando los primeros bytes (`bytes=0-4095+`) para garantizar
/// que jamás llegue HTML vacío, JSON de error o un stream corrupto al reproductor (`NotSupportedError`).
pub fn detect_verified_audio_mime(bytes: &[u8], raw_ct: &str) -> Option<String> {
    if bytes.len() < 128 {
        return None;
    }
    let head_ascii = String::from_utf8_lossy(&bytes[..bytes.len().min(96)]).to_lowercase();
    if head_ascii.contains("<!doctype")
        || head_ascii.contains("<html")
        || head_ascii.trim_start().starts_with("{\"error")
        || head_ascii.trim_start().starts_with("#extm3u")
    {
        return None;
    }
    if bytes.len() >= 12
        && (&bytes[4..8] == b"ftyp"
            || &bytes[4..8] == b"styp"
            || &bytes[4..8] == b"moov"
            || &bytes[4..8] == b"moof")
    {
        return Some("audio/mp4".to_string());
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("audio/webm".to_string());
    }
    if bytes.starts_with(b"ID3") || (bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0) {
        return Some("audio/mpeg".to_string());
    }
    if bytes.starts_with(b"OggS") {
        return Some("audio/ogg".to_string());
    }
    if bytes.starts_with(b"fLaC") {
        return Some("audio/flac".to_string());
    }
    if bytes.starts_with(b"RIFF") {
        return Some("audio/wav".to_string());
    }
    let ct_low = raw_ct.trim().to_lowercase();
    if ct_low.starts_with("audio/") && !ct_low.contains("mpegurl") {
        return Some(ct_low);
    }
    if ct_low == "video/mp4" {
        return Some("audio/mp4".to_string());
    }
    None
}

pub fn infer_required_user_agent(url: &str) -> &'static str {
    if url.contains("c=ANDROID_VR") {
        ANDROID_VR_UA
    } else if url.contains("c=IOS") {
        IOS_YT_UA
    } else {
        DEFAULT_DESKTOP_UA
    }
}

pub async fn probe_and_validate_audio_stream(
    url: &str,
    explicit_ua: Option<&str>,
) -> Option<ValidatedAudioStream> {
    let candidates: Vec<&'static str> = match explicit_ua {
        Some(ua) if ua == IOS_YT_UA => vec![IOS_YT_UA, DEFAULT_DESKTOP_UA],
        Some(ua) if ua == ANDROID_VR_UA => vec![ANDROID_VR_UA, DEFAULT_DESKTOP_UA],
        Some(_) => vec![DEFAULT_DESKTOP_UA, IOS_YT_UA],
        None => {
            let inferred = infer_required_user_agent(url);
            if inferred == IOS_YT_UA {
                vec![IOS_YT_UA, DEFAULT_DESKTOP_UA]
            } else if inferred == ANDROID_VR_UA {
                vec![ANDROID_VR_UA, DEFAULT_DESKTOP_UA]
            } else {
                vec![DEFAULT_DESKTOP_UA, IOS_YT_UA, ANDROID_VR_UA]
            }
        }
    };
    for ua in candidates {
        let Ok(resp) = shared_stream_http_client()
            .get(url)
            .header(reqwest::header::USER_AGENT, ua)
            .header(reqwest::header::RANGE, "bytes=0-196607")
            .timeout(Duration::from_millis(2800))
            .send()
            .await
        else {
            continue;
        };
        let st = resp.status();
        if !st.is_success() && st != reqwest::StatusCode::PARTIAL_CONTENT {
            continue;
        }
        let raw_ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let total_len = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|cr| cr.split('/').nth(1))
            .and_then(|s| s.trim().parse::<u64>().ok())
            .or_else(|| {
                if st == reqwest::StatusCode::OK {
                    resp.content_length()
                } else {
                    None
                }
            });

        let Ok(bytes) = resp.bytes().await else {
            continue;
        };
        if let Some(verified_mime) = detect_verified_audio_mime(&bytes, &raw_ct) {
            return Some(ValidatedAudioStream {
                url: url.to_string(),
                user_agent: ua.to_string(),
                content_type: verified_mime,
                head_bytes: bytes,
                total_len,
            });
        }
    }
    None
}

pub async fn extract_palette_3_colors(url: &str) -> Vec<RgbColor> {
    let clean = url.trim();
    if !clean.starts_with("http://") && !clean.starts_with("https://") {
        return vec![RgbColor::default()];
    }
    let Ok(resp) = shared_http_client().get(clean).send().await else {
        return vec![RgbColor::default()];
    };
    let Ok(bytes) = resp.bytes().await else {
        return vec![RgbColor::default()];
    };
    tokio::task::spawn_blocking(move || {
        let Ok(img) = image::load_from_memory(&bytes) else {
            return vec![RgbColor::default()];
        };
        let small = img
            .resize_exact(20, 20, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let mut buckets: HashMap<(u8, u8, u8), (u64, u64, u64, u64)> = HashMap::new();
        for px in small.pixels() {
            let (r, g, b) = (px[0], px[1], px[2]);
            let rf = r as f32 / 255.0;
            let gf = g as f32 / 255.0;
            let bf = b as f32 / 255.0;
            let max_cf = rf.max(gf).max(bf);
            let min_cf = rf.min(gf).min(bf);
            let delta = max_cf - min_cf;
            let l = (max_cf + min_cf) * 0.5;
            let s = if delta < 0.0001 {
                0.0
            } else {
                delta / (1.0 - (2.0 * l - 1.0).abs()).max(0.0001)
            };
            if s < 0.25 || !(0.14..=0.85).contains(&l) {
                continue;
            }
            let key = (r / 42, g / 42, b / 42);
            let weight = 1 + ((s * 10.0) as u64);
            let entry = buckets.entry(key).or_insert((0, 0, 0, 0));
            entry.0 += weight;
            entry.1 += (r as u64) * weight;
            entry.2 += (g as u64) * weight;
            entry.3 += (b as u64) * weight;
        }
        let mut ranked: Vec<(u64, RgbColor)> = buckets
            .into_values()
            .filter(|(cnt, _, _, _)| *cnt > 0)
            .map(|(cnt, sr, sg, sb)| {
                (
                    cnt,
                    RgbColor {
                        r: (sr / cnt).min(255) as u8,
                        g: (sg / cnt).min(255) as u8,
                        b: (sb / cnt).min(255) as u8,
                    },
                )
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0));
        let out: Vec<RgbColor> = ranked.into_iter().take(3).map(|(_, c)| c).collect();
        if out.is_empty() {
            vec![RgbColor::default()]
        } else {
            out
        }
    })
    .await
    .unwrap_or_else(|_| vec![RgbColor::default()])
}

fn cover_cache_path() -> PathBuf {
    config::app_data_dir().join("covers_cache.json")
}

async fn load_cover_cache() -> &'static Mutex<HashMap<String, String>> {
    let lock = COVER_DISK_CACHE.get_or_init(|| {
        let map = std::fs::read_to_string(cover_cache_path())
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, String>>(&s).ok())
            .unwrap_or_default();
        Mutex::new(map)
    });
    lock
}

static LAST_COVER_FLUSH: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

async fn persist_cover_cache(map: &HashMap<String, String>) {
    let flush_lock = LAST_COVER_FLUSH.get_or_init(|| Mutex::new(None));
    {
        let mut last = flush_lock.lock().await;
        if let Some(ts) = *last {
            if ts.elapsed() < Duration::from_secs(45) {
                return;
            }
        }
        *last = Some(Instant::now());
    }
    if let Ok(json) = serde_json::to_string(map) {
        let _ = tokio::fs::write(cover_cache_path(), json).await;
    }
}

pub async fn enrich_tracks_covers(tracks: Vec<TrackInfo>) -> Vec<TrackInfo> {
    let needs_work = tracks.iter().any(|t| t.cover_url.as_deref().unwrap_or("").is_empty());
    if !needs_work {
        return tracks;
    }

    let cache_mutex = load_cover_cache().await;
    let client = shared_http_client().clone();

    let existing_cache = cache_mutex.lock().await.clone();
    let mut new_entries: Vec<(String, String)> = Vec::new();

    let jobs: Vec<(usize, Option<String>, String, String, String)> = tracks
        .iter()
        .enumerate()
        .map(|(idx, tr)| {
            let tr_cover = tr.cover_url.clone().filter(|s| !s.is_empty());
            let clean_artist = tr
                .artist
                .split(&[',', '&', '('][..])
                .next()
                .unwrap_or(&tr.artist)
                .trim()
                .to_string();
            let clean_title = tr.title.trim().to_string();
            let key = format!(
                "{}|{}",
                normalize_text(&clean_artist),
                normalize_text(&clean_title)
            );
            (idx, tr_cover, clean_artist, clean_title, key)
        })
        .collect();

    let results: Vec<(usize, Option<String>, Option<(String, String)>)> = stream::iter(jobs)
        .map(|(idx, tr_cover, clean_artist, clean_title, key)| {
            let client = client.clone();
            let existing = existing_cache.clone();

            async move {
                if tr_cover.is_some() {
                    return (idx, tr_cover, None);
                }
                if let Some(cached) = existing.get(&key) {
                    return (idx, Some(cached.clone()), None);
                }
                let q = format!("{} {}", clean_artist, clean_title);
                let dz_url = format!(
                    "https://api.deezer.com/search?q={}&limit=1",
                    urlencoding::encode(&q)
                );
                let want_artist = clean_artist.to_lowercase();
                let artist_matches = |candidate: &str| -> bool {
                    if want_artist.is_empty() || want_artist == "desconocido" || want_artist == "importado" {
                        return true;
                    }
                    let c = candidate.to_lowercase();
                    !c.is_empty() && (c.contains(&want_artist) || want_artist.contains(&c))
                };
                if let Ok(resp) = client.get(&dz_url).send().await {
                    if let Ok(v) = resp.json::<Value>().await {
                        let dz_art = v.pointer("/data/0/artist/name").and_then(|a| a.as_str()).unwrap_or("");
                        if artist_matches(dz_art) {
                            if let Some(cov) = v
                                .pointer("/data/0/album/cover_big")
                                .or_else(|| v.pointer("/data/0/album/cover_medium"))
                                .and_then(|c| c.as_str())
                            {
                                let cov_str = cov.to_string();
                                return (idx, Some(cov_str.clone()), Some((key, cov_str)));
                            }
                        }
                    }
                }
                let it_url = format!(
                    "https://itunes.apple.com/search?term={}&media=music&entity=song&limit=1",
                    urlencoding::encode(&q)
                );
                if let Ok(resp) = client.get(&it_url).send().await {
                    if let Ok(v) = resp.json::<Value>().await {
                        let it_art = v.pointer("/results/0/artistName").and_then(|a| a.as_str()).unwrap_or("");
                        if artist_matches(it_art) {
                            if let Some(cov) = v
                                .pointer("/results/0/artworkUrl100")
                                .and_then(|c| c.as_str())
                            {
                                let cov_str = cov.replace("100x100bb", "600x600bb");
                                return (idx, Some(cov_str.clone()), Some((key, cov_str)));
                            }
                        }
                    }
                }
                (idx, None, None)
            }
        })
    .buffer_unordered(8)
    .collect()
    .await;

    let mut out = tracks;
    for (idx, cov, new_kv) in results {
        if let Some(c) = cov {
            out[idx].cover_url = Some(c);
        }
        if let Some(kv) = new_kv {
            new_entries.push(kv);
        }
    }

    if !new_entries.is_empty() {
        let mut guard = cache_mutex.lock().await;
        if guard.len() > 2000 {
            guard.clear();
        }
        for (k, v) in new_entries {
            guard.insert(k, v);
        }
        persist_cover_cache(&guard).await;
    }

    out
}

pub async fn search_albums(query: &str) -> Result<Vec<AlbumSummary>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!(
        "https://api.deezer.com/search/album?q={}&limit=8",
        urlencoding::encode(q)
    );
    let client = shared_http_client();
    let resp = client.get(&url).timeout(Duration::from_secs(5)).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let albums = body
        .get("data")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(|x| x.as_u64())?.to_string();
                    let title = item.get("title").and_then(|x| x.as_str())?.trim().to_string();
                    let cover_url = item
                        .get("cover_big")
                        .or_else(|| item.get("cover_medium"))
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string());
                    let record_type = item
                        .get("record_type")
                        .and_then(|x| x.as_str())
                        .unwrap_or("album")
                        .to_string();
                    let artist_name = item
                        .pointer("/artist/name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    Some(AlbumSummary {
                        id,
                        title,
                        cover_url,
                        release_date: artist_name.to_string(),
                        record_type,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(albums)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigratedPlaylist {
    pub id: String,
    pub name: String,
    pub source_label: String,
    pub cover_url: Option<String>,
    pub tracks: Vec<TrackInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtistSummary {
    pub id: String,
    pub name: String,
    pub picture_small: Option<String>,
    pub picture_xl: Option<String>,
    pub nb_fan: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlbumSummary {
    pub id: String,
    pub title: String,
    pub cover_url: Option<String>,
    pub release_date: String,
    pub record_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtistProfile {
    pub artist: ArtistSummary,
    pub banner_url: Option<String>,
    pub top_tracks: Vec<TrackInfo>,
    pub all_tracks: Vec<TrackInfo>,
    pub albums: Vec<AlbumSummary>,
    #[serde(default)]
    pub unverified_albums: Vec<AlbumSummary>,
    pub collaborations: Vec<TrackInfo>,
}

fn ytdlp_lock() -> &'static Mutex<()> {
    YTDLP_LOCK.get_or_init(|| Mutex::new(()))
}

fn stream_cache() -> &'static Mutex<HashMap<String, (String, Instant)>> {
    STREAM_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn trending_cache() -> &'static Mutex<Option<(Vec<TrackInfo>, Instant)>> {
    TRENDING_CACHE.get_or_init(|| Mutex::new(None))
}

fn gif_cache() -> &'static Mutex<HashMap<String, (Option<String>, Instant)>> {
    GIF_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

static YTDLP_ONEDIR_UPGRADING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn ytdlp_exe_path() -> PathBuf {
    let dir = config::app_data_dir().join("tools");
    let _ = std::fs::create_dir_all(&dir);
    let onedir_exe = dir.join("yt-dlp_dir").join("yt-dlp.exe");
    if onedir_exe.exists() {
        return onedir_exe;
    }
    // Background one-time upgrade to unpacked yt-dlp_win.zip (eliminates 40MB %TEMP% disk unpack on every song)
    if !YTDLP_ONEDIR_UPGRADING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let target_dir = dir.join("yt-dlp_dir");
        tokio::spawn(async move {
            let zip_path = std::env::temp_dir().join("teltify_ytdlp_onedir.zip");
            if let Ok(resp) = shared_http_client()
                .get("https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_win.zip")
                .timeout(Duration::from_secs(120))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        if tokio::fs::write(&zip_path, &bytes).await.is_ok() {
                            let _ = std::fs::create_dir_all(&target_dir);
                            let mut ps = Command::new("powershell.exe");
                            ps.args([
                                "-NoProfile",
                                "-NonInteractive",
                                "-Command",
                                &format!(
                                    "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                                    zip_path.display(),
                                    target_dir.display()
                                ),
                            ])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                            #[cfg(windows)]
                            ps.creation_flags(CREATE_NO_WINDOW);
                            let _ = ps.status().await;
                            let _ = tokio::fs::remove_file(&zip_path).await;
                        }
                    }
                }
            }
        });
    }
    dir.join("yt-dlp.exe")
}

fn normalize_text(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn score_track(track: &TrackInfo, query: &str) -> i32 {
    let q = normalize_text(query);
    if q.is_empty() {
        return 0;
    }
    let t = normalize_text(&track.title);
    let a = normalize_text(&track.artist);
    let combined = format!("{} {}", t, a);
    let q_compact: String = q.chars().filter(|c| !c.is_whitespace()).collect();
    let t_compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();

    let mut score: i32 = 0;

    if t == q || (!q_compact.is_empty() && t_compact == q_compact) {
        score += 140;
    } else if t.starts_with(&q) || (!q_compact.is_empty() && t_compact.starts_with(&q_compact)) {
        score += 90;
    } else if t.contains(&q) || (!q_compact.is_empty() && t_compact.contains(&q_compact)) {
        score += 65;
    }

    if combined == q || format!("{} {}", a, t) == q {
        score += 130;
    }

    let q_words: Vec<&str> = q.split_whitespace().collect();
    let matched_words = q_words.iter().filter(|w| combined.contains(*w)).count();
    if !q_words.is_empty() {
        if matched_words == q_words.len() {
            score += 75;
        } else {
            score += (matched_words as i32) * 14;
        }
    }

    // Prefer clean official catalog metadata (iTunes) over noisy YouTube uploads on ties
    if track.id.starts_with("itunes_") {
        score += 12;
    }

    // Penalize covers, karaoke, live, remixes unless explicitly requested
    let noisy_terms = [
        "karaoke",
        "instrumental",
        "tribute",
        "cover",
        "nightcore",
        "8d audio",
        "slowed",
        "reverb",
        "sped up",
        "reaction",
        "lyrics video",
        "en vivo",
        "live",
        "guaratech",
        "tech",
        "remix",
    ];
    for term in noisy_terms {
        if !q.contains(term) && combined.contains(term) {
            score -= 65;
        }
    }

    score
}

pub async fn search_itunes(query: &str) -> Result<SearchResults, String> {
    let q: String = query.trim().chars().take(100).collect();
    if q.is_empty() {
        return Ok(SearchResults {
            tracks: Vec::new(),
            playlists: Vec::new(),
        });
    }

    let url = format!(
        "https://itunes.apple.com/search?term={}&media=music&entity=song&limit=15",
        urlencoding::encode(&q)
    );

    let client = Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Error buscando música: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Error buscando música ({})", resp.status()));
    }

    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let tracks = body
        .get("results")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = item.get("trackId").and_then(|v| v.as_u64())?;
                    let title = item
                        .get("trackName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if title.is_empty() {
                        return None;
                    }
                    let artist = item
                        .get("artistName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Desconocido")
                        .trim()
                        .to_string();
                    let album = item
                        .get("collectionName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let duration_ms = item
                        .get("trackTimeMillis")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let cover_url = item
                        .get("artworkUrl100")
                        .and_then(|v| v.as_str())
                        .map(|u| u.replace("100x100bb", "600x600bb"));
                    let explicit = item
                        .get("trackExplicitness")
                        .and_then(|v| v.as_str())
                        == Some("explicit");

                    let artists = crate::models::parse_artists_fallback(&artist, None);
                    Some(TrackInfo {
                        id: format!("itunes_{}", id),
                        uri: format!("free:track:{}", id),
                        title,
                        artist,
                        artists,
                        album,
                        duration_ms,
                        cover_url,
                        explicit,
                        source: "free_stream".to_string(),
                        local_path: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(SearchResults {
        tracks,
        playlists: Vec::new(),
    })
}

pub async fn search_youtube(query: &str) -> Result<Vec<TrackInfo>, String> {
    let q: String = query.trim().chars().take(100).collect();
    if q.is_empty() {
        return Ok(Vec::new());
    }

    #[cfg(target_os = "android")]
    {
        let _ = q;
        return Ok(Vec::new());
    }

    #[cfg(not(target_os = "android"))]
    {
    let exe = ensure_ytdlp().await?;
    let ytdlp_arg = format!("ytsearch8:{}", q);

    let mut cmd = Command::new(&exe);
    cmd.args([
        "--dump-single-json",
        "--flat-playlist",
        "--no-warnings",
        &ytdlp_arg,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd
        .output()
        .await
        .map_err(|e| format!("Error buscando en YouTube: {}", e))?;

    if !output.status.success() {
        return Ok(Vec::new());
    }

    let parsed: Value = match serde_json::from_slice(&output.stdout) {
        Ok(v) => v,
        Err(_) => return Ok(Vec::new()),
    };

    let tracks = parsed
        .get("entries")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| {
                    let vid_id = entry.get("id").and_then(|v| v.as_str())?.trim();
                    let raw_title = entry.get("title").and_then(|v| v.as_str())?.trim();
                    if vid_id.is_empty() || raw_title.is_empty() {
                        return None;
                    }
                    let uploader = entry
                        .get("uploader")
                        .or_else(|| entry.get("channel"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("YouTube Music")
                        .trim()
                        .to_string();

                    let (artist, title) = if let Some((a, t)) = raw_title.split_once(" - ") {
                        (a.trim().to_string(), t.trim().to_string())
                    } else {
                        (uploader, raw_title.to_string())
                    };

                    let duration_ms = entry
                        .get("duration")
                        .and_then(|v| v.as_f64())
                        .map(|s| (s * 1000.0) as u64)
                        .unwrap_or(0);

                    let cover_url = Some(format!(
                        "https://i.ytimg.com/vi/{}/hqdefault.jpg",
                        vid_id
                    ));

                    let artists = crate::models::parse_artists_fallback(&artist, None);
                    Some(TrackInfo {
                        id: format!("yt_{}", vid_id),
                        uri: format!("yt:video:{}", vid_id),
                        title,
                        artist,
                        artists,
                        album: String::new(),
                        duration_ms,
                        cover_url,
                        explicit: false,
                        source: "free_stream".to_string(),
                        local_path: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(tracks)
    }
}

pub async fn search_deezer_ranked(query: &str) -> Vec<(TrackInfo, i32)> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let url = format!(
        "https://api.deezer.com/search?q={}&order=RANKING&limit=15",
        urlencoding::encode(q)
    );
    let client = match Client::builder().timeout(Duration::from_secs(7)).build() {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let Ok(resp) = client.get(&url).send().await else {
        return Vec::new();
    };
    let Ok(body) = resp.json::<Value>().await else {
        return Vec::new();
    };
    body.get("data")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let tr = parse_deezer_track(item)?;
                    let rank = item.get("rank").and_then(|r| r.as_u64()).unwrap_or(0);
                    let pop_bonus = ((rank / 4_500).min(240)) as i32;
                    Some((tr, pop_bonus))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub async fn search_catalog(query: &str) -> Result<SearchResults, String> {
    let yt_fut = tokio::time::timeout(Duration::from_millis(450), search_youtube(query));
    let (dz_res, itunes_res, yt_res) = tokio::join!(
        search_deezer_ranked(query),
        search_itunes(query),
        yt_fut
    );
    let yt_res = match yt_res {
        Ok(res) => res,
        Err(_) => Ok(Vec::new()),
    };

    let mut scored: Vec<(TrackInfo, i32)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (tr, pop_bonus) in dz_res {
        let key = format!("{}|{}", normalize_text(&tr.title), normalize_text(&tr.artist));
        if seen.insert(key) {
            let s = score_track(&tr, query) + pop_bonus + 18;
            scored.push((tr, s));
        }
    }

    if let Ok(it) = itunes_res {
        for tr in it.tracks {
            let key = format!("{}|{}", normalize_text(&tr.title), normalize_text(&tr.artist));
            if seen.insert(key) {
                let s = score_track(&tr, query);
                scored.push((tr, s));
            }
        }
    }

    if let Ok(yt_tracks) = yt_res {
        for yt in yt_tracks {
            let key = format!("{}|{}", normalize_text(&yt.title), normalize_text(&yt.artist));
            if seen.insert(key) {
                let s = score_track(&yt, query) - 10;
                scored.push((yt, s));
            }
        }
    }

    scored.sort_by(|a, b| b.1.cmp(&a.1));
    let mut tracks: Vec<TrackInfo> = scored.into_iter().map(|(t, _)| t).collect();
    enrich_deezer_track_artists(&mut tracks, 10).await;

    Ok(SearchResults {
        tracks,
        playlists: Vec::new(),
    })
}

pub async fn get_apple_artist_image(artist_name: &str) -> Option<String> {
    let clean = artist_name.trim();
    if clean.is_empty() {
        return None;
    }
    let key = format!("apple_{}", clean.to_lowercase());
    {
        let guard = gif_cache().lock().await;
        if let Some((cached, ts)) = guard.get(&key) {
            if ts.elapsed() < Duration::from_secs(3600) {
                return cached.clone();
            }
        }
    }

    let client = Client::builder()
        .timeout(Duration::from_secs(7))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .build()
        .ok()?;

    let search_url = format!(
        "https://itunes.apple.com/search?term={}&entity=musicArtist&limit=1",
        urlencoding::encode(clean)
    );
    let mut found: Option<String> = None;
    if let Ok(resp) = client.get(&search_url).send().await {
        if let Ok(body) = resp.json::<Value>().await {
            if let Some(link) = body
                .pointer("/results/0/artistLinkUrl")
                .and_then(|v| v.as_str())
            {
                if let Ok(page) = client.get(link).send().await {
                    if let Ok(html) = page.text().await {
                        let marker = "<meta property=\"og:image\" content=\"";
                        if let Some(start) = html.find(marker) {
                            let rest = &html[start + marker.len()..];
                            if let Some(end) = rest.find('"') {
                                let img = rest[..end].trim();
                                // Only use real editorial artist images (not generic Apple Music logo)
                                if img.contains("mzstatic.com/image/thumb/AMCArtistImages")
                                    || img.contains("mzstatic.com/image/thumb/Music")
                                {
                                    found = Some(img.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut guard = gif_cache().lock().await;
    if guard.len() > 150 {
        guard.clear();
    }
    guard.insert(key, (found.clone(), Instant::now()));
    found
}

fn parse_deezer_track(item: &Value) -> Option<TrackInfo> {
    let id = item.get("id").and_then(|v| v.as_u64())?;
    let title = item
        .get("title")
        .or_else(|| item.get("title_short"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }

    let primary_id = item
        .pointer("/artist/id")
        .and_then(|v| v.as_u64())
        .map(|n| n.to_string());
    let primary_name = item
        .pointer("/artist/name")
        .and_then(|v| v.as_str())
        .unwrap_or("Desconocido")
        .trim()
        .to_string();

    let mut artists: Vec<crate::models::ArtistRef> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    if let Some(contribs) = item.get("contributors").and_then(|v| v.as_array()) {
        for c in contribs {
            let cname = c.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            if cname.is_empty() {
                continue;
            }
            let cid = c.get("id").and_then(|v| v.as_u64()).map(|n| n.to_string());
            if seen_names.insert(cname.to_lowercase()) {
                artists.push(crate::models::ArtistRef {
                    id: cid,
                    name: cname.to_string(),
                });
            }
        }
    }
    if artists.is_empty() {
        artists = crate::models::parse_artists_fallback(&primary_name, primary_id);
    }
    let artist = artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    let album = item
        .pointer("/album/title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let duration_ms = item
        .get("duration")
        .and_then(|v| v.as_u64())
        .map(|s| s * 1000)
        .unwrap_or(0);
    let cover_url = item
        .pointer("/album/cover_big")
        .or_else(|| item.pointer("/album/cover_xl"))
        .or_else(|| item.pointer("/album/cover_medium"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let explicit = item
        .get("explicit_lyrics")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Some(TrackInfo {
        id: format!("dz_{}", id),
        uri: format!("free:track:dz_{}", id),
        title,
        artist,
        artists,
        album,
        duration_ms,
        cover_url,
        explicit,
        source: "free_stream".to_string(),
        local_path: None,
    })
}

async fn enrich_deezer_track_artists(tracks: &mut [TrackInfo], max_count: usize) {
    static TRACK_ARTISTS_CACHE: std::sync::OnceLock<
        Mutex<HashMap<String, Vec<crate::models::ArtistRef>>>,
    > = std::sync::OnceLock::new();
    let cache = TRACK_ARTISTS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    let mut pending: Vec<(usize, String)> = Vec::new();
    {
        let guard = cache.lock().await;
        for (idx, tr) in tracks.iter_mut().enumerate() {
            if !tr.id.starts_with("dz_") {
                continue;
            }
            if tr.artists.len() > 1 {
                continue;
            }
            let dz_id = tr.id.trim_start_matches("dz_").to_string();
            if let Some(cached) = guard.get(&dz_id) {
                if !cached.is_empty() {
                    tr.artists = cached.clone();
                    tr.artist = tr
                        .artists
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                }
            } else if pending.len() < max_count {
                pending.push((idx, dz_id));
            }
        }
    }

    if pending.is_empty() {
        return;
    }

    let Ok(client) = Client::builder()
        .timeout(Duration::from_millis(950))
        .build()
    else {
        return;
    };

    let mut join_set = tokio::task::JoinSet::new();
    for (idx, dz_id) in pending {
        let c = client.clone();
        join_set.spawn(async move {
            let url = format!("https://api.deezer.com/track/{}", dz_id);
            let resp = c.get(&url).send().await.ok()?;
            let v = resp.json::<Value>().await.ok()?;
            let contribs = v.get("contributors").and_then(|x| x.as_array())?;
            let mut list = Vec::new();
            let mut seen = HashSet::new();
            for item in contribs {
                let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
                if name.is_empty() {
                    continue;
                }
                let id = item.get("id").and_then(|x| x.as_u64()).map(|n| n.to_string());
                if seen.insert(name.to_lowercase()) {
                    list.push(crate::models::ArtistRef {
                        id,
                        name: name.to_string(),
                    });
                }
            }
            if list.is_empty() {
                None
            } else {
                Some((idx, dz_id, list))
            }
        });
    }

    let mut to_cache: Vec<(String, Vec<crate::models::ArtistRef>)> = Vec::new();
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some((idx, dz_id, list))) = res {
            if let Some(tr) = tracks.get_mut(idx) {
                tr.artists = list.clone();
                tr.artist = tr
                    .artists
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
            }
            to_cache.push((dz_id, list));
        }
    }

    if !to_cache.is_empty() {
        let mut guard = cache.lock().await;
        if guard.len() > 400 {
            guard.clear();
        }
        for (dz_id, list) in to_cache {
            guard.insert(dz_id, list);
        }
    }
}

pub async fn search_artists(query: &str) -> Result<Vec<ArtistSummary>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!(
        "https://api.deezer.com/search/artist?q={}&limit=12",
        urlencoding::encode(q)
    );
    let client = shared_http_client();
    let resp = client.get(&url).timeout(Duration::from_secs(5)).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let mut artists: Vec<ArtistSummary> = body
        .get("data")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let id = a.get("id").and_then(|v| v.as_u64())?.to_string();
                    let name = a.get("name").and_then(|v| v.as_str())?.trim().to_string();
                    let picture_small = a
                        .get("picture_medium")
                        .or_else(|| a.get("picture"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let picture_xl = a
                        .get("picture_xl")
                        .or_else(|| a.get("picture_big"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let nb_fan = a.get("nb_fan").and_then(|v| v.as_u64()).unwrap_or(0);
                    Some(ArtistSummary {
                        id,
                        name,
                        picture_small,
                        picture_xl,
                        nb_fan,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let q_norm = normalize_text(q);
    let mut seen_ids = HashSet::new();
    artists.retain(|a| seen_ids.insert(a.id.clone()));
    artists.sort_by(|a, b| {
        let a_exact = normalize_text(&a.name) == q_norm;
        let b_exact = normalize_text(&b.name) == q_norm;
        b_exact.cmp(&a_exact).then_with(|| b.nb_fan.cmp(&a.nb_fan))
    });
    artists.truncate(8);

    Ok(artists)
}

async fn fetch_spotify_monthly_listeners(artist_name: &str) -> Option<u64> {
    static KWORB_CACHE: tokio::sync::OnceCell<HashMap<String, u64>> =
        tokio::sync::OnceCell::const_new();
    let map = KWORB_CACHE
        .get_or_init(|| async {
            let mut parsed = HashMap::new();
            let Ok(client) = reqwest::Client::builder()
                .timeout(Duration::from_millis(3500))
                .build()
            else {
                return parsed;
            };
            let Ok(resp) = client
                .get("https://kworb.net/spotify/listeners.html")
                .send()
                .await
            else {
                return parsed;
            };
            let Ok(html) = resp.text().await else {
                return parsed;
            };
            for line in html.lines() {
                if !line.contains("_songs.html\">") {
                    continue;
                }
                let Some(after_href) = line.split("_songs.html\">").nth(1) else {
                    continue;
                };
                let Some((name_raw, rest)) = after_href.split_once("</a></div></td><td>") else {
                    continue;
                };
                let Some((num_raw, _)) = rest.split_once("</td>") else {
                    continue;
                };
                let digits: String = num_raw.chars().filter(|c| c.is_ascii_digit()).collect();
                if let Ok(count) = digits.parse::<u64>() {
                    let key = normalize_text(name_raw);
                    if !key.is_empty() && count > 0 {
                        parsed.entry(key).or_insert(count);
                    }
                }
            }
            parsed
        })
        .await;
    map.get(&normalize_text(artist_name)).copied()
}

pub async fn get_artist_profile(
    artist_id: Option<String>,
    artist_name: String,
) -> Result<ArtistProfile, String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

    let artist = if let Some(id) = artist_id.filter(|s| !s.trim().is_empty()) {
        let url = format!("https://api.deezer.com/artist/{}", id.trim());
        let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
        let a: Value = resp.json().await.map_err(|e| e.to_string())?;
        ArtistSummary {
            id: a.get("id").and_then(|v| v.as_u64()).map(|n| n.to_string()).unwrap_or(id),
            name: a.get("name").and_then(|v| v.as_str()).unwrap_or(&artist_name).to_string(),
            picture_small: a
                .get("picture_medium")
                .or_else(|| a.get("picture"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            picture_xl: a
                .get("picture_xl")
                .or_else(|| a.get("picture_big"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            nb_fan: a.get("nb_fan").and_then(|v| v.as_u64()).unwrap_or(0),
        }
    } else {
        search_artists(&artist_name)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| format!("No se encontró el perfil de '{}'", artist_name))?
    };

    let top_url = format!("https://api.deezer.com/artist/{}/top?limit=25", artist.id);
    let albums_url = format!("https://api.deezer.com/artist/{}/albums?limit=100", artist.id);
    let all_url = format!(
        "https://api.deezer.com/search?q=artist:\"{}\"&limit=50",
        urlencoding::encode(&artist.name)
    );
    let collab_url = format!(
        "https://api.deezer.com/search?q=\"{}\"&limit=45",
        urlencoding::encode(&artist.name)
    );

    let itunes_albums_url = format!(
        "https://itunes.apple.com/search?term={}&entity=album&limit=50",
        urlencoding::encode(&artist.name)
    );
    let (top_resp, albums_resp, all_resp, collab_resp, apple_img, itunes_alb_resp, sp_listeners) = tokio::join!(
        client.get(&top_url).send(),
        client.get(&albums_url).send(),
        client.get(&all_url).send(),
        client.get(&collab_url).send(),
        get_apple_artist_image(&artist.name),
        client.get(&itunes_albums_url).timeout(Duration::from_millis(2800)).send(),
        fetch_spotify_monthly_listeners(&artist.name)
    );

    let mut itunes_by_artist: HashMap<u64, Vec<(String, Option<i32>)>> = HashMap::new();
    let artist_norm_target = normalize_text(&artist.name);
    let mut itunes_ref_failed = false;
    match itunes_alb_resp {
        Ok(r) if r.status().is_success() => {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(arr) = v.get("results").and_then(|d| d.as_array()) {
                    for item in arr {
                        let i_art = item.get("artistName").and_then(|x| x.as_str()).unwrap_or("");
                        let i_aid = item.get("artistId").and_then(|x| x.as_u64()).unwrap_or(0);
                        if i_aid > 0 && normalize_text(i_art) == artist_norm_target {
                            if let Some(cname) = item.get("collectionName").and_then(|x| x.as_str()) {
                                let base = cname.split('(').next().unwrap_or(cname).split('[').next().unwrap_or(cname);
                                let k = normalize_text(base);
                                let yr = item
                                    .get("releaseDate")
                                    .and_then(|x| x.as_str())
                                    .and_then(|s| s.get(0..4))
                                    .and_then(|y| y.parse::<i32>().ok());
                                if !k.is_empty() {
                                    itunes_by_artist.entry(i_aid).or_default().push((k, yr));
                                }
                            }
                        }
                    }
                }
            } else {
                itunes_ref_failed = true;
            }
        }
        _ => {
            itunes_ref_failed = true;
        }
    }

    let mut artist = artist;
    if let Some(sp_count) = sp_listeners {
        if sp_count > artist.nb_fan {
            artist.nb_fan = sp_count;
        }
    }
    let banner_url = apple_img.clone();
    if let Some(ref apple_pic) = apple_img {
        artist.picture_small = Some(apple_pic.clone());
        artist.picture_xl = Some(apple_pic.clone());
    }

    let mut top_tracks: Vec<TrackInfo> = Vec::new();
    if let Ok(r) = top_resp {
        if let Ok(v) = r.json::<Value>().await {
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                let mut ranked_items: Vec<(u64, TrackInfo)> = Vec::new();
                let mut seen_top_titles: HashSet<String> = HashSet::new();
                for item in arr {
                    // Homonym Filter: require exact canonical artist ID match
                    let item_artist_id = item
                        .pointer("/artist/id")
                        .and_then(|x| x.as_u64())
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    let has_contrib = item
                        .get("contributors")
                        .and_then(|c| c.as_array())
                        .map(|cs| {
                            cs.iter().any(|c| {
                                c.get("id")
                                    .and_then(|x| x.as_u64())
                                    .map(|n| n.to_string())
                                    .as_deref()
                                    == Some(artist.id.as_str())
                            })
                        })
                        .unwrap_or(false);
                    if !item_artist_id.is_empty() && item_artist_id != artist.id && !has_contrib {
                        continue;
                    }
                    let Some(tr) = parse_deezer_track(item) else {
                        continue;
                    };
                    if is_derived_version_rejected(&tr.title, &tr.title) {
                        continue;
                    }
                    let base = tr
                        .title
                        .split('(')
                        .next()
                        .unwrap_or(&tr.title)
                        .split('[')
                        .next()
                        .unwrap_or(&tr.title);
                    let norm_base = normalize_text(base);
                    if norm_base.is_empty() || !seen_top_titles.insert(norm_base) {
                        continue;
                    }
                    let rank = item.get("rank").and_then(|x| x.as_u64()).unwrap_or(0);
                    ranked_items.push((rank, tr));
                }
                ranked_items.sort_by(|a, b| b.0.cmp(&a.0));
                top_tracks = ranked_items.into_iter().map(|(_, t)| t).collect();
            }
        }
    }

    let known_top_albums: HashSet<String> = top_tracks
        .iter()
        .filter_map(|t| {
            let base = t.album.split('(').next().unwrap_or(&t.album).split('[').next().unwrap_or(&t.album);
            let k = normalize_text(base);
            if k.is_empty() { None } else { Some(k) }
        })
        .collect();

    let mut itunes_verified_map: HashMap<String, Option<i32>> = HashMap::new();
    let mut canonical_itunes_found = false;
    if !itunes_by_artist.is_empty() {
        let best_aid = itunes_by_artist
            .iter()
            .max_by_key(|(_, titles)| {
                let overlap = titles.iter().filter(|(t, _)| known_top_albums.contains(t)).count();
                (overlap, titles.len())
            })
            .map(|(aid, _)| *aid);
        if let Some(aid) = best_aid {
            if let Some(titles) = itunes_by_artist.remove(&aid) {
                canonical_itunes_found = true;
                for (t, yr) in titles {
                    itunes_verified_map.entry(t).or_insert(yr);
                }
            }
            // Fetch full canonical artist discography from iTunes lookup by exact artistId
            let lookup_url = format!(
                "https://itunes.apple.com/lookup?id={}&entity=album&limit=50",
                aid
            );
            if let Ok(Ok(lr)) = tokio::time::timeout(
                Duration::from_millis(2200),
                client.get(&lookup_url).send(),
            )
            .await
            {
                if let Ok(lv) = lr.json::<Value>().await {
                    if let Some(larr) = lv.get("results").and_then(|d| d.as_array()) {
                        for item in larr {
                            if let Some(cname) = item.get("collectionName").and_then(|x| x.as_str()) {
                                let base = cname.split('(').next().unwrap_or(cname).split('[').next().unwrap_or(cname);
                                let k = normalize_text(base);
                                let yr = item
                                    .get("releaseDate")
                                    .and_then(|x| x.as_str())
                                    .and_then(|s| s.get(0..4))
                                    .and_then(|y| y.parse::<i32>().ok());
                                if !k.is_empty() {
                                    itunes_verified_map.entry(k).or_insert(yr);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut albums = Vec::new();
    let mut unverified_albums = Vec::new();
    let mut seen_albums: HashSet<String> = HashSet::new();
    let mut raw_album_items: Vec<Value> = Vec::new();
    if let Ok(r) = albums_resp {
        if let Ok(v) = r.json::<Value>().await {
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                raw_album_items.extend(arr.iter().cloned());
            }
            if let Some(mut next_url) = v.get("next").and_then(|x| x.as_str()).map(|s| s.to_string()) {
                for _ in 0..2 {
                    if let Ok(Ok(nr)) = tokio::time::timeout(Duration::from_millis(2000), client.get(&next_url).send()).await {
                        if let Ok(nv) = nr.json::<Value>().await {
                            if let Some(narr) = nv.get("data").and_then(|d| d.as_array()) {
                                raw_album_items.extend(narr.iter().cloned());
                            }
                            if let Some(n) = nv.get("next").and_then(|x| x.as_str()) {
                                next_url = n.to_string();
                            } else {
                                break;
                            }
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
        }
    }

    let raw_count = raw_album_items.len();
    for item in raw_album_items {
        let Some(id) = item.get("id").and_then(|x| x.as_u64()) else {
            continue;
        };
        let title = item
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let base_title = title.split('(').next().unwrap_or(&title).split('[').next().unwrap_or(&title);
        let norm_title = normalize_text(base_title);
        let release_date = item
            .get("release_date")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let year = release_date.get(0..4).unwrap_or("");
        let year_num = year.parse::<i32>().ok();
        let record_type = item
            .get("record_type")
            .and_then(|x| x.as_str())
            .unwrap_or("album")
            .to_string();
        let dedup_key = format!("{}::{}", norm_title, year);
        if title.is_empty() || !seen_albums.insert(dedup_key) {
            eprintln!(
                "[ARTIST_DISC_DEBUG] artistName='{}' canonicalArtistId='{}' rawCountFromProvider={} title='{}' type='{}' year='{}' decision='duplicate_removed'",
                artist.name, artist.id, raw_count, title, record_type, year
            );
            continue;
        }
        let fans = item.get("fans").and_then(|x| x.as_u64()).unwrap_or(0);
        let mut credited_ids: Vec<String> = Vec::new();
        if let Some(aid) = item.pointer("/artist/id").and_then(|x| x.as_u64()) {
            credited_ids.push(aid.to_string());
        }
        if let Some(contribs) = item.get("contributors").and_then(|c| c.as_array()) {
            for c in contribs {
                if let Some(cid) = c.get("id").and_then(|x| x.as_u64()) {
                    let s = cid.to_string();
                    if !credited_ids.contains(&s) {
                        credited_ids.push(s);
                    }
                }
            }
        }
        let itunes_match = itunes_verified_map.get(&norm_title).map(|opt_y| {
            match (opt_y, year_num) {
                (Some(iy), Some(dy)) => (iy - dy).abs() <= 1,
                _ => true,
            }
        }).unwrap_or(false);
        let in_top_tracks = known_top_albums.contains(&norm_title);
        let is_major_release = record_type == "album" || record_type == "ep";
        let is_self_titled_spam = norm_title == artist_norm_target && fans < 200;

        let cover_url = item
            .get("cover_big")
            .or_else(|| item.get("cover_xl"))
            .or_else(|| item.get("cover_medium"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        let summary = AlbumSummary {
            id: id.to_string(),
            title: title.clone(),
            cover_url,
            release_date: release_date.clone(),
            record_type: record_type.clone(),
        };

        let ref_match = if itunes_match {
            "matched"
        } else if itunes_ref_failed {
            "timeout"
        } else {
            "not_found"
        };

        if itunes_match || in_top_tracks {
            eprintln!(
                "[ARTIST_DISC_DEBUG] artistName='{}' canonicalArtistId='{}' rawCountFromProvider={} title='{}' type='{}' year='{}' creditedArtistIds={:?} refMatch='{}' decision='shown_verified'",
                artist.name, artist.id, raw_count, title, record_type, year, credited_ids, ref_match
            );
            albums.push(summary);
        } else if !is_self_titled_spam && (itunes_ref_failed || (is_major_release && fans >= 100) || (!canonical_itunes_found && fans >= 40)) {
            eprintln!(
                "[ARTIST_DISC_DEBUG] artistName='{}' canonicalArtistId='{}' rawCountFromProvider={} title='{}' type='{}' year='{}' creditedArtistIds={:?} refMatch='{}' decision='shown_corroborated' fans={}",
                artist.name, artist.id, raw_count, title, record_type, year, credited_ids, ref_match, fans
            );
            albums.push(summary);
        } else {
            eprintln!(
                "[ARTIST_DISC_DEBUG] artistName='{}' canonicalArtistId='{}' rawCountFromProvider={} title='{}' type='{}' year='{}' creditedArtistIds={:?} refMatch='{}' decision='hidden_unverified' reason='low_fans_or_unverified' fans={}",
                artist.name, artist.id, raw_count, title, record_type, year, credited_ids, ref_match, fans
            );
            unverified_albums.push(summary);
        }
    }

    let mut all_tracks = Vec::new();
    let mut seen_all: HashSet<String> = HashSet::new();
    for tr in &top_tracks {
        if seen_all.insert(normalize_text(&tr.title)) {
            all_tracks.push(tr.clone());
        }
    }
    if let Ok(r) = all_resp {
        if let Ok(v) = r.json::<Value>().await {
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                for item in arr {
                    let main_artist_id = item
                        .pointer("/artist/id")
                        .and_then(|x| x.as_u64())
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    if main_artist_id != artist.id {
                        continue;
                    }
                    if let Some(tr) = parse_deezer_track(item) {
                        let k = normalize_text(&tr.title);
                        if seen_all.insert(k) {
                            all_tracks.push(tr);
                        }
                    }
                }
            }
        }
    }

    // Fetch tracks from the artist's top 8 albums concurrently so "Todas sus canciones" is complete
    let album_jobs: Vec<(String, String, Option<String>)> = albums
        .iter()
        .take(8)
        .map(|a| (a.id.clone(), a.title.clone(), a.cover_url.clone()))
        .collect();
    let album_track_lists: Vec<Vec<TrackInfo>> = stream::iter(album_jobs)
        .map(|(aid, atitle, acover)| async move {
            get_album_tracks(&aid, &atitle, acover).await.unwrap_or_default()
        })
        .buffer_unordered(8)
        .collect()
        .await;
    for list in album_track_lists {
        for tr in list {
            let k = normalize_text(&tr.title);
            if seen_all.insert(k) {
                all_tracks.push(tr);
            }
        }
    }

    let artist_lower = normalize_text(&artist.name);
    let mut collaborations = Vec::new();
    let mut seen_collab: HashSet<String> = HashSet::new();
    if let Ok(r) = collab_resp {
        if let Ok(v) = r.json::<Value>().await {
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                for item in arr {
                    let main_artist_id = item
                        .pointer("/artist/id")
                        .and_then(|x| x.as_u64())
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    if main_artist_id == artist.id {
                        continue;
                    }
                    if let Some(tr) = parse_deezer_track(item) {
                        let title_norm = normalize_text(&tr.title);
                        let is_feat = title_norm.contains(&format!("feat {}", artist_lower))
                            || title_norm.contains(&format!("ft {}", artist_lower))
                            || title_norm.contains(&format!("with {}", artist_lower))
                            || title_norm.contains(&format!("con {}", artist_lower));
                        if is_feat && seen_collab.insert(title_norm) {
                            collaborations.push(tr);
                        }
                    }
                }
            }
        }
    }

    enrich_deezer_track_artists(&mut top_tracks, 10).await;
    enrich_deezer_track_artists(&mut collaborations, 8).await;

    Ok(ArtistProfile {
        artist,
        banner_url,
        top_tracks,
        all_tracks,
        albums,
        unverified_albums,
        collaborations,
    })
}

pub async fn get_album_tracks(
    album_id: &str,
    album_title: &str,
    cover_url: Option<String>,
) -> Result<Vec<TrackInfo>, String> {
    let url = format!("https://api.deezer.com/album/{}/tracks?limit=50", album_id.trim());
    let client = shared_http_client();
    let resp = client.get(&url).timeout(Duration::from_secs(5)).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("No se pudo cargar el álbum ({})", resp.status()));
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let tracks = body
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let mut tr = parse_deezer_track(item)?;
                    if tr.album.is_empty() {
                        tr.album = album_title.to_string();
                    }
                    if tr.cover_url.is_none() {
                        tr.cover_url = cover_url.clone();
                    }
                    Some(tr)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(tracks)
}

async fn fetch_spotify_guest_bearer(client: &Client, playlist_id: &str) -> Option<String> {
    // 1. Extraer accessToken de la sesión embebida en la página pública de Spotify Web
    let page_url = format!("https://open.spotify.com/playlist/{}", playlist_id);
    if let Ok(resp) = client
        .get(&page_url)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .send()
        .await
    {
        if let Ok(html) = resp.text().await {
            for marker in [
                "<script id=\"session\" data-testid=\"session\" type=\"application/json\">",
                "<script id=\"session\" type=\"application/json\">",
            ] {
                if let Some(s) = html.find(marker) {
                    let rest = &html[s + marker.len()..];
                    if let Some(e) = rest.find("</script>") {
                        if let Ok(val) = serde_json::from_str::<Value>(&rest[..e]) {
                            if let Some(tok) = val.get("accessToken").and_then(|v| v.as_str()) {
                                if !tok.trim().is_empty() {
                                    return Some(tok.trim().to_string());
                                }
                            }
                        }
                    }
                }
            }
            if let Some(pos) = html.find("\"accessToken\":\"") {
                let rest = &html[pos + "\"accessToken\":\"".len()..];
                if let Some(end) = rest.find('"') {
                    let tok = rest[..end].trim();
                    if tok.len() > 24 {
                        return Some(tok.to_string());
                    }
                }
            }
        }
    }

    // 2. Fallback a endpoint clásico de web_player
    if let Ok(tok_resp) = client
        .get("https://open.spotify.com/get_access_token?reason=transport&productType=web_player")
        .send()
        .await
    {
        if let Ok(tok_json) = tok_resp.json::<Value>().await {
            if let Some(bearer) = tok_json.get("accessToken").and_then(|v| v.as_str()) {
                if !bearer.trim().is_empty() {
                    return Some(bearer.trim().to_string());
                }
            }
        }
    }
    None
}

pub async fn migrate_library(source_input: &str) -> Result<MigratedPlaylist, String> {
    migrate_library_with_progress(source_input, |_, _| {}).await
}

pub async fn migrate_library_with_progress<F>(
    source_input: &str,
    mut on_progress: F,
) -> Result<MigratedPlaylist, String>
where
    F: FnMut(usize, usize),
{
    let raw = source_input.trim();
    if raw.is_empty() {
        return Err("Pega un enlace de Spotify / YouTube o una lista de canciones.".to_string());
    }

    // 1. Spotify Playlist / Album URL via public embed JSON + unlimited Web API pagination (0% 100-song cap!)
    if raw.contains("open.spotify.com/playlist/") || raw.contains("open.spotify.com/album/") {
        let is_album = raw.contains("/album/");
        let kind = if is_album { "album" } else { "playlist" };
        let id_part = raw
            .split(&format!("/{}/", kind))
            .nth(1)
            .unwrap_or("")
            .split(&['?', '/', '#'][..])
            .next()
            .unwrap_or("")
            .trim();
        if id_part.is_empty() {
            return Err("Enlace de Spotify no válido.".to_string());
        }

        let embed_url = format!("https://open.spotify.com/embed/{}/{}", kind, id_part);
        let client = Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .map_err(|e| e.to_string())?;

        let html = client
            .get(&embed_url)
            .send()
            .await
            .map_err(|e| format!("No se pudo leer la playlist de Spotify: {}", e))?
            .text()
            .await
            .map_err(|e| e.to_string())?;

        let marker = "<script id=\"__NEXT_DATA__\" type=\"application/json\">";
        let start = html
            .find(marker)
            .ok_or_else(|| "No se pudo extraer la lista pública de Spotify.".to_string())?
            + marker.len();
        let end = html[start..]
            .find("</script>")
            .ok_or_else(|| "Formato inesperado de Spotify.".to_string())?;
        let json: Value = serde_json::from_str(&html[start..start + end])
            .map_err(|_| "Error leyendo datos de Spotify.".to_string())?;

        let entity = json
            .pointer("/props/pageProps/state/data/entity")
            .ok_or_else(|| "La playlist es privada o no está disponible.".to_string())?;

        let name = entity
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Playlist de Spotify")
            .to_string();

        let mut cover_url = entity
            .pointer("/visualIdentity/image/0/url")
            .or_else(|| entity.pointer("/coverArt/sources/0/url"))
            .or_else(|| entity.pointer("/images/0/url"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        if cover_url.is_none() {
            let og_marker = "<meta property=\"og:image\" content=\"";
            if let Some(s) = html.find(og_marker) {
                let rest = &html[s + og_marker.len()..];
                if let Some(e) = rest.find('"') {
                    let candidate = rest[..e].trim();
                    if candidate.starts_with("http") {
                        cover_url = Some(candidate.to_string());
                    }
                }
            }
        }

        let mut tracks = Vec::new();
        if let Some(arr) = entity.get("trackList").and_then(|v| v.as_array()) {
            for (idx, item) in arr.iter().enumerate() {
                let title = item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if title.is_empty() {
                    continue;
                }
                let artist = item
                    .get("subtitle")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Desconocido")
                    .trim()
                    .to_string();
                let uri = item
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let duration_ms = item
                    .get("duration")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);

                let artists = crate::models::parse_artists_fallback(&artist, None);
                tracks.push(TrackInfo {
                    id: format!("mig_sp_{}_{}", id_part, idx),
                    uri: if uri.is_empty() {
                        format!("free:track:sp_{}_{}", id_part, idx)
                    } else {
                        uri
                    },
                    title,
                    artist,
                    artists,
                    album: name.clone(),
                    duration_ms,
                    cover_url: cover_url.clone(),
                    explicit: item.get("isExplicit").and_then(|v| v.as_bool()).unwrap_or(false),
                    source: "free_stream".to_string(),
                    local_path: None,
                });
            }
        }

        if tracks.is_empty() {
            return Err("No se encontraron canciones en esa playlist de Spotify.".to_string());
        }
        on_progress(tracks.len(), tracks.len());

        // Spotify embed __NEXT_DATA__ caps trackList at 100 tracks.
        // Paginate ALL remaining pages without any page limit using Web Player session token.
        if kind == "playlist" && tracks.len() >= 100 {
            if let Some(bearer) = fetch_spotify_guest_bearer(&client, id_part).await {
                let mut offset = tracks.len();
                let mut total_expected = tracks.len();
                loop {
                    let api_url = format!(
                        "https://api.spotify.com/v1/playlists/{}/tracks?offset={}&limit=100",
                        urlencoding::encode(id_part),
                        offset
                    );
                    let Ok(page_resp) = client.get(&api_url).bearer_auth(&bearer).send().await else {
                        break;
                    };
                    if page_resp.status().as_u16() == 429 {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                    if !page_resp.status().is_success() {
                        break;
                    }
                    let Ok(page_json) = page_resp.json::<Value>().await else {
                        break;
                    };
                    if let Some(tot) = page_json.get("total").and_then(|v| v.as_u64()) {
                        total_expected = tot as usize;
                    }
                    let Some(items) = page_json.get("items").and_then(|v| v.as_array()) else {
                        break;
                    };
                    if items.is_empty() {
                        break;
                    }
                    for (p_idx, entry) in items.iter().enumerate() {
                        let Some(tr) = entry.get("track").or_else(|| entry.get("item")) else {
                            continue;
                        };
                        let title = tr
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if title.is_empty() {
                            continue;
                        }
                        let artist = tr
                            .get("artists")
                            .and_then(|a| a.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "Desconocido".to_string());
                        let tr_id = tr.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let tr_uri = tr.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                        let tr_cover = tr
                            .pointer("/album/images/0/url")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .or_else(|| cover_url.clone());
                        let tr_album = tr
                            .pointer("/album/name")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&name)
                            .to_string();
                        let duration_ms = tr.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
                        let explicit = tr.get("explicit").and_then(|v| v.as_bool()).unwrap_or(false);
                        let artists = crate::models::parse_artists_fallback(&artist, None);
                        tracks.push(TrackInfo {
                            id: if tr_id.is_empty() {
                                format!("mig_sp_{}_{}", id_part, offset + p_idx)
                            } else {
                                tr_id.to_string()
                            },
                            uri: if tr_uri.is_empty() {
                                format!("free:track:sp_{}_{}", id_part, offset + p_idx)
                            } else {
                                tr_uri.to_string()
                            },
                            title,
                            artist,
                            artists,
                            album: tr_album,
                            duration_ms,
                            cover_url: tr_cover,
                            explicit,
                            source: "free_stream".to_string(),
                            local_path: None,
                        });
                    }
                    on_progress(tracks.len(), total_expected.max(tracks.len()));
                    if page_json.get("next").and_then(|v| v.as_str()).is_none() {
                        break;
                    }
                    offset += items.len();
                }
            }
        }

        // Enriquecer portadas solo en el primer bloque visible para guardar en lote instantáneo sin bloquear 500+ pistas
        if tracks.len() <= 45 {
            tracks = enrich_tracks_covers(tracks).await;
        } else {
            let head = enrich_tracks_covers(tracks[..24].to_vec()).await;
            for (i, t) in head.into_iter().enumerate() {
                tracks[i] = t;
            }
        }
        if cover_url.is_none() {
            cover_url = tracks.iter().find_map(|t| t.cover_url.clone());
        }
        on_progress(tracks.len(), tracks.len());

        return Ok(MigratedPlaylist {
            id: format!("mig_sp_{}", id_part),
            name,
            source_label: "Spotify".to_string(),
            cover_url,
            tracks,
        });
    }

    // 2. YouTube / YouTube Music playlist URL via yt-dlp (--yes-playlist full pagination)
    if raw.starts_with("http://") || raw.starts_with("https://") {
        #[cfg(target_os = "android")]
        return Err("Importación directa de enlaces YouTube solo en PC".to_string());
        #[cfg(not(target_os = "android"))]
        {
        let exe = ensure_ytdlp().await?;
        let mut cmd = Command::new(&exe);
        cmd.args([
            "--flat-playlist",
            "--yes-playlist",
            "--dump-single-json",
            "--no-warnings",
            raw,
        ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let output = cmd
            .output()
            .await
            .map_err(|e| format!("Error importando enlace: {}", e))?;

        if output.status.success() {
            if let Ok(parsed) = serde_json::from_slice::<Value>(&output.stdout) {
                let name = parsed
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Playlist importada")
                    .to_string();

                let tracks: Vec<TrackInfo> = parsed
                    .get("entries")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|entry| {
                                let vid_id = entry.get("id").and_then(|v| v.as_str())?.trim();
                                let raw_title = entry.get("title").and_then(|v| v.as_str())?.trim();
                                if vid_id.is_empty() || raw_title.is_empty() {
                                    return None;
                                }
                                let uploader = entry
                                    .get("uploader")
                                    .or_else(|| entry.get("channel"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("YouTube Music")
                                    .trim()
                                    .to_string();
                                let (artist, title) =
                                    if let Some((a, t)) = raw_title.split_once(" - ") {
                                        (a.trim().to_string(), t.trim().to_string())
                                    } else {
                                        (uploader, raw_title.to_string())
                                    };
                                let duration_ms = entry
                                    .get("duration")
                                    .and_then(|v| v.as_f64())
                                    .map(|s| (s * 1000.0) as u64)
                                    .unwrap_or(0);
                                let artists = crate::models::parse_artists_fallback(&artist, None);
                                Some(TrackInfo {
                                    id: format!("yt_{}", vid_id),
                                    uri: format!("yt:video:{}", vid_id),
                                    title,
                                    artist,
                                    artists,
                                    album: name.clone(),
                                    duration_ms,
                                    cover_url: Some(format!(
                                        "https://i.ytimg.com/vi/{}/hqdefault.jpg",
                                        vid_id
                                    )),
                                    explicit: false,
                                    source: "free_stream".to_string(),
                                    local_path: None,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                if !tracks.is_empty() {
                    on_progress(tracks.len(), tracks.len());
                    let cover_url = tracks.first().and_then(|t| t.cover_url.clone());
                    return Ok(MigratedPlaylist {
                        id: format!(
                            "mig_yt_{}",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis()
                        ),
                        name,
                        source_label: "YouTube / Web".to_string(),
                        cover_url,
                        tracks,
                    });
                }
            }
        }
        return Err("No se pudo importar esa URL. Prueba con una playlist pública de Spotify, YouTube o pega una lista de canciones.".to_string());
        }
    }

    // 3. Plain text / M3U / CSV list ("Artist - Title" per line)
    let mut tracks = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (artist, title) = if let Some((a, t)) = trimmed.split_once(" - ") {
            (a.trim().to_string(), t.trim().to_string())
        } else if let Some((a, t)) = trimmed.split_once(',') {
            (a.trim().to_string(), t.trim().to_string())
        } else {
            ("Importado".to_string(), trimmed.to_string())
        };
        if title.is_empty() {
            continue;
        }
        let artists = crate::models::parse_artists_fallback(&artist, None);
        tracks.push(TrackInfo {
            id: format!("mig_txt_{}_{}", idx, title.len()),
            uri: format!("free:track:txt_{}", idx),
            title,
            artist,
            artists,
            album: "Biblioteca Migrada".to_string(),
            duration_ms: 0,
            cover_url: None,
            explicit: false,
            source: "free_stream".to_string(),
            local_path: None,
        });
    }

    if tracks.is_empty() {
        return Err("No se detectaron canciones válidas en el texto.".to_string());
    }

    let tracks = enrich_tracks_covers(tracks).await;
    let cover_url = tracks.iter().find_map(|t| t.cover_url.clone());

    Ok(MigratedPlaylist {
        id: format!(
            "mig_txt_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        ),
        name: format!("Importada ({} canciones)", tracks.len()),
        source_label: "Lista / Archivo".to_string(),
        cover_url,
        tracks,
    })
}

pub async fn fetch_trending_tracks() -> Vec<TrackInfo> {
    {
        let guard = trending_cache().lock().await;
        if let Some((items, ts)) = &*guard {
            if ts.elapsed() < Duration::from_secs(3600) && !items.is_empty() {
                return items.clone();
            }
        }
    }

    let client = match Client::builder().timeout(Duration::from_secs(8)).build() {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let mut items: Vec<TrackInfo> = Vec::new();
    if let Ok(resp) = client
        .get("https://rss.marketingtools.apple.com/api/v2/us/music/most-played/18/songs.json")
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(body) = resp.json::<Value>().await {
                if let Some(arr) = body.pointer("/feed/results").and_then(|v| v.as_array()) {
                    for entry in arr {
                        let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let title = entry.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                        let artist = entry
                            .get("artistName")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Desconocido")
                            .trim();
                        if id.is_empty() || title.is_empty() {
                            continue;
                        }
                        let cover_url = entry
                            .get("artworkUrl100")
                            .and_then(|v| v.as_str())
                            .map(|u| u.replace("100x100bb", "600x600bb"));
                        let explicit = entry
                            .get("contentAdvisoryRating")
                            .and_then(|v| v.as_str())
                            == Some("Explicit");

                        let artists = crate::models::parse_artists_fallback(artist, None);
                        items.push(TrackInfo {
                            id: format!("itunes_{}", id),
                            uri: format!("free:track:{}", id),
                            title: title.to_string(),
                            artist: artist.to_string(),
                            artists,
                            album: String::new(),
                            duration_ms: 0,
                            cover_url,
                            explicit,
                            source: "free_stream".to_string(),
                            local_path: None,
                        });
                    }
                }
            }
        }
    }

    if !items.is_empty() {
        let mut guard = trending_cache().lock().await;
        *guard = Some((items.clone(), Instant::now()));
    }

    items
}

async fn ensure_ytdlp() -> Result<PathBuf, String> {
    let exe = ytdlp_exe_path();
    if exe.exists() {
        return Ok(exe);
    }

    let _guard = ytdlp_lock().lock().await;
    if exe.exists() {
        return Ok(exe);
    }

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .get(YTDLP_WIN_URL)
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|e| format!("No se pudo descargar el motor de audio gratuito: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        eprintln!("[free_stream] yt-dlp download failed ({}): {}", status, err_body);
        return Err(format!("No se pudo descargar yt-dlp ({})", status));
    }

    let tmp = exe.with_extension("exe.part");
    let _ = tokio::fs::remove_file(&tmp).await;
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| format!("Error creando archivo del motor de audio: {}", e))?;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        use tokio::io::AsyncWriteExt;
        let bytes = chunk.map_err(|e| format!("Error leyendo stream de yt-dlp: {}", e))?;
        file.write_all(&bytes)
            .await
            .map_err(|e| format!("Error guardando motor de audio: {}", e))?;
    }
    {
        use tokio::io::AsyncWriteExt;
        file.flush()
            .await
            .map_err(|e| format!("Error finalizando motor de audio: {}", e))?;
    }
    drop(file);
    tokio::fs::rename(&tmp, &exe)
        .await
        .map_err(|e| format!("Error instalando motor de audio: {}", e))?;

    Ok(exe)
}

#[cfg(not(target_os = "android"))]
pub async fn warmup_ytdlp() {
    if let Ok(exe) = ensure_ytdlp().await {
        let mut cmd = Command::new(&exe);
        cmd.args(["--no-config", "--version"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let _ = cmd.status().await;
    }
}

fn strip_noise_brackets(input: &str) -> String {
    let noise_words = [
        "video oficial", "vídeo oficial", "official video", "official music video",
        "music video", "official audio", "audio oficial", "videoclip", "lyric video",
        "lyrics", "letra", "visualizer", "4k", "hd", "explicit", "hd video",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let chars: Vec<char> = input.chars().collect();
    while i < chars.len() {
        let ch = chars[i];
        if ch == '(' || ch == '[' {
            let close = if ch == '(' { ')' } else { ']' };
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close) {
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                let inner_low = inner.to_lowercase();
                if noise_words.iter().any(|nw| inner_low.contains(nw)) {
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn sanitize_track_query(artist: &str, title: &str) -> String {
    let mut t = strip_noise_brackets(title);
    for pat in ["(feat.", "[feat.", " feat. ", " ft. ", " FT. ", " FEAT. "] {
        if let Some(idx) = t.to_lowercase().find(&pat.to_lowercase()) {
            t = t[..idx].to_string();
        }
    }
    let clean_title = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let primary_artist = artist
        .split([',', ';'])
        .next()
        .unwrap_or(artist)
        .split(" feat.")
        .next()
        .unwrap_or(artist)
        .split(" ft.")
        .next()
        .unwrap_or(artist)
        .trim();
    if primary_artist.is_empty() {
        clean_title
    } else if clean_title.is_empty() {
        primary_artist.to_string()
    } else {
        format!("{} - {}", primary_artist, clean_title)
    }
}

pub async fn resolve_stream_url_for_track(
    uri: &str,
    artist: &str,
    title: &str,
    duration_ms: Option<u64>,
) -> Result<String, String> {
    let direct_yt = uri.strip_prefix("yt:video:").map(|id| {
        format!("https://www.youtube.com/watch?v={}", id.trim())
    });

    let search_query = sanitize_track_query(artist, title);

    let cache_key = direct_yt
        .clone()
        .unwrap_or_else(|| search_query.to_lowercase());

    {
        let cache = stream_cache().lock().await;
        if let Some((url, ts)) = cache.get(&cache_key) {
            if ts.elapsed() < Duration::from_secs(1200) {
                return Ok(url.clone());
            }
        }
    }

    // Coalesce concurrent requests for the same track so pre-resolve & click never spawn duplicate yt-dlp
    let existing_rx = {
        let mut inflight = in_flight_streams().lock().await;
        if let Some(rx) = inflight.get(&cache_key) {
            Some(rx.clone())
        } else {
            None
        }
    };
    if let Some(mut rx) = existing_rx {
        let _ = rx.wait_for(|v| v.is_some()).await;
        if let Some(res) = rx.borrow().as_ref() {
            return res.clone();
        }
    }

    let (tx, rx) = tokio::sync::watch::channel(None);
    {
        let mut inflight = in_flight_streams().lock().await;
        inflight.insert(cache_key.clone(), rx);
    }

    let res = resolve_stream_url_uncached(uri, artist, title, &search_query, &cache_key, direct_yt, duration_ms).await;
    {
        let mut inflight = in_flight_streams().lock().await;
        inflight.remove(&cache_key);
    }
    let _ = tx.send(Some(res.clone()));
    res
}

async fn resolve_stream_url_uncached(
    _uri: &str,
    artist: &str,
    title: &str,
    search_query: &str,
    cache_key: &str,
    direct_yt: Option<String>,
    duration_ms: Option<u64>,
) -> Result<String, String> {
    let cache_key = cache_key.to_string();

    #[cfg(target_os = "android")]
    {
        let client = Client::builder()
            .timeout(Duration::from_secs(9))
            .user_agent("Teltify-Android/1.0")
            .build()
            .map_err(|e| e.to_string())?;

        let mut video_id = uri.strip_prefix("yt:video:").map(|s| s.trim().to_string());
        if video_id.is_none() {
            let piped_bases = [
                "https://pipedapi.kavin.rocks",
                "https://pipedapi.tokhmi.xyz",
                "https://api.piped.private.coffee",
            ];
            let q_raw = format!("{} audio", search_query);
            let q_enc = urlencoding::encode(&q_raw);
            for base in piped_bases {
                let s_url = format!("{}/search?q={}&filter=music_songs", base, q_enc);
                if let Ok(resp) = client.get(&s_url).send().await {
                    if let Ok(val) = resp.json::<serde_json::Value>().await {
                        if let Some(item_url) = val
                            .get("items")
                            .and_then(|v| v.as_array())
                            .and_then(|arr| arr.first())
                            .and_then(|it| it.get("url"))
                            .and_then(|u| u.as_str())
                        {
                            if let Some(vid) = item_url.split("v=").nth(1) {
                                video_id = Some(vid.split('&').next().unwrap_or(vid).to_string());
                                break;
                            }
                        }
                    }
                }
            }
        }

        if let Some(vid) = video_id {
            let piped_bases = [
                "https://pipedapi.kavin.rocks",
                "https://pipedapi.tokhmi.xyz",
                "https://api.piped.private.coffee",
            ];
            for base in piped_bases {
                let st_url = format!("{}/streams/{}", base, vid);
                if let Ok(resp) = client.get(&st_url).send().await {
                    if let Ok(val) = resp.json::<serde_json::Value>().await {
                        if let Some(audio_url) = val
                            .get("audioStreams")
                            .and_then(|v| v.as_array())
                            .and_then(|arr| {
                                arr.iter()
                                    .find(|s| {
                                        s.get("mimeType")
                                            .and_then(|m| m.as_str())
                                            .map(|m| m.contains("mp4") || m.contains("webm"))
                                            .unwrap_or(true)
                                    })
                                    .or_else(|| arr.first())
                            })
                            .and_then(|s| s.get("url"))
                            .and_then(|u| u.as_str())
                        {
                            let final_url = audio_url.to_string();
                            let mut cache = stream_cache().lock().await;
                            if cache.len() > 100 {
                                cache.clear();
                            }
                            cache.insert(cache_key, (final_url.clone(), Instant::now()));
                            return Ok(final_url);
                        }
                    }
                }
            }
        }
        return Err(format!("No se pudo resolver audio en Android para '{}'", search_query));
    }

    #[cfg(not(target_os = "android"))]
    {
    let target_secs: Option<i64> = duration_ms.filter(|&d| d > 0).map(|d| (d / 1000) as i64);
    let resolved_vid = match &direct_yt {
        Some(u) => u
            .split("v=")
            .nth(1)
            .map(|s| s.split('&').next().unwrap_or(s).to_string()),
        None => resolve_ytmusic_song_video_id(artist, title, target_secs).await,
    };

    // Skip InnerTube c=IOS direct URLs because YouTube GVS returns 403 Forbidden for open-ended Range: bytes=0-
    // and offsets >~1.5MB without a PO token, which causes WebView2 MEDIA_ELEMENT_ERROR: Format error (code=4).
    // yt-dlp 2026+ resolves unrestricted audio/webm streams that return 200/206 across the entire track length.
    let exe = ensure_ytdlp().await?;
    let is_direct_lookup = direct_yt.is_some() || resolved_vid.is_some();
    let fast_direct_yt = match direct_yt {
        Some(u) => Some(u),
        None => resolved_vid.map(|vid| format!("https://www.youtube.com/watch?v={}", vid)),
    };
    let ytdlp_arg = fast_direct_yt.unwrap_or_else(|| format!("ytsearch4:{} Official Audio", search_query));
    let q_lower = search_query.to_lowercase();
    let title_tokens = extract_match_tokens(&strip_noise_brackets(title));
    let primary_artist = artist
        .split([',', ';'])
        .next()
        .unwrap_or(artist)
        .split(" feat.")
        .next()
        .unwrap_or(artist)
        .split(" ft.")
        .next()
        .unwrap_or(artist)
        .trim();
    let artist_tokens = extract_match_tokens(primary_artist);

    let run_client = |client_arg: Option<&'static str>| {
        let exe = exe.clone();
        let ytdlp_arg = ytdlp_arg.clone();
        let q_lower = q_lower.clone();
        let title_tokens = title_tokens.clone();
        let artist_tokens = artist_tokens.clone();
        async move {
            let mut cmd = Command::new(&exe);
            let mut args: Vec<&str> = vec![
                "--no-config",
                "-f",
                "140/bestaudio[ext=m4a][protocol^=http]/bestaudio[ext=mp3][protocol^=http]/bestaudio[protocol^=http]",
                "--no-playlist",
                "--no-warnings",
                "--quiet",
                "--no-cache-dir",
                "--socket-timeout",
                "5",
                "--retries",
                "1",
                "--no-check-certificates",
                "--print",
                "%(title)s\t%(uploader)s\t%(duration)s\t%(url)s",
            ];
            if let Some(ca) = client_arg {
                args.push("--extractor-args");
                args.push(ca);
            }
            args.push(&ytdlp_arg);
            cmd.args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            let out = cmd
                .output()
                .await
                .map_err(|e| format!("Error ejecutando motor de audio: {}", e))?;
            if !out.status.success() {
                return Err("yt-dlp failed".to_string());
            }

            let noise_tags = [
                "remix", "cover", "live", "karaoke", "reaction", "8d",
                "slowed", "reverb", "nightcore", "sped up", "instrumental", "en vivo",
                "videoclip", "official video", "video oficial", "vídeo oficial",
                "music video", "entrevista", "interview", "podcast", "behind the scenes",
            ];
            let q_words: Vec<&str> = q_lower
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 3)
                .collect();
            let mut candidates: Vec<(i32, String)> = Vec::new();
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parts: Vec<&str> = trimmed.split('\t').collect();
                let (cand_title, cand_uploader, cand_dur, cand_url) = if parts.len() >= 4 {
                    (
                        parts[0].to_lowercase(),
                        parts[1].to_lowercase(),
                        parts[2].trim().parse::<f64>().ok().map(|v| v.round() as i64),
                        parts[3].trim(),
                    )
                } else if parts.len() >= 3 {
                    (parts[0].to_lowercase(), parts[1].to_lowercase(), None, parts[2].trim())
                } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    (String::new(), String::new(), None, trimmed)
                } else {
                    continue;
                };
                if (!cand_url.starts_with("http://") && !cand_url.starts_with("https://"))
                    || cand_url.contains(".m3u8")
                    || cand_url.contains("manifest/hls")
                {
                    continue;
                }
                let mut score: i32 = 0;
                let hay = format!("{} {}", cand_title, cand_uploader);
                // Strict Original Guard: hard-reject remixes/slowed/sped-up/covers unless requested
                if is_derived_version_rejected(&q_lower, &hay) {
                    continue;
                }
                if !is_direct_lookup {
                    let norm_hay = normalize_match_text(&hay);
                    let title_hits = title_tokens.iter().filter(|t| norm_hay.contains(t.as_str())).count();
                    let artist_hits = artist_tokens.iter().filter(|a| norm_hay.contains(a.as_str())).count();
                    if !title_tokens.is_empty() && title_hits == 0 {
                        continue;
                    }
                    if !artist_tokens.is_empty() && artist_hits == 0 && title_hits < title_tokens.len() {
                        continue;
                    }
                    score += (title_hits as i32) * 24 + (artist_hits as i32) * 28;
                }
                if let (Some(t_s), Some(c_s)) = (target_secs, cand_dur) {
                    let diff = (t_s - c_s).abs();
                    if diff > 5 {
                        continue;
                    }
                    score += 36;
                }
                for w in &q_words {
                    if hay.contains(w) {
                        score += 12;
                    }
                }
                if cand_uploader.contains("topic") || cand_title.contains("official audio") || cand_title.contains("audio oficial") {
                    score += 28;
                } else if cand_uploader.contains("vevo") {
                    score += 12;
                }
                for tag in noise_tags {
                    if hay.contains(tag) && !q_lower.contains(tag) {
                        score -= 65;
                    }
                }
                candidates.push((score, cand_url.to_string()));
            }
            candidates.sort_by(|a, b| b.0.cmp(&a.0));
            for (score, cand) in candidates {
                if let Some(valid) = probe_and_validate_audio_stream(&cand, None).await {
                    eprintln!(
                        "[AudioDebug] ytdlp client={:?} score={} mime={} bytes={} OK",
                        client_arg,
                        score,
                        valid.content_type,
                        valid.head_bytes.len()
                    );
                    return Ok::<String, String>(valid.url);
                }
            }
            Err("no valid audio url".to_string())
        }
    };

    // Run yt-dlp default (returns unrestricted audio/webm streams with full Range 206 support)
    let url = match run_client(None).await {
        Ok(winner) => winner,
        Err(_) => match run_client(Some("youtube:player_client=tv_embedded,default")).await {
            Ok(fb) => fb,
            Err(_) => return Err(format!("No se encontró audio compatible para '{}'", search_query)),
        },
    };

    {
        let mut cache = stream_cache().lock().await;
        if cache.len() > 100 {
            cache.clear();
        }
        cache.insert(cache_key, (url.clone(), Instant::now()));
    }

    Ok(url)
    }
}

/// Resuelve y valida con bytes reales (`bytes=0-65535`) el stream de audio para una pista,
/// devolviendo los primeros 64KB ya en RAM + el `Content-Type` real y su `User-Agent` exacto.
pub async fn resolve_validated_stream_for_track(
    uri: &str,
    artist: &str,
    title: &str,
    duration_ms: Option<u64>,
) -> Result<ValidatedAudioStream, String> {
    let url = resolve_stream_url_for_track(uri, artist, title, duration_ms).await?;
    if let Some(valid) = probe_and_validate_audio_stream(&url, None).await {
        return Ok(valid);
    }
    // Si la URL cacheada expiró o devolvió 403, invalidamos caché y resolvemos una fresca de inmediato
    invalidate_cached_stream(uri, artist, title).await;
    let fresh_url = resolve_stream_url_for_track(uri, artist, title, duration_ms).await?;
    probe_and_validate_audio_stream(&fresh_url, None)
        .await
        .ok_or_else(|| format!("No se pudo verificar cabecera de audio para '{} - {}'", artist, title))
}

#[allow(dead_code)]
async fn resolve_parallel_innertube_or_piped(
    video_id: &str,
    target_secs: Option<i64>,
) -> Option<ValidatedAudioStream> {
    let client = shared_http_client();

    let vr_body = serde_json::json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "context": {
            "client": {
                "clientName": "ANDROID_VR",
                "clientVersion": "1.60.19",
                "deviceMake": "Oculus",
                "deviceModel": "Quest 3",
                "osName": "Android",
                "osVersion": "12L",
                "androidSdkVersion": 32,
                "hl": "es",
                "gl": "ES"
            }
        }
    });

    let ios_body = serde_json::json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "context": {
            "client": {
                "clientName": "IOS",
                "clientVersion": "20.03.02",
                "deviceMake": "Apple",
                "deviceModel": "iPhone16,2",
                "osName": "iPhone",
                "osVersion": "18.2.1.22C161",
                "hl": "es",
                "gl": "ES"
            }
        }
    });

    // Hedged racing: try IOS immediately (fastest & no LOGIN_REQUIRED), only wait for VR/Piped if IOS fails!
    let ios_res = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header(reqwest::header::USER_AGENT, IOS_YT_UA)
        .header("X-YouTube-Client-Name", "5")
        .header("X-YouTube-Client-Version", "20.03.02")
        .timeout(Duration::from_millis(2600))
        .json(&ios_body)
        .send()
        .await;

    let parse_innertube = |val: &Value, ua: &'static str, out: &mut Vec<(i32, String, &'static str)>| {
        if let Some(t_s) = target_secs {
            if let Some(actual_s) = val
                .pointer("/videoDetails/lengthSeconds")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok())
            {
                if (actual_s - t_s).abs() > 25 {
                    return;
                }
            }
        }
        if let Some(arr) = val
            .pointer("/streamingData/adaptiveFormats")
            .and_then(|v| v.as_array())
        {
            for fmt in arr {
                let Some(u) = fmt.get("url").and_then(|v| v.as_str()) else { continue };
                if u.contains(".m3u8") {
                    continue;
                }
                let mime = fmt
                    .get("mimeType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                if !mime.starts_with("audio/mp4")
                    && !mime.starts_with("audio/webm")
                    && !mime.starts_with("audio/mpeg")
                {
                    continue;
                }
                let itag = fmt.get("itag").and_then(|v| v.as_u64()).unwrap_or(0);
                let br = (fmt.get("bitrate").and_then(|v| v.as_i64()).unwrap_or(0) / 1000) as i32;
                // Prioritize WebM/Opus (251/250/249) because WebView2 decodes EBML/Opus natively with 0 NotSupportedError,
                // unlike YouTube's fragmented ftypdash MP4 (itag 140) which fails raw <audio> playback without MSE.
                let bonus = if itag == 251 {
                    700
                } else if itag == 250 {
                    620
                } else if itag == 249 {
                    560
                } else if mime.starts_with("audio/webm") {
                    500
                } else if itag == 140 || itag == 141 {
                    200
                } else {
                    100
                };
                out.push((br + bonus, u.to_string(), ua));
            }
        }
    };

    let mut ranked: Vec<(i32, String, &'static str)> = Vec::new();
    if let Ok(resp) = ios_res {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                parse_innertube(&val, IOS_YT_UA, &mut ranked);
            }
        }
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0));
    ranked.dedup_by(|a, b| a.1 == b.1);
    for (_, url, ua) in ranked.iter().take(3) {
        if let Some(valid) = probe_and_validate_audio_stream(url, Some(ua)).await {
            return Some(valid);
        }
    }

    // Fallback race: ANDROID_VR + Piped only if IOS didn't yield a verified audio stream
    let vr_fut = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header(reqwest::header::USER_AGENT, ANDROID_VR_UA)
        .header("X-YouTube-Client-Name", "28")
        .header("X-YouTube-Client-Version", "1.60.19")
        .timeout(Duration::from_millis(2200))
        .json(&vr_body)
        .send();

    let piped_fut = client
        .get(format!("https://api.piped.private.coffee/streams/{}", video_id))
        .timeout(Duration::from_millis(1800))
        .send();

    let (vr_res, piped_res) = tokio::join!(vr_fut, piped_fut);
    let mut fb_ranked: Vec<(i32, String, &'static str)> = Vec::new();
    if let Ok(resp) = vr_res {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                parse_innertube(&val, ANDROID_VR_UA, &mut fb_ranked);
            }
        }
    }
    if let Ok(p_resp) = piped_res {
        if let Ok(val) = p_resp.json::<Value>().await {
            if let Some(arr) = val.get("audioStreams").and_then(|v| v.as_array()) {
                for s in arr {
                    let Some(u) = s.get("url").and_then(|v| v.as_str()) else { continue };
                    let mime = s
                        .get("mimeType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_lowercase();
                    if mime.contains("webm") || mime.contains("mp4") || mime.contains("mpeg") {
                        let bonus = if mime.contains("webm") { 420 } else { 180 };
                        fb_ranked.push((bonus, u.to_string(), DEFAULT_DESKTOP_UA));
                    }
                }
            }
        }
    }
    fb_ranked.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, url, ua) in fb_ranked.into_iter().take(3) {
        if let Some(valid) = probe_and_validate_audio_stream(&url, Some(ua)).await {
            return Some(valid);
        }
    }
    None
}
