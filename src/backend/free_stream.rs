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
            .local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
            .timeout(Duration::from_secs(12))
            .pool_max_idle_per_host(32)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

pub fn shared_stream_http_client() -> &'static Client {
    SHARED_STREAM_HTTP.get_or_init(|| {
        Client::builder()
            .local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(12))
            .pool_max_idle_per_host(32)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

static SHARED_STREAM_HTTP1: OnceLock<Client> = OnceLock::new();

pub fn shared_stream_http1_client() -> &'static Client {
    SHARED_STREAM_HTTP1.get_or_init(|| {
        Client::builder()
            .http1_only()
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(12))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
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
    let raw_key = direct_yt.unwrap_or_else(|| search_query.to_lowercase());
    let cache_key = format!("track_match_v4:{}", raw_key);
    let mut cache = stream_cache().lock().await;
    cache.remove(&cache_key);
    cache.remove(&raw_key);
    eprintln!("[AudioDebug] Invalidated expired stream cache for '{}'", cache_key);
}

fn derived_rejection_reason(requested_query: &str, candidate_text: &str) -> Option<&'static str> {
    let req = normalize_match_text(requested_query);
    let cand = normalize_match_text(candidate_text);
    const PHRASE_TERMS: &[&str] = &[
        "piano cover", "piano version", "acoustic cover", "ai cover", "ia cover",
        "backing track", "music box", "8 bit", "8bit", "kidz bop", "tyler ward",
        "conor maynard", "shiloh dynasty", "type beat", "fan made", "afrobeats remix",
        "bass boosted", "radio edit", "dj mix", "club mix", "sped up", "speed up",
        "en vivo", "lo fi", "string quartet", "midnite string",
    ];
    for term in PHRASE_TERMS {
        if !req.contains(term) && cand.contains(term) {
            return Some(term);
        }
    }
    const WORD_TERMS: &[&str] = &[
        "remix", "rmx", "flip", "edit", "bootleg", "mashup", "rework", "reprise",
        "version", "acoustic", "live", "instrumental", "karaoke", "cover", "tribute",
        "slowed", "nightcore", "reverb", "8d", "lofi", "tiktok", "beat", "unofficial",
        "phonk", "house", "dancehall", "parodia", "parody", "reaction", "reaccion",
        "tutorial", "concierto", "festival", "acapella", "directo", "lullaby", "piano",
        "quartet", "orchestra", "performs",
    ];
    let cand_words: Vec<&str> = cand.split_whitespace().collect();
    let req_words: Vec<&str> = req.split_whitespace().collect();
    for term in WORD_TERMS {
        if !req_words.contains(term) && cand_words.contains(term) {
            return Some(term);
        }
    }
    None
}


fn is_derived_version_rejected(requested_query: &str, candidate_text: &str) -> bool {
    derived_rejection_reason(requested_query, candidate_text).is_some()
}

pub fn is_original_catalog_track(tr: &TrackInfo) -> bool {
    let hay = format!("{} {}", tr.title, tr.artist);
    let req_allow_remix = if normalize_match_text(&tr.title).contains("remix") {
        "remix"
    } else {
        ""
    };
    if let Some(reason) = derived_rejection_reason(req_allow_remix, &hay) {
        // Allow official catalog tracks that happen to have "remix" if title itself says Remix
        let _ = reason;
        return false;
    }
    true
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

    async fn query_ytm_params(ytm_query: &str, params: &str) -> Option<Value> {
        let body = serde_json::json!({
            "context": {
                "client": {
                    "clientName": "WEB_REMIX",
                    "clientVersion": "1.20241125.01.00"
                }
            },
            "query": ytm_query,
            "params": params
        });
        let resp = shared_http_client()
            .post("https://music.youtube.com/youtubei/v1/search?prettyPrint=false")
            .header("Origin", "https://music.youtube.com")
            .timeout(Duration::from_millis(1500))
            .json(&body)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<Value>().await.ok()
    }

    // 1. Try YTM songs; if NONE (e.g. Piel de Cordero), try 1 fast YTM videos search
    let val_songs = query_ytm_params(&ytm_query, "EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D").await;
    let mut best: Option<(i32, String)> = None;

    fn parse_ytm_plays(meta: &str) -> u64 {
        let low = meta.to_lowercase();
        for tok in low.split_whitespace() {
            let clean = tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '.');
            if let Some(num_s) = clean.strip_suffix('b') {
                if let Ok(v) = num_s.parse::<f64>() {
                    return (v * 1_000_000_000.0) as u64;
                }
            } else if let Some(num_s) = clean.strip_suffix('m') {
                if let Ok(v) = num_s.parse::<f64>() {
                    return (v * 1_000_000.0) as u64;
                }
            } else if let Some(num_s) = clean.strip_suffix('k') {
                if let Ok(v) = num_s.parse::<f64>() {
                    return (v * 1_000.0) as u64;
                }
            }
        }
        0
    }

    fn collect_ytm_items(v: &Value, out: &mut Vec<(String, String, String, Option<i64>, u64)>) {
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
                        let mut artist_parts = Vec::new();
                        let mut dur_secs: Option<i64> = None;
                        if let Some(cols) = renderer.get("flexColumns").and_then(|c| c.as_array()) {
                            for (col_idx, col) in cols.iter().enumerate() {
                                if let Some(runs) = col.pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs").and_then(|r| r.as_array()) {
                                    let mut seen_bullet = false;
                                    for run in runs {
                                        if let Some(t) = run.get("text").and_then(|s| s.as_str()) {
                                            text_parts.push(t.to_string());
                                            if t.contains('•') {
                                                seen_bullet = true;
                                            }
                                            let is_artist_link = run
                                                .pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
                                                .and_then(|p| p.as_str())
                                                .map(|p| p == "MUSIC_PAGE_TYPE_ARTIST")
                                                .unwrap_or(false);
                                            if is_artist_link || (col_idx == 1 && !seen_bullet && !t.contains(':')) {
                                                artist_parts.push(t.to_string());
                                            }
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
                        let full_text = text_parts.join(" ");
                        let plays = parse_ytm_plays(&full_text);
                        out.push((vid, full_text, artist_parts.join(" "), dur_secs, plays));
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

    let clean_title_only = strip_noise_brackets(&strip_invisible_chars(title));
    let title_tokens = extract_match_tokens(&clean_title_only);
    let clean_artist = strip_invisible_chars(artist);
    let primary_artist = clean_artist
        .split([',', ';', '&'])
        .next()
        .unwrap_or(&clean_artist)
        .split(" feat.")
        .next()
        .unwrap_or(&clean_artist)
        .split(" ft.")
        .next()
        .unwrap_or(&clean_artist)
        .trim();
    let artist_tokens = extract_match_tokens(primary_artist);
    let norm_title = normalize_match_text(&clean_title_only);

    let score_items = |val: &Value, mode: &str| -> Option<(i32, String)> {
        let mut items = Vec::new();
        collect_ytm_items(val, &mut items);
        let mut local_best: Option<(i32, String)> = None;
        crate::native_audio::log_audio(&format!(
            "[TRACK_MATCH_DEBUG] YTM_REQUEST mode={} requested_title='{}' requested_artist='{}' expected_duration_ms={:?} candidates={}",
            mode, title, artist, target_secs.map(|s| s * 1000), items.len()
        ));
        for (c_idx, (vid, meta_text, artist_col, dur_opt, plays)) in items.iter().enumerate() {
            let mut reject_reason: Option<String> = None;
            if let Some(reason) = derived_rejection_reason(&clean_query, meta_text) {
                reject_reason = Some(format!("derived:{}", reason));
            } else if let (Some(t_s), Some(c_s)) = (target_secs, dur_opt) {
                let max_diff = if *plays >= 10_000_000 { 38 } else { 15 };
                if (t_s - c_s).abs() > max_diff {
                    reject_reason = Some(format!("duration_mismatch({}s vs {}s)", c_s, t_s));
                }
            }
            let norm_meta = normalize_match_text(meta_text);
            let norm_artist_col = normalize_match_text(artist_col);
            let title_hits = title_tokens.iter().filter(|t| norm_meta.contains(t.as_str())).count();
            if reject_reason.is_none() && !title_tokens.is_empty() {
                if title_hits == 0 || (title_tokens.len() >= 2 && title_hits * 10 < title_tokens.len() * 6) {
                    reject_reason = Some("title_mismatch".to_string());
                }
            }
            let artist_hay = if mode == "videos" && *plays >= 1_000_000 {
                &norm_meta
            } else if !norm_artist_col.is_empty() {
                &norm_artist_col
            } else {
                &norm_meta
            };
            let artist_hits = artist_tokens.iter().filter(|a| artist_hay.contains(a.as_str())).count();
            if reject_reason.is_none() && !artist_tokens.is_empty() && artist_hits == 0 {
                reject_reason = Some("artist_mismatch".to_string());
            }

            let low = meta_text.to_lowercase();
            let is_official = (mode == "songs" && meta_text.contains('•') && artist_hits > 0)
                || low.contains("official audio")
                || low.contains("topic")
                || low.contains("vevo");
            let mut sc = (title_hits as i32) * 20 + (artist_hits as i32) * 28;
            if !norm_title.is_empty() && norm_meta.contains(&norm_title) {
                sc += 35;
            }
            if is_official {
                sc += 35;
            }
            if *plays >= 100_000_000 {
                sc += 90;
            } else if *plays >= 10_000_000 {
                sc += 65;
            } else if *plays >= 1_000_000 {
                sc += 35;
            } else if *plays > 0 && *plays < 20_000 {
                sc -= 40;
            }
            if let (Some(t_s), Some(c_s)) = (target_secs, dur_opt) {
                let diff = (t_s - c_s).abs();
                if diff <= 2 {
                    sc += 30;
                } else if diff <= 8 {
                    sc += 18;
                } else {
                    sc += 4;
                }
            }
            if c_idx < 8 {
                crate::native_audio::log_audio(&format!(
                    "[TRACK_MATCH_DEBUG] YTM_CANDIDATE idx={} candidate_id={} raw_title='{}' artist_col='{}' plays={} is_official_or_topic={} duration_ms={:?} score={} reject_reason={}",
                    c_idx,
                    vid,
                    meta_text.chars().take(90).collect::<String>(),
                    artist_col.chars().take(40).collect::<String>(),
                    plays,
                    is_official,
                    dur_opt.map(|s| s * 1000),
                    if reject_reason.is_some() { -999 } else { sc },
                    reject_reason.as_deref().unwrap_or("none")
                ));
            }
            if reject_reason.is_some() {
                continue;
            }
            if local_best.as_ref().map(|b| sc > b.0).unwrap_or(true) {
                local_best = Some((sc, vid.clone()));
            }
        }
        local_best
    };

    if let Some(ref val) = val_songs {
        best = score_items(val, "songs");
    }
    if best.is_none() {
        if let Some(val_videos) = query_ytm_params(&ytm_query, "EgWKAQIQAWoKEAkQBRAKEAMQBA%3D%3D").await {
            best = score_items(&val_videos, "videos");
        }
    }
    if let Some((sc, ref vid)) = best {
        crate::native_audio::log_audio(&format!(
            "[TRACK_MATCH_DEBUG] YTM_SELECTED selected_id={} confidence={} requested_title='{}'",
            vid, sc, title
        ));
    } else {
        crate::native_audio::log_audio(&format!(
            "[TRACK_MATCH_DEBUG] YTM_SELECTED NONE requested_title='{}' requested_artist='{}'",
            title, artist
        ));
    }
    return best.map(|(_, vid)| vid);
}

#[allow(dead_code)]
fn _unused_ytm_placeholder() {}

pub const DEFAULT_DESKTOP_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";
pub const ANDROID_VR_UA: &str =
    "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";
pub const IOS_YT_UA: &str =
    "com.google.ios.youtube/20.03.02 (iPhone16,2; U; CPU iOS 18_2_1 like Mac OS X;)";

#[derive(Clone)]
pub struct ValidatedAudioStream {
    pub url: String,
    pub user_agent: String,
    pub content_type: String,
    pub head_bytes: bytes::Bytes,
    pub total_len: Option<u64>,
    pub video_id: Option<String>,
    pub open_stream: std::sync::Arc<
        tokio::sync::Mutex<
            Option<
                std::pin::Pin<
                    Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>,
                >,
            >,
        >,
    >,
}

impl std::fmt::Debug for ValidatedAudioStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValidatedAudioStream")
            .field("url", &self.url)
            .field("user_agent", &self.user_agent)
            .field("content_type", &self.content_type)
            .field("head_bytes_len", &self.head_bytes.len())
            .field("total_len", &self.total_len)
            .finish()
    }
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
        // rodio/symphonia in Teltify-Rust does not decode WebM/Opus; reject so M4A/AAC/MP3 is chosen
        return None;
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
        Some(_) => vec![DEFAULT_DESKTOP_UA],
        None => {
            let inferred = infer_required_user_agent(url);
            if inferred == IOS_YT_UA {
                vec![IOS_YT_UA, DEFAULT_DESKTOP_UA]
            } else if inferred == ANDROID_VR_UA {
                vec![ANDROID_VR_UA, DEFAULT_DESKTOP_UA]
            } else {
                vec![DEFAULT_DESKTOP_UA, IOS_YT_UA]
            }
        }
    };
    for ua in candidates {
        let send_fut = shared_stream_http_client()
            .get(url)
            .header(reqwest::header::USER_AGENT, ua)
            .header(reqwest::header::RANGE, "bytes=0-")
            .send();
        let Ok(Ok(resp)) = tokio::time::timeout(Duration::from_millis(1500), send_fut).await else {
            continue;
        };
        let st = resp.status();
        if !st.is_success() && st != reqwest::StatusCode::PARTIAL_CONTENT {
            eprintln!("[AUDIO_TRACE] probe url_prefix={} ua={} http_status={}", &url[..url.len().min(72)], ua, st);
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
            .or_else(|| resp.content_length());

        use futures_util::StreamExt;
        let mut byte_stream = Box::pin(resp.bytes_stream());
        let mut head_acc = Vec::with_capacity(131_072);
        let head_res = tokio::time::timeout(Duration::from_millis(1500), async {
            while head_acc.len() < 65_536 {
                match byte_stream.next().await {
                    Some(Ok(chunk)) => {
                        if !chunk.is_empty() {
                            head_acc.extend_from_slice(&chunk);
                        }
                    }
                    Some(Err(e)) => return Err(e.to_string()),
                    None => break,
                }
            }
            Ok(())
        })
        .await;
        if !matches!(head_res, Ok(Ok(()))) || head_acc.is_empty() {
            eprintln!("[AUDIO_TRACE] probe bytes_read_err ua={} http_status={}", ua, st);
            continue;
        }
        let bytes = bytes::Bytes::from(head_acc);
        if let Some(verified_mime) = detect_verified_audio_mime(&bytes, &raw_ct) {
            eprintln!(
                "[AUDIO_TRACE] probe OK http_status={} content_type={} verified_mime={} head_bytes={} total_len={:?}",
                st, raw_ct, verified_mime, bytes.len(), total_len
            );
            return Some(ValidatedAudioStream {
                url: url.to_string(),
                user_agent: ua.to_string(),
                content_type: verified_mime,
                head_bytes: bytes,
                total_len,
                video_id: None,
                open_stream: std::sync::Arc::new(tokio::sync::Mutex::new(Some(byte_stream))),
            });
        }
    }
    None
}


pub fn extract_palette_from_bytes(bytes: &[u8]) -> Vec<RgbColor> {
    let Ok(img) = image::load_from_memory(bytes) else {
        return vec![RgbColor::default()];
    };
    let small = img
        .resize_exact(40, 40, image::imageops::FilterType::Triangle)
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
        // Ignore near-black, near-white, and neutral grey pixels so vibrant hues (like neon pink) dominate
        if s < 0.18 || !(0.08..=0.90).contains(&l) {
            continue;
        }
        let key = (r / 32, g / 32, b / 32);
        let weight = 1 + ((s * s * 60.0) as u64);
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
    tokio::task::spawn_blocking(move || extract_palette_from_bytes(&bytes))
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
                                .pointer("/data/0/album/cover_xl")
                                .or_else(|| v.pointer("/data/0/album/cover_big"))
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
    #[serde(default)]
    pub listeners_is_monthly: bool,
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

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedVideoIdEntry {
    video_id: String,
    duration_secs: Option<i64>,
    updated_unix: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedStreamUrlEntry {
    url: String,
    content_length: Option<u64>,
    expire_unix: u64,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct PersistentStreamCache {
    video_ids: HashMap<String, CachedVideoIdEntry>,
    stream_urls: HashMap<String, CachedStreamUrlEntry>,
}

static PERSISTENT_CACHE: OnceLock<std::sync::Mutex<PersistentStreamCache>> = OnceLock::new();

fn persistent_cache_path() -> PathBuf {
    let dir = crate::config::app_data_dir().join("cache");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("stream_resolve_v4.json")
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn persistent_cache() -> &'static std::sync::Mutex<PersistentStreamCache> {
    PERSISTENT_CACHE.get_or_init(|| {
        let p = persistent_cache_path();
        let loaded = std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice::<PersistentStreamCache>(&b).ok())
            .unwrap_or_default();
        std::sync::Mutex::new(loaded)
    })
}

fn save_persistent_cache_bg() {
    let snapshot = {
        let Ok(guard) = persistent_cache().lock() else { return };
        serde_json::to_vec(&*guard).ok()
    };
    if let Some(bytes) = snapshot {
        std::thread::spawn(move || {
            let p = persistent_cache_path();
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        });
    }
}

fn parse_url_expire_unix(url: &str) -> u64 {
    if let Ok(parsed) = url::Url::parse(url) {
        for (k, v) in parsed.query_pairs() {
            if k == "expire" {
                if let Ok(ts) = v.parse::<u64>() {
                    return ts;
                }
            }
        }
    }
    now_unix_secs().saturating_add(1200)
}

fn lookup_cached_video_id(track_key: &str, target_secs: Option<i64>) -> Option<String> {
    let now = now_unix_secs();
    let guard = persistent_cache().lock().ok()?;
    let entry = guard.video_ids.get(track_key)?;
    if now.saturating_sub(entry.updated_unix) > 30 * 86_400 {
        return None;
    }
    if let (Some(t_s), Some(c_s)) = (target_secs, entry.duration_secs) {
        if (t_s - c_s).abs() > 4 {
            return None;
        }
    }
    Some(entry.video_id.clone())
}

fn store_cached_video_id(track_key: String, video_id: String, duration_secs: Option<i64>) {
    if let Ok(mut guard) = persistent_cache().lock() {
        if guard.video_ids.len() > 1500 {
            guard.video_ids.clear();
        }
        guard.video_ids.insert(
            track_key,
            CachedVideoIdEntry {
                video_id,
                duration_secs,
                updated_unix: now_unix_secs(),
            },
        );
    }
    save_persistent_cache_bg();
}

fn lookup_cached_stream_url(video_id: &str) -> Option<String> {
    let now = now_unix_secs();
    let guard = persistent_cache().lock().ok()?;
    let entry = guard.stream_urls.get(video_id)?;
    if entry.expire_unix <= now.saturating_add(300) {
        return None;
    }
    Some(entry.url.clone())
}

fn store_cached_stream_url(video_id: String, url: String, content_length: Option<u64>) {
    let expire_unix = parse_url_expire_unix(&url);
    if let Ok(mut guard) = persistent_cache().lock() {
        if guard.stream_urls.len() > 500 {
            guard.stream_urls.clear();
        }
        guard.stream_urls.insert(
            video_id,
            CachedStreamUrlEntry {
                url,
                content_length,
                expire_unix,
            },
        );
    }
    save_persistent_cache_bg();
}

fn evict_cached_stream_url(video_id: &str) {
    if let Ok(mut guard) = persistent_cache().lock() {
        guard.stream_urls.remove(video_id);
    }
}

pub fn clear_persistent_stream_cache() {
    if let Ok(mut guard) = persistent_cache().lock() {
        guard.video_ids.clear();
        guard.stream_urls.clear();
    }
    let _ = std::fs::remove_file(persistent_cache_path());
    if let Ok(mut r) = ram_prebuf_cache().lock() {
        r.clear();
    }
    let _ = std::fs::remove_dir_all(audio_cache_dir());
}

static ACTIVE_PLAY_PRIORITY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RAM_PREBUF_CACHE: OnceLock<std::sync::Mutex<HashMap<String, (ValidatedAudioStream, Instant)>>> = OnceLock::new();

pub fn set_active_play_priority(active: bool) {
    ACTIVE_PLAY_PRIORITY.store(active, std::sync::atomic::Ordering::SeqCst);
}

pub fn is_active_play_priority() -> bool {
    ACTIVE_PLAY_PRIORITY.load(std::sync::atomic::Ordering::SeqCst)
}

fn ram_prebuf_cache() -> &'static std::sync::Mutex<HashMap<String, (ValidatedAudioStream, Instant)>> {
    RAM_PREBUF_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub fn audio_cache_dir() -> PathBuf {
    let dir = crate::config::app_data_dir().join("cache").join("audio_cache");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn compute_track_cache_key(uri: &str, artist: &str, title: &str) -> String {
    let direct_vid = uri.strip_prefix("yt:video:").map(|id| id.trim().to_string());
    let search_query = sanitize_track_query(artist, title);
    let raw_key = direct_vid
        .as_ref()
        .map(|id| format!("https://www.youtube.com/watch?v={}", id))
        .unwrap_or_else(|| search_query.to_lowercase());
    format!("track_match_v4:{}", raw_key)
}

pub fn lookup_audio_disk_cache(
    uri: &str,
    artist: &str,
    title: &str,
    duration_ms: Option<u64>,
) -> Option<(String, Vec<u8>)> {
    let target_secs = duration_ms.filter(|&d| d > 0).map(|d| (d / 1000) as i64);
    let direct_vid = uri.strip_prefix("yt:video:").map(|id| id.trim().to_string());
    let cache_key = compute_track_cache_key(uri, artist, title);
    let vid = direct_vid.or_else(|| lookup_cached_video_id(&cache_key, target_secs))?;
    let path = audio_cache_dir().join(format!("{}.m4a", vid));
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() < 16_384 {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.len() < 16_384 {
        return None;
    }
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
    Some((vid, bytes))
}

pub fn store_audio_disk_cache_bg(video_id: String, data: Vec<u8>) {
    if video_id.trim().is_empty() || data.len() < 32_768 {
        return;
    }
    std::thread::spawn(move || {
        let dir = audio_cache_dir();
        let final_path = dir.join(format!("{}.m4a", video_id));
        if final_path.exists() {
            return;
        }
        let tmp_path = dir.join(format!("{}.m4a.tmp", video_id));
        if std::fs::write(&tmp_path, &data).is_ok() {
            if std::fs::rename(&tmp_path, &final_path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
            }
        }
        // LRU eviction > 1 GB
        const MAX_BYTES: u64 = 1_073_741_824;
        const TARGET_BYTES: u64 = 943_718_400;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
            let mut total: u64 = 0;
            for ent in entries.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("m4a") {
                    continue;
                }
                if let Ok(m) = ent.metadata() {
                    let sz = m.len();
                    let mod_t = m.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    total = total.saturating_add(sz);
                    files.push((p, sz, mod_t));
                }
            }
            if total > MAX_BYTES {
                files.sort_by_key(|x| x.2);
                for (p, sz, _) in files {
                    if total <= TARGET_BYTES {
                        break;
                    }
                    if std::fs::remove_file(&p).is_ok() {
                        total = total.saturating_sub(sz);
                    }
                }
            }
        }
    });
}

pub async fn prewarm_track_ram(
    uri: &str,
    artist: &str,
    title: &str,
    duration_ms: Option<u64>,
    with_prebuf: bool,
) {
    if is_active_play_priority() {
        return;
    }
    if lookup_audio_disk_cache(uri, artist, title, duration_ms).is_some() {
        return;
    }
    let cache_key = compute_track_cache_key(uri, artist, title);
    if with_prebuf {
        if let Ok(g) = ram_prebuf_cache().lock() {
            if let Some((_, ts)) = g.get(&cache_key) {
                if ts.elapsed() < Duration::from_secs(300) {
                    return;
                }
            }
        }
    }
    if let Ok(valid) = resolve_validated_stream_for_track(uri, artist, title, duration_ms).await {
        if with_prebuf && !is_active_play_priority() {
            if let Ok(mut g) = ram_prebuf_cache().lock() {
                if g.len() >= 12 {
                    g.clear();
                }
                g.insert(cache_key, (valid, Instant::now()));
            }
        }
    }
}

pub async fn warm_tls_connections() {
    let c = shared_http_client();
    let _ = tokio::join!(
        c.head("https://music.youtube.com/").timeout(Duration::from_secs(3)).send(),
        c.head("https://www.youtube.com/").timeout(Duration::from_secs(3)).send(),
    );
}

fn trending_cache() -> &'static Mutex<Option<(Vec<TrackInfo>, Instant)>> {
    TRENDING_CACHE.get_or_init(|| Mutex::new(None))
}

fn gif_cache() -> &'static Mutex<HashMap<String, (Option<String>, Instant)>> {
    GIF_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

static YTDLP_ONEDIR_UPGRADING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_ytdlp_installed() -> bool {
    let dir = config::app_data_dir().join("tools");
    dir.join("yt-dlp_dir").join("yt-dlp.exe").exists() || dir.join("yt-dlp.exe").exists()
}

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

pub fn normalize_text(s: &str) -> String {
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
        if derived_rejection_reason(query, &format!("{} {}", tr.title, tr.artist)).is_some() {
            continue;
        }
        let key = format!("{}|{}", normalize_text(&tr.title), normalize_text(&tr.artist));
        if seen.insert(key) {
            let s = score_track(&tr, query) + pop_bonus + 18;
            scored.push((tr, s));
        }
    }

    if let Ok(it) = itunes_res {
        for tr in it.tracks {
            if derived_rejection_reason(query, &format!("{} {}", tr.title, tr.artist)).is_some() {
                continue;
            }
            let key = format!("{}|{}", normalize_text(&tr.title), normalize_text(&tr.artist));
            if seen.insert(key) {
                let s = score_track(&tr, query);
                scored.push((tr, s));
            }
        }
    }

    if let Ok(yt_tracks) = yt_res {
        for yt in yt_tracks {
            if derived_rejection_reason(query, &format!("{} {}", yt.title, yt.artist)).is_some() {
                continue;
            }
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
        .pointer("/album/cover_xl")
        .or_else(|| item.pointer("/album/cover_big"))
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

#[derive(Serialize, Deserialize)]
struct ArtistDiskCacheEntry {
    ts_unix: u64,
    artists: Vec<ArtistSummary>,
}

fn artist_cache_dir() -> PathBuf {
    let dir = dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Teltify")
        .join("artists_v2");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub async fn search_artists(query: &str) -> Result<Vec<ArtistSummary>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let q_norm = normalize_text(q);
    static ARTIST_MEM_CACHE: OnceLock<std::sync::Mutex<HashMap<String, (Instant, Vec<ArtistSummary>)>>> =
        OnceLock::new();
    let mem_cache = ARTIST_MEM_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Ok(g) = mem_cache.lock() {
        if let Some((ts, cached)) = g.get(&q_norm) {
            if ts.elapsed() < Duration::from_secs(6 * 3600) {
                return Ok(cached.clone());
            }
        }
    }

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let safe_key: String = q_norm
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let disk_path = artist_cache_dir().join(format!("q_{}.json", safe_key));
    if let Ok(raw) = std::fs::read_to_string(&disk_path) {
        if let Ok(entry) = serde_json::from_str::<ArtistDiskCacheEntry>(&raw) {
            if now_unix.saturating_sub(entry.ts_unix) < 12 * 3600 && !entry.artists.is_empty() {
                if let Ok(mut g) = mem_cache.lock() {
                    g.insert(q_norm.clone(), (Instant::now(), entry.artists.clone()));
                }
                return Ok(entry.artists);
            }
        }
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
                        listeners_is_monthly: false,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mut seen_ids = HashSet::new();
    artists.retain(|a| seen_ids.insert(a.id.clone()));
    artists.sort_by(|a, b| {
        let a_exact = normalize_text(&a.name) == q_norm;
        let b_exact = normalize_text(&b.name) == q_norm;
        b_exact.cmp(&a_exact).then_with(|| b.nb_fan.cmp(&a.nb_fan))
    });
    artists.truncate(8);

    // Enrich with real Spotify monthly listeners when available (never inventing numbers)
    let monthly_futs: Vec<_> = artists
        .iter()
        .map(|a| fetch_spotify_monthly_listeners(&a.name))
        .collect();
    let monthly_counts = futures_util::future::join_all(monthly_futs).await;
    for (art, m_opt) in artists.iter_mut().zip(monthly_counts.into_iter()) {
        if let Some(m) = m_opt {
            if m > 0 {
                art.nb_fan = m;
                art.listeners_is_monthly = true;
            }
        }
    }

    if !artists.is_empty() {
        if let Ok(mut g) = mem_cache.lock() {
            g.insert(q_norm, (Instant::now(), artists.clone()));
        }
        if let Ok(payload) = serde_json::to_string(&ArtistDiskCacheEntry {
            ts_unix: now_unix,
            artists: artists.clone(),
        }) {
            let _ = std::fs::write(&disk_path, payload);
        }
    }

    Ok(artists)
}

pub async fn fetch_suggested_artists(names: Vec<String>) -> Vec<ArtistSummary> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for chunk in names.chunks(5) {
        let futs: Vec<_> = chunk.iter().map(|n| search_artists(n)).collect();
        let results = futures_util::future::join_all(futs).await;
        for (name, res) in chunk.iter().zip(results.into_iter()) {
            let q_norm = normalize_text(name);
            if let Ok(list) = res {
                let best = list
                    .iter()
                    .find(|a| normalize_text(&a.name) == q_norm)
                    .cloned()
                    .or_else(|| list.into_iter().next());
                if let Some(art) = best {
                    if seen_ids.insert(art.id.clone()) {
                        out.push(art);
                    }
                }
            }
        }
    }
    out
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
            listeners_is_monthly: false,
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
    if artist.picture_xl.is_none() && artist.picture_small.is_none() {
        if let Some(ref apple_pic) = apple_img {
            artist.picture_small = Some(apple_pic.clone());
            artist.picture_xl = Some(apple_pic.clone());
        }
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

pub fn collapse_spaced_title(s: &str) -> String {
    let raw_tokens: Vec<&str> = s.split_whitespace().collect();
    if raw_tokens.len() < 4 {
        return s.to_string();
    }
    let mut out_words: Vec<String> = Vec::new();
    let mut i = 0;
    while i < raw_tokens.len() {
        let is_single = |tok: &str| -> bool {
            let trimmed = tok.trim_matches(|c: char| !c.is_alphanumeric());
            trimmed.chars().count() == 1
        };
        if is_single(raw_tokens[i]) {
            let mut j = i;
            let mut collapsed = String::new();
            while j < raw_tokens.len() && (is_single(raw_tokens[j]) || raw_tokens[j] == ".") {
                let t = raw_tokens[j].trim_matches('.');
                if !t.is_empty() {
                    collapsed.push_str(t);
                }
                j += 1;
            }
            if j - i >= 4 && collapsed.chars().count() >= 4 {
                out_words.push(collapsed);
                i = j;
                continue;
            }
        }
        out_words.push(raw_tokens[i].to_string());
        i += 1;
    }
    out_words.join(" ")
}

fn strip_invisible_chars(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{2060}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}'
            )
        })
        .collect()
}

fn sanitize_track_query(artist: &str, title: &str) -> String {
    let title_clean_zw = strip_invisible_chars(title);
    let artist_clean_zw = strip_invisible_chars(artist);
    let mut t = strip_noise_brackets(&title_clean_zw);
    for pat in ["(feat.", "[feat.", " feat. ", " ft. ", " FT. ", " FEAT. "] {
        if let Some(idx) = t.to_lowercase().find(&pat.to_lowercase()) {
            t = t[..idx].to_string();
        }
    }
    let clean_title = collapse_spaced_title(&t.split_whitespace().collect::<Vec<_>>().join(" "));
    let primary_artist = artist_clean_zw
        .split([',', ';', '&'])
        .next()
        .unwrap_or(&artist_clean_zw)
        .split(" feat.")
        .next()
        .unwrap_or(&artist_clean_zw)
        .split(" ft.")
        .next()
        .unwrap_or(&artist_clean_zw)
        .split(" x ")
        .next()
        .unwrap_or(&artist_clean_zw)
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

    let raw_key = direct_yt
        .clone()
        .unwrap_or_else(|| search_query.to_lowercase());
    let cache_key = format!("track_match_v4:{}", raw_key);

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
        let inflight = in_flight_streams().lock().await;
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

    let res = resolve_stream_url_uncached(uri, artist, title, &search_query, &cache_key, direct_yt, duration_ms, None).await.map(|v| v.url);
    {
        let inflight = in_flight_streams().lock().await;
        let _ = inflight;
    }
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
    known_vid: Option<String>,
) -> Result<ValidatedAudioStream, String> {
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
                            if let Some(valid) = probe_and_validate_audio_stream(&final_url, None).await {
                                return Ok(valid);
                            }
                            return Err(format!("No se pudo validar stream en Android para '{}'", search_query));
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
    let resolved_vid = match (&direct_yt, known_vid) {
        (Some(u), _) => u
            .split("v=")
            .nth(1)
            .map(|s| s.split('&').next().unwrap_or(s).to_string()),
        (None, Some(v)) => Some(v),
        (None, None) => resolve_ytmusic_song_video_id(artist, title, target_secs).await,
    };

    // Skip InnerTube c=IOS direct URLs because YouTube GVS returns 403 Forbidden for open-ended Range: bytes=0-
    // and offsets >~1.5MB without a PO token, which causes WebView2 MEDIA_ELEMENT_ERROR: Format error (code=4).
    // yt-dlp 2026+ resolves unrestricted audio/webm streams that return 200/206 across the entire track length.
    let exe = ensure_ytdlp().await?;
    let is_direct_lookup = direct_yt.is_some() || resolved_vid.is_some();
    let fast_direct_yt = match direct_yt {
        Some(u) => Some(u),
        None => resolved_vid.as_ref().map(|vid| format!("https://www.youtube.com/watch?v={}", vid)),
    };
    let search_ytdlp_arg = format!("ytsearch5:{} Official Audio", search_query);
    let primary_ytdlp_arg = fast_direct_yt.clone().unwrap_or_else(|| search_ytdlp_arg.clone());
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

    let ytdlp_cache_dir = crate::config::app_data_dir().join("tools").join("ytdlp_cache");
    let _ = std::fs::create_dir_all(&ytdlp_cache_dir);
    let ytdlp_cache_str = ytdlp_cache_dir.to_string_lossy().to_string();

    let run_client = |target_arg: String, is_direct: bool, client_arg: Option<&'static str>| {
        let exe = exe.clone();
        let ytdlp_cache_str = ytdlp_cache_str.clone();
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
                "--cache-dir",
                &ytdlp_cache_str,
                "--socket-timeout",
                "4",
                "--retries",
                "1",
                "--encoding",
                "utf-8",
                "--no-check-certificates",
                "--print",
                "%(title)s\t%(uploader)s\t%(duration)s\t%(url)s",
            ];
            if let Some(ca) = client_arg {
                args.push("--extractor-args");
                args.push(ca);
            }
            args.push(&target_arg);
            cmd.env("PYTHONUTF8", "1")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Error ejecutando motor de audio: {}", e))?;
            let mut stdout_pipe = child.stdout.take();
            let mut stderr_pipe = child.stderr.take();
            let wait_res = tokio::time::timeout(Duration::from_millis(6500), async {
                use tokio::io::AsyncReadExt;
                let out_fut = async move {
                    let mut buf = Vec::new();
                    if let Some(ref mut s) = stdout_pipe {
                        let _ = s.read_to_end(&mut buf).await;
                    }
                    buf
                };
                let err_fut = async move {
                    let mut buf = Vec::new();
                    if let Some(ref mut s) = stderr_pipe {
                        let _ = s.read_to_end(&mut buf).await;
                    }
                    buf
                };
                let (status_res, stdout_bytes, stderr_bytes) =
                    tokio::join!(child.wait(), out_fut, err_fut);
                status_res.map(|st| (st, stdout_bytes, stderr_bytes))
            })
            .await;
            let (status, stdout_bytes, stderr_bytes) = match wait_res {
                Ok(Ok(tuple)) => tuple,
                Ok(Err(e)) => {
                    let _ = child.kill().await;
                    return Err(format!("Error ejecutando motor de audio: {}", e));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    crate::native_audio::log_audio(&format!(
                        "[LOAD_PERF_DEBUG] phase=ytdlp_timeout target='{}' client={:?} timeout_ms=6500 action=killed_child",
                        target_arg, client_arg
                    ));
                    return Err("Tiempo de espera agotado en yt-dlp (>6.5s)".to_string());
                }
            };
            if !status.success() {
                let stderr_s = String::from_utf8_lossy(&stderr_bytes);
                eprintln!(
                    "[AUDIO_TRACE] ytdlp_failed target={} client={:?} status={:?} stderr={}",
                    target_arg, client_arg, status.code(), stderr_s.trim()
                );
                return Err(format!("yt-dlp failed: {}", stderr_s.lines().next().unwrap_or("unknown")));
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
            let mut candidates: Vec<(i32, String, String, String, Option<i64>)> = Vec::new();
            let mut cand_idx: usize = 0;
            for line in String::from_utf8_lossy(&stdout_bytes).lines() {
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
                let mut reject_reason: Option<String> = None;
                // Strict Original Guard: hard-reject remixes/slowed/sped-up/covers/piano/8-bit unless requested
                if let Some(reason) = derived_rejection_reason(&q_lower, &hay) {
                    reject_reason = Some(format!("derived:{}", reason));
                }
                if reject_reason.is_none() && !is_direct {
                    let norm_hay = normalize_match_text(&hay);
                    let title_hits = title_tokens.iter().filter(|t| norm_hay.contains(t.as_str())).count();
                    let artist_hits = artist_tokens.iter().filter(|a| norm_hay.contains(a.as_str())).count();
                    if !title_tokens.is_empty() && title_hits == 0 {
                        reject_reason = Some("title_mismatch".to_string());
                    } else if !artist_tokens.is_empty() && artist_hits == 0 {
                        reject_reason = Some("artist_mismatch".to_string());
                    } else {
                        score += (title_hits as i32) * 24 + (artist_hits as i32) * 32;
                    }
                } else if reject_reason.is_none() && is_direct && !artist_tokens.is_empty() {
                    let norm_hay = normalize_match_text(&hay);
                    let artist_hits = artist_tokens.iter().filter(|a| norm_hay.contains(a.as_str())).count();
                    if cand_uploader.contains("- topic") && artist_hits == 0 {
                        reject_reason = Some("channel_artist_mismatch".to_string());
                    }
                }
                if reject_reason.is_none() {
                    if let (Some(t_s), Some(c_s)) = (target_secs, cand_dur) {
                        let diff = (t_s - c_s).abs();
                        let max_diff = if is_direct { 38 } else { 15 };
                        if diff > max_diff {
                            reject_reason = Some(format!("duration_mismatch({}s vs {}s)", c_s, t_s));
                        } else if diff <= 8 {
                            score += 40 - (diff as i32 * 2);
                        } else {
                            score += 12;
                        }
                    }
                }
                for w in &q_words {
                    if hay.contains(w) {
                        score += 12;
                    }
                }
                let is_official = cand_uploader.contains("topic")
                    || cand_title.contains("official audio")
                    || cand_title.contains("audio oficial")
                    || cand_uploader.contains("vevo");
                if cand_uploader.contains("topic") || cand_title.contains("official audio") || cand_title.contains("audio oficial") {
                    score += 32;
                } else if cand_uploader.contains("vevo") {
                    score += 16;
                }
                for tag in noise_tags {
                    if hay.contains(tag) && !q_lower.contains(tag) {
                        score -= 65;
                    }
                }
                if cand_idx < 8 {
                    crate::native_audio::log_audio(&format!(
                        "[TRACK_MATCH_DEBUG] YTDLP_CANDIDATE idx={} raw_title='{}' channel_author='{}' is_official_or_topic={} duration_ms={:?} score={} reject_reason={}",
                        cand_idx,
                        cand_title.chars().take(70).collect::<String>(),
                        cand_uploader.chars().take(40).collect::<String>(),
                        is_official,
                        cand_dur.map(|s| s * 1000),
                        if reject_reason.is_some() { -999 } else { score },
                        reject_reason.as_deref().unwrap_or("none")
                    ));
                }
                cand_idx += 1;
                if reject_reason.is_some() {
                    continue;
                }
                candidates.push((score, cand_url.to_string(), cand_title, cand_uploader, cand_dur));
            }
            candidates.sort_by(|a, b| b.0.cmp(&a.0));
            for (score, cand, c_title, c_uploader, _c_dur) in candidates {
                if let Some(valid) = probe_and_validate_audio_stream(&cand, None).await {
                    crate::native_audio::log_audio(&format!(
                        "[TRACK_MATCH_DEBUG] YTDLP_SELECTED selected_title='{}' selected_channel='{}' confidence={} mime={}",
                        c_title.chars().take(70).collect::<String>(),
                        c_uploader.chars().take(40).collect::<String>(),
                        score,
                        valid.content_type
                    ));
                    return Ok::<ValidatedAudioStream, String>(valid);
                }
            }
            Err("No se encontró versión oficial original (solo covers o versiones alternativas)".to_string())
        }
    };

    // When a video_id is already known (and native Innertube already failed), try tv_embedded first
    let first_client = if is_direct_lookup {
        Some("youtube:player_client=tv_embedded,default")
    } else {
        None
    };
    let second_client = if is_direct_lookup {
        None
    } else {
        Some("youtube:player_client=tv_embedded,default")
    };

    let valid = match run_client(primary_ytdlp_arg.clone(), is_direct_lookup, first_client).await {
        Ok(winner) => winner,
        Err(e1) => {
            eprintln!(
                "[PLAYBACK_FAIL_DEBUG] primary ytdlp failed track='{} - {}' direct={} err={}",
                artist, title, is_direct_lookup, e1
            );
            match run_client(primary_ytdlp_arg, is_direct_lookup, second_client).await {
                Ok(fb) => fb,
                Err(e2) => {
                    if is_direct_lookup {
                        eprintln!(
                            "[PLAYBACK_FAIL_DEBUG] secondary ytdlp failed ({}), trying search fallback '{}'",
                            e2, search_ytdlp_arg
                        );
                        match run_client(search_ytdlp_arg, false, Some("youtube:player_client=tv_embedded,default")).await {
                            Ok(sf) => sf,
                            Err(e3) => {
                                if let Some(ref vid) = resolved_vid {
                                    if let Some(it) = resolve_parallel_innertube_or_piped(vid, target_secs).await {
                                        it
                                    } else {
                                        return Err(format!("No se encontró audio compatible para '{}' ({})", search_query, e3));
                                    }
                                } else {
                                    return Err(format!("No se encontró audio compatible para '{}' ({})", search_query, e3));
                                }
                            }
                        }
                    } else {
                        return Err(format!("No se encontró audio compatible para '{}' ({})", search_query, e2));
                    }
                }
            }
        }
    };

    {
        let mut cache = stream_cache().lock().await;
        if cache.len() > 100 {
            cache.clear();
        }
        cache.insert(cache_key, (valid.url.clone(), Instant::now()));
    }

    Ok(valid)
    }
}

/// Resuelve y valida con bytes reales (`bytes=0-65535`) el stream de audio para una pista,
/// devolviendo los primeros 64KB ya en RAM + el `Content-Type` real y su `User-Agent` exacto.
pub async fn fetch_track_cover_fast(artist: &str, title: &str) -> Option<String> {
    let clean_artist = artist
        .split(',')
        .next()
        .unwrap_or(artist)
        .split('&')
        .next()
        .unwrap_or(artist)
        .trim();
    let clean_title = title
        .split('(')
        .next()
        .unwrap_or(title)
        .split('[')
        .next()
        .unwrap_or(title)
        .trim();
    let clean_title = if clean_title.is_empty() { title.trim() } else { clean_title };
    let q = format!("{} {}", clean_artist, clean_title);
    let enc = urlencoding::encode(&q);
    let client = shared_http_client();

    let itunes_url = format!(
        "https://itunes.apple.com/search?term={}&media=music&entity=song&limit=1",
        enc
    );
    let deezer_url = format!(
        "https://api.deezer.com/search/track?q={}&limit=1",
        enc
    );

    let itunes_fut = async {
        let resp = client
            .get(&itunes_url)
            .timeout(Duration::from_millis(2800))
            .send()
            .await
            .ok()?;
        let val: Value = resp.json().await.ok()?;
        val.pointer("/results/0/artworkUrl100")
            .and_then(|v| v.as_str())
            .map(|s| s.replace("100x100bb", "1000x1000bb"))
    };

    let deezer_fut = async {
        let resp = client
            .get(&deezer_url)
            .timeout(Duration::from_millis(2800))
            .send()
            .await
            .ok()?;
        let val: Value = resp.json().await.ok()?;
        val.pointer("/data/0/album/cover_medium")
            .or_else(|| val.pointer("/data/0/album/cover"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    };

    let (r_it, r_dz) = tokio::join!(itunes_fut, deezer_fut);
    r_it.or(r_dz)
}

pub async fn resolve_validated_stream_for_track(
    uri: &str,
    artist: &str,
    title: &str,
    duration_ms: Option<u64>,
) -> Result<ValidatedAudioStream, String> {
    let t0 = Instant::now();
    let direct_vid = uri.strip_prefix("yt:video:").map(|id| id.trim().to_string());
    let search_query = sanitize_track_query(artist, title);
    let raw_key = direct_vid
        .as_ref()
        .map(|id| format!("https://www.youtube.com/watch?v={}", id))
        .unwrap_or_else(|| search_query.to_lowercase());
    let cache_key = format!("track_match_v4:{}", raw_key);

    // 0. Caché RAM pre-buffer (hover / viewport pre-cargado)
    let t_cache0 = Instant::now();
    if let Ok(mut g) = ram_prebuf_cache().lock() {
        if let Some((valid, ts)) = g.remove(&cache_key) {
            if ts.elapsed() < Duration::from_secs(300) {
                crate::native_audio::log_audio(&format!(
                    "[LOAD_PERF_DEBUG] phase=resolve track_id='{}' title='{}' normalized_search_query='{}' artist='{}' cache_hit=ram_prebuf t_cache_lookup_ms={} t_search_ms=0 t_resolve_stream_ms=0 resolver_used=ram_prebuf t_http_ttfb_ms=0 initial_buffer_bytes={} waited_for_full_file=false",
                    uri, title, search_query, artist, t_cache0.elapsed().as_millis(), valid.head_bytes.len()
                ));
                return Ok(valid);
            }
        }
    }

    // 1. Caché de URL en RAM y Disco (Nivel 2) + Caché de video_id en Disco (Nivel 1)
    let target_secs = duration_ms.filter(|&d| d > 0).map(|d| (d / 1000) as i64);
    let ram_cached_url = {
        let cache = stream_cache().lock().await;
        cache
            .get(&cache_key)
            .filter(|(_, ts)| ts.elapsed() < Duration::from_secs(1200))
            .map(|(u, _)| u.clone())
    };
    let disk_vid = direct_vid
        .clone()
        .or_else(|| lookup_cached_video_id(&cache_key, target_secs));
    let cached_url = ram_cached_url.or_else(|| {
        disk_vid
            .as_deref()
            .and_then(|vid| lookup_cached_stream_url(vid))
    });
    let t_cache_lookup_ms = t_cache0.elapsed().as_millis();
    if let Some(u) = cached_url {
        let t_probe0 = Instant::now();
        if let Some(mut valid) = probe_and_validate_audio_stream(&u, None).await {
            valid.video_id = disk_vid.clone();
            crate::native_audio::log_audio(&format!(
                "[LOAD_PERF_DEBUG] phase=resolve track_id='{}' title='{}' normalized_search_query='{}' artist='{}' cache_hit=url t_cache_lookup_ms={} t_search_ms=0 t_resolve_stream_ms=0 resolver_used=cache t_http_ttfb_ms={} initial_buffer_bytes={} waited_for_full_file=false",
                uri, title, search_query, artist, t_cache_lookup_ms, t_probe0.elapsed().as_millis(), valid.head_bytes.len()
            ));
            return Ok(valid);
        }
        invalidate_cached_stream(uri, artist, title).await;
        if let Some(ref vid) = disk_vid {
            evict_cached_stream_url(vid);
        }
    }

    // 2. Nivel 1 hit (video_id en disco) o Búsqueda rápida YTMusic (songs -> videos)
    let t_search0 = Instant::now();
    let mut cache_hit_kind = "none";
    let vid_opt = if let Some(vid) = disk_vid {
        cache_hit_kind = "video_id";
        Some(vid)
    } else {
        let found = match tokio::time::timeout(
            Duration::from_millis(3000),
            resolve_ytmusic_song_video_id(artist, title, target_secs),
        )
        .await
        {
            Ok(v) => v,
            Err(_) => {
                crate::native_audio::log_audio(&format!(
                    "[LOAD_PERF_DEBUG] phase=search_timeout track_id='{}' title='{}' t_search_ms={}",
                    uri,
                    title,
                    t_search0.elapsed().as_millis()
                ));
                None
            }
        };
        found
    };
    let t_search_ms = if cache_hit_kind == "video_id" {
        0
    } else {
        t_search0.elapsed().as_millis()
    };

    #[cfg(target_os = "android")]
    if let Some(ref vid) = vid_opt {
        let t_res0 = Instant::now();
        let native_res = tokio::time::timeout(
            Duration::from_millis(4000),
            resolve_parallel_innertube_or_piped(vid, target_secs),
        )
        .await;
        if let Ok(Some(valid)) = native_res {
            let t_resolve_ms = t_res0.elapsed().as_millis();
            let mut cache = stream_cache().lock().await;
            if cache.len() > 100 {
                cache.clear();
            }
            cache.insert(cache_key.clone(), (valid.url.clone(), Instant::now()));
            crate::native_audio::log_audio(&format!(
                "[LOAD_PERF_DEBUG] phase=resolve track_id='{}' title='{}' normalized_search_query='{}' artist='{}' cache_hit=none t_cache_lookup_ms={} t_search_ms={} t_resolve_stream_ms={} resolver_used=innertube_native initial_buffer_bytes={} waited_for_full_file=false t_total_resolve_ms={}",
                uri, title, search_query, artist, t_cache_lookup_ms, t_search_ms, t_resolve_ms, valid.head_bytes.len(), t0.elapsed().as_millis()
            ));
            return Ok(valid);
        }
    }

    // 3. Fallback a yt-dlp (11s max, reutilizando vid_opt y devolviendo ValidatedAudioStream sin doble probe)
    let vid_for_cache = vid_opt.clone();
    let direct_yt = direct_vid
        .as_ref()
        .map(|id| format!("https://www.youtube.com/watch?v={}", id));
    let t_yt0 = Instant::now();
    let ytdlp_res = tokio::time::timeout(
        Duration::from_millis(11000),
        resolve_stream_url_uncached(
            uri,
            artist,
            title,
            &search_query,
            &cache_key,
            direct_yt,
            duration_ms,
            vid_opt,
        ),
    )
    .await;
    let t_resolve_ms = t_yt0.elapsed().as_millis();
    match ytdlp_res {
        Ok(Ok(mut valid)) => {
            valid.video_id = vid_for_cache.clone();
            if let Some(vid) = vid_for_cache {
                store_cached_video_id(cache_key.clone(), vid.clone(), target_secs);
                store_cached_stream_url(vid, valid.url.clone(), valid.total_len);
            }
            crate::native_audio::log_audio(&format!(
                "[LOAD_PERF_DEBUG] phase=resolve track_id='{}' title='{}' artist='{}' cache_hit={} t_cache_lookup_ms={} t_search_ms={} t_resolve_stream_ms={} resolver_used=yt-dlp t_http_ttfb_ms={} initial_buffer_bytes={} t_total_resolve_ms={}",
                uri, title, artist, cache_hit_kind, t_cache_lookup_ms, t_search_ms, t_resolve_ms, t_resolve_ms, valid.head_bytes.len(), t0.elapsed().as_millis()
            ));
            Ok(valid)
        }
        Ok(Err(e)) => {
            crate::native_audio::log_audio(&format!(
                "[LOAD_PERF_DEBUG] phase=resolve_err track_id='{}' title='{}' t_search_ms={} t_resolve_stream_ms={} err='{}'",
                uri, title, t_search_ms, t_resolve_ms, e
            ));
            Err(format!("Fallo en resolución yt-dlp: {}", e))
        }
        Err(_) => {
            crate::native_audio::log_audio(&format!(
                "[LOAD_PERF_DEBUG] phase=ytdlp_phase_timeout track_id='{}' title='{}' t_search_ms={} t_resolve_stream_ms={}",
                uri, title, t_search_ms, t_resolve_ms
            ));
            Err(format!(
                "Tiempo de espera agotado en resolución yt-dlp (>11s) cargando '{}'",
                title
            ))
        }
    }
}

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

    // True parallel race across IOS + ANDROID_VR + Piped so one slow/blocked client never stalls startup
    let ios_fut = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header(reqwest::header::USER_AGENT, IOS_YT_UA)
        .header("X-YouTube-Client-Name", "5")
        .header("X-YouTube-Client-Version", "20.03.02")
        .timeout(Duration::from_millis(1400))
        .json(&ios_body)
        .send();

    let vr_fut = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header(reqwest::header::USER_AGENT, ANDROID_VR_UA)
        .header("X-YouTube-Client-Name", "28")
        .header("X-YouTube-Client-Version", "1.60.19")
        .timeout(Duration::from_millis(1400))
        .json(&vr_body)
        .send();

    let piped_fut = client
        .get(format!("https://api.piped.private.coffee/streams/{}", video_id))
        .timeout(Duration::from_millis(1400))
        .send();

    let (ios_res, vr_res, piped_res) = tokio::join!(ios_fut, vr_fut, piped_fut);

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
                    && !mime.starts_with("audio/mpeg")
                    && !mime.starts_with("audio/aac")
                {
                    continue;
                }
                let itag = fmt.get("itag").and_then(|v| v.as_u64()).unwrap_or(0);
                let br = (fmt.get("bitrate").and_then(|v| v.as_i64()).unwrap_or(0) / 1000) as i32;
                // Prioritize M4A/AAC (140/141) and MP3 for rodio/symphonia native playback
                let bonus = if itag == 141 {
                    900
                } else if itag == 140 {
                    800
                } else if mime.starts_with("audio/mp4") {
                    600
                } else {
                    300
                };
                out.push((br + bonus, u.to_string(), ua));
            }
        }
    };

    let mut ranked: Vec<(i32, String, &'static str)> = Vec::new();
    if let Ok(resp) = vr_res {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                parse_innertube(&val, ANDROID_VR_UA, &mut ranked);
            }
        }
    }
    if let Ok(resp) = ios_res {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                parse_innertube(&val, IOS_YT_UA, &mut ranked);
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
                        ranked.push((bonus, u.to_string(), DEFAULT_DESKTOP_UA));
                    }
                }
            }
        }
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0));
    ranked.dedup_by(|a, b| a.1 == b.1);
    for (_, url, ua) in ranked.into_iter().take(2) {
        if let Some(valid) = probe_and_validate_audio_stream(&url, Some(ua)).await {
            return Some(valid);
        }
    }
    None
}


#[derive(Debug, Clone)]
pub struct ResolvedTrackContext {
    pub track_id: String,
    pub artist_id: Option<String>,
    pub artist_name: String,
    pub album_id: Option<String>,
    pub album_title: String,
    pub album_cover: Option<String>,
    pub album_year: String,
    pub record_type: String,
    pub nb_tracks: usize,
    pub album_tracks: Vec<TrackInfo>,
}

static TRACK_CTX_CACHE: OnceLock<Mutex<HashMap<String, ResolvedTrackContext>>> = OnceLock::new();

pub async fn resolve_track_album_context(track: TrackInfo) -> Result<ResolvedTrackContext, String> {
    let primary_artist = track
        .artist
        .split([',', '&', ';'])
        .next()
        .unwrap_or(&track.artist)
        .split(" feat.")
        .next()
        .unwrap_or(&track.artist)
        .split(" ft.")
        .next()
        .unwrap_or(&track.artist)
        .trim()
        .to_string();
    let clean_title = strip_noise_brackets(&track.title);
    let cache_key = format!(
        "ctx_v1:{}|{}",
        normalize_match_text(&primary_artist),
        normalize_match_text(&clean_title)
    );
    {
        let cache = TRACK_CTX_CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().await;
        if let Some(hit) = cache.get(&cache_key) {
            return Ok(hit.clone());
        }
    }

    let q = format!("{} {}", primary_artist, clean_title);
    let search_url = format!(
        "https://api.deezer.com/search/track?q={}&limit=8",
        urlencoding::encode(&q)
    );
    let client = shared_http_client();
    let resp = client
        .get(&search_url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let val: Value = resp.json().await.map_err(|e| e.to_string())?;
    let arr = val
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| "Sin resultados en catálogo".to_string())?;

    let req_artist_tokens = extract_match_tokens(&primary_artist);
    let req_title_tokens = extract_match_tokens(&clean_title);

    let mut chosen: Option<&Value> = None;
    let mut best_score = i32::MIN;
    for item in arr {
        let t_str = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let a_str = item.pointer("/artist/name").and_then(|v| v.as_str()).unwrap_or("");
        let hay = format!("{} {}", t_str, a_str);
        if derived_rejection_reason(&q, &hay).is_some() {
            continue;
        }
        let norm_t = normalize_match_text(t_str);
        let norm_a = normalize_match_text(a_str);
        let t_hits = req_title_tokens.iter().filter(|tok| norm_t.contains(tok.as_str())).count() as i32;
        let a_hits = req_artist_tokens.iter().filter(|tok| norm_a.contains(tok.as_str())).count() as i32;
        if !req_artist_tokens.is_empty() && a_hits == 0 {
            continue;
        }
        if !req_title_tokens.is_empty() && t_hits == 0 {
            continue;
        }
        let sc = t_hits * 25 + a_hits * 30;
        if sc > best_score {
            best_score = sc;
            chosen = Some(item);
        }
    }

    let item = chosen.ok_or_else(|| "No se encontró álbum oficial coincidente".to_string())?;
    let artist_id = item
        .pointer("/artist/id")
        .and_then(|v| v.as_u64())
        .map(|id| id.to_string());
    let artist_name = item
        .pointer("/artist/name")
        .and_then(|v| v.as_str())
        .unwrap_or(&primary_artist)
        .to_string();
    let album_id = item
        .pointer("/album/id")
        .and_then(|v| v.as_u64())
        .map(|id| id.to_string());
    let mut album_title = item
        .pointer("/album/title")
        .and_then(|v| v.as_str())
        .unwrap_or(&track.album)
        .to_string();
    let mut album_cover = item
        .pointer("/album/cover_xl")
        .or_else(|| item.pointer("/album/cover_big"))
        .or_else(|| item.pointer("/album/cover_medium"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| track.cover_url.clone());
    let mut album_year = String::new();
    let mut record_type = "Sencillo".to_string();
    let mut nb_tracks = 1usize;
    let mut album_tracks = Vec::new();

    if let Some(ref aid) = album_id {
        let alb_url = format!("https://api.deezer.com/album/{}", aid);
        if let Ok(ar) = client.get(&alb_url).timeout(Duration::from_secs(6)).send().await {
            if let Ok(av) = ar.json::<Value>().await {
                if let Some(t) = av.get("title").and_then(|v| v.as_str()) {
                    if !t.trim().is_empty() {
                        album_title = t.to_string();
                    }
                }
                if let Some(c) = av
                    .get("cover_xl")
                    .or_else(|| av.get("cover_big"))
                    .and_then(|v| v.as_str())
                {
                    album_cover = Some(c.to_string());
                }
                album_year = av
                    .get("release_date")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .chars()
                    .take(4)
                    .collect();
                let rt = av.get("record_type").and_then(|v| v.as_str()).unwrap_or("album");
                record_type = match rt {
                    "single" => "Sencillo".to_string(),
                    "ep" => "EP".to_string(),
                    _ => "Álbum".to_string(),
                };
                nb_tracks = av.get("nb_tracks").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                if let Some(tarr) = av.pointer("/tracks/data").and_then(|v| v.as_array()) {
                    for t in tarr {
                        let tid = t.get("id").and_then(|v| v.as_u64()).map(|n| format!("dz_{}", n)).unwrap_or_default();
                        let ttitle = t.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        if ttitle.is_empty() {
                            continue;
                        }
                        let tartist = t.pointer("/artist/name").and_then(|v| v.as_str()).unwrap_or(&artist_name).to_string();
                        let tdur = t.get("duration").and_then(|v| v.as_u64()).unwrap_or(0) * 1000;
                        let artists = crate::models::parse_artists_fallback(&tartist, None);
                        album_tracks.push(TrackInfo {
                            id: tid,
                            uri: format!("ytsearch:{} {}", tartist, ttitle),
                            title: ttitle,
                            artist: tartist,
                            artists,
                            album: album_title.clone(),
                            duration_ms: tdur,
                            cover_url: album_cover.clone(),
                            source: "deezer_album".to_string(),
                            local_path: None,
                            explicit: t.get("explicit_lyrics").and_then(|v| v.as_bool()).unwrap_or(false),
                        });
                    }
                }
            }
        }
    }

    let ctx = ResolvedTrackContext {
        track_id: track.id,
        artist_id,
        artist_name,
        album_id,
        album_title,
        album_cover,
        album_year,
        record_type,
        nb_tracks,
        album_tracks,
    };
    {
        let mut cache = TRACK_CTX_CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().await;
        if cache.len() >= 120 {
            cache.clear();
        }
        cache.insert(cache_key, ctx.clone());
    }
    Ok(ctx)
}


fn parse_ytm_duration_ms(s: &str) -> u64 {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() == 2 {
        if let (Ok(m), Ok(sec)) = (parts[0].parse::<u64>(), parts[1].parse::<u64>()) {
            return (m * 60 + sec) * 1000;
        }
    } else if parts.len() == 3 {
        if let (Ok(h), Ok(m), Ok(sec)) = (
            parts[0].parse::<u64>(),
            parts[1].parse::<u64>(),
            parts[2].parse::<u64>(),
        ) {
            return (h * 3600 + m * 60 + sec) * 1000;
        }
    }
    0
}

fn collect_next_panel_tracks(v: &Value, out: &mut Vec<TrackInfo>) {
    match v {
        Value::Object(map) => {
            if let Some(renderer) = map.get("playlistPanelVideoRenderer") {
                let vid = renderer
                    .get("videoId")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let title = renderer
                    .pointer("/title/runs/0/text")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut artist_parts: Vec<String> = Vec::new();
                if let Some(runs) = renderer
                    .pointer("/longBylineText/runs")
                    .or_else(|| renderer.pointer("/shortBylineText/runs"))
                    .and_then(|x| x.as_array())
                {
                    for r in runs {
                        let is_artist_link = r
                            .pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
                            .and_then(|p| p.as_str())
                            .map(|p| p == "MUSIC_PAGE_TYPE_ARTIST")
                            .unwrap_or(false);
                        if let Some(t) = r.get("text").and_then(|x| x.as_str()) {
                            let tt = t.trim();
                            if is_artist_link && !tt.is_empty() {
                                artist_parts.push(tt.to_string());
                            }
                        }
                    }
                    if artist_parts.is_empty() {
                        if let Some(first_txt) = runs.first().and_then(|r| r.get("text")).and_then(|x| x.as_str()) {
                            let tt = first_txt.trim();
                            if !tt.is_empty() {
                                artist_parts.push(tt.to_string());
                            }
                        }
                    }
                }
                let artist = artist_parts.join(", ");
                let dur_txt = renderer
                    .pointer("/lengthText/runs/0/text")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let duration_ms = parse_ytm_duration_ms(dur_txt);
                let cover_url = renderer
                    .pointer("/thumbnail/thumbnails")
                    .and_then(|a| a.as_array())
                    .and_then(|a| a.last())
                    .and_then(|t| t.get("url"))
                    .and_then(|u| u.as_str())
                    .map(|s| s.to_string());

                if vid.len() == 11 && !title.is_empty() && !artist.is_empty() {
                    out.push(TrackInfo {
                        id: format!("yt_{}", vid),
                        uri: format!("yt:video:{}", vid),
                        title,
                        artist,
                        artists: Vec::new(),
                        album: String::new(),
                        duration_ms,
                        cover_url,
                        source: "innertube_radio".to_string(),
                        local_path: None,
                        explicit: false,
                    });
                }
            }
            for child in map.values() {
                collect_next_panel_tracks(child, out);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_next_panel_tracks(child, out);
            }
        }
        _ => {}
    }
}

fn shares_title_prefix(a: &str, b: &str) -> bool {
    let na = normalize_match_text(&strip_invisible_chars(a));
    let nb = normalize_match_text(&strip_invisible_chars(b));
    let wa: Vec<&str> = na.split_whitespace().collect();
    let wb: Vec<&str> = nb.split_whitespace().collect();
    if wa.len() >= 2 && wb.len() >= 2 && wa[0] == wb[0] && wa[1] == wb[1] {
        return true;
    }
    false
}

fn primary_artist_norm(artist: &str) -> String {
    let clean = strip_invisible_chars(artist);
    let p = clean
        .split([',', ';', '&'])
        .next()
        .unwrap_or(&clean)
        .split(" feat.")
        .next()
        .unwrap_or(&clean)
        .split(" ft.")
        .next()
        .unwrap_or(&clean)
        .trim();
    normalize_match_text(p)
}

pub async fn fetch_queue_recommendations(
    seed_track: &TrackInfo,
    fav_artists: &[String],
    source_context: &str,
) -> Vec<TrackInfo> {
    let seed_title_clean = strip_invisible_chars(&seed_track.title);
    let seed_artist_clean = strip_invisible_chars(&seed_track.artist);
    let seed_primary_norm = primary_artist_norm(&seed_artist_clean);
    let seed_title_norm = normalize_match_text(&strip_noise_brackets(&seed_title_clean));
    let seed_search_q = sanitize_track_query(&seed_artist_clean, &seed_title_clean);

    // Resolve seed video_id (cache first, never searching by title alone)
    let mut seed_vid = seed_track
        .uri
        .strip_prefix("yt:video:")
        .map(|s| s.trim().to_string())
        .or_else(|| {
            let cache_key = format!("track_match_v2:{}", seed_search_q.to_lowercase());
            let target_secs = if seed_track.duration_ms > 0 {
                Some((seed_track.duration_ms / 1000) as i64)
            } else {
                None
            };
            lookup_cached_video_id(&cache_key, target_secs)
        });

    if seed_vid.is_none() {
        let target_secs = if seed_track.duration_ms > 0 {
            Some((seed_track.duration_ms / 1000) as i64)
        } else {
            None
        };
        seed_vid = resolve_ytmusic_song_video_id(&seed_artist_clean, &seed_title_clean, target_secs).await;
    }

    let mut raw_candidates: Vec<(TrackInfo, bool)> = Vec::new(); // (track, from_trusted_radio_or_related)
    let mut provider_used = String::new();
    let mut query_sent = String::new();

    // Priority 1: Real YouTube Music RDAMVM radio (/youtubei/v1/next)
    if let Some(ref vid) = seed_vid {
        let playlist_id = format!("RDAMVM{}", vid);
        let body = serde_json::json!({
            "context": {
                "client": {
                    "clientName": "WEB_REMIX",
                    "clientVersion": "1.20241125.01.00",
                    "hl": "es",
                    "gl": "ES"
                }
            },
            "videoId": vid,
            "playlistId": playlist_id,
            "isAudioOnly": true,
            "enablePersistentPlaylistPanel": true
        });
        if let Ok(resp) = shared_http_client()
            .post("https://music.youtube.com/youtubei/v1/next?prettyPrint=false")
            .header("Origin", "https://music.youtube.com")
            .timeout(Duration::from_millis(2400))
            .json(&body)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    let mut parsed = Vec::new();
                    collect_next_panel_tracks(&val, &mut parsed);
                    if !parsed.is_empty() {
                        provider_used = "innertube_radio".to_string();
                        query_sent = playlist_id.clone();
                        for tr in parsed {
                            if tr.uri == format!("yt:video:{}", vid) {
                                continue;
                            }
                            raw_candidates.push((tr, true));
                        }
                    }
                }
            }
        }
    }

    // Priority 2: Deezer related artists + artist top + artist radio (when RDAMVM has < 14 tracks)
    if raw_candidates.len() < 14 {
        let mut artist_id: Option<String> = seed_track.artists.first().and_then(|a| a.id.clone());
        if artist_id.is_none() {
            if let Some(dz_tid) = seed_track.id.strip_prefix("dz_").or_else(|| seed_track.uri.strip_prefix("free:track:dz_")) {
                if let Ok(resp) = shared_http_client()
                    .get(format!("https://api.deezer.com/track/{}", dz_tid))
                    .timeout(Duration::from_millis(1600))
                    .send()
                    .await
                {
                    if let Ok(v) = resp.json::<Value>().await {
                        artist_id = v.pointer("/artist/id").and_then(|x| x.as_u64()).map(|n| n.to_string());
                    }
                }
            }
        }
        if artist_id.is_none() && !seed_artist_clean.is_empty() {
            let p_art = seed_artist_clean.split([',', ';', '&']).next().unwrap_or(&seed_artist_clean).trim();
            if let Ok(resp) = shared_http_client()
                .get(format!("https://api.deezer.com/search/artist?q={}&limit=3", urlencoding::encode(p_art)))
                .timeout(Duration::from_millis(1600))
                .send()
                .await
            {
                if let Ok(v) = resp.json::<Value>().await {
                    artist_id = v.pointer("/data/0/id").and_then(|x| x.as_u64()).map(|n| n.to_string());
                }
            }
        }

        if let Some(aid) = artist_id {
            if provider_used.is_empty() {
                provider_used = "deezer_related".to_string();
                query_sent = format!("/artist/{}/related+/top+/radio", aid);
            } else {
                provider_used.push_str("+deezer_related");
            }
            let rel_fut = shared_http_client()
                .get(format!("https://api.deezer.com/artist/{}/related?limit=8", aid))
                .timeout(Duration::from_millis(1600))
                .send();
            let top_fut = shared_http_client()
                .get(format!("https://api.deezer.com/artist/{}/top?limit=10", aid))
                .timeout(Duration::from_millis(1600))
                .send();
            let radio_fut = shared_http_client()
                .get(format!("https://api.deezer.com/artist/{}/radio?limit=15", aid))
                .timeout(Duration::from_millis(1600))
                .send();
            let (rel_r, top_r, rad_r) = tokio::join!(rel_fut, top_fut, radio_fut);

            let parse_dz_list = |v: &Value, src: &str| -> Vec<TrackInfo> {
                let mut out = Vec::new();
                if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                    for it in arr {
                        let Some(id) = it.get("id").and_then(|x| x.as_u64()) else { continue };
                        let title = it.get("title").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                        let artist = it.pointer("/artist/name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                        let dur_s = it.get("duration").and_then(|x| x.as_u64()).unwrap_or(0);
                        let cover = it.pointer("/album/cover_medium")
                            .or_else(|| it.pointer("/album/cover"))
                            .and_then(|x| x.as_str())
                            .map(|s| s.to_string());
                        let album = it.pointer("/album/title").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        if !title.is_empty() && !artist.is_empty() {
                            out.push(TrackInfo {
                                id: format!("dz_{}", id),
                                uri: format!("free:track:dz_{}", id),
                                title,
                                artist,
                                artists: Vec::new(),
                                album,
                                duration_ms: dur_s * 1000,
                                cover_url: cover,
                                source: src.to_string(),
                                local_path: None,
                                explicit: false,
                            });
                        }
                    }
                }
                out
            };

            let mut same_artist_tracks = Vec::new();
            if let Ok(resp) = top_r {
                if let Ok(v) = resp.json::<Value>().await {
                    same_artist_tracks = parse_dz_list(&v, "deezer_artist_top");
                }
            }
            let mut radio_tracks = Vec::new();
            if let Ok(resp) = rad_r {
                if let Ok(v) = resp.json::<Value>().await {
                    radio_tracks = parse_dz_list(&v, "deezer_artist_radio");
                }
            }
            let mut rel_tracks = Vec::new();
            if let Ok(resp) = rel_r {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                        let mut futs = Vec::new();
                        for rel in arr.iter().take(6) {
                            if let Some(rid) = rel.get("id").and_then(|x| x.as_u64()) {
                                futs.push(
                                    shared_http_client()
                                        .get(format!("https://api.deezer.com/artist/{}/top?limit=4", rid))
                                        .timeout(Duration::from_millis(1400))
                                        .send(),
                                );
                            }
                        }
                        let resps = futures_util::future::join_all(futs).await;
                        for r in resps {
                            if let Ok(resp) = r {
                                if let Ok(v2) = resp.json::<Value>().await {
                                    rel_tracks.extend(parse_dz_list(&v2, "deezer_related"));
                                }
                            }
                        }
                    }
                }
            }
            // Interleave: 1 same-artist every 3 related/radio tracks
            let mut si = 0;
            let mut ri = 0;
            let mut rdi = 0;
            while raw_candidates.len() < 36 && (ri < rel_tracks.len() || rdi < radio_tracks.len() || si < same_artist_tracks.len()) {
                for _ in 0..2 {
                    if ri < rel_tracks.len() {
                        raw_candidates.push((rel_tracks[ri].clone(), true));
                        ri += 1;
                    }
                }
                if rdi < radio_tracks.len() {
                    raw_candidates.push((radio_tracks[rdi].clone(), true));
                    rdi += 1;
                }
                if si < same_artist_tracks.len() {
                    raw_candidates.push((same_artist_tracks[si].clone(), true));
                    si += 1;
                }
            }
        }
    }

    // Priority 3: Safe fallback strictly by seed_artist or user's favorite_artists (NEVER by seed_title)
    if raw_candidates.len() < 6 {
        let p_art = seed_artist_clean
            .split([',', ';', '&'])
            .next()
            .unwrap_or(&seed_artist_clean)
            .trim()
            .to_string();
        if !p_art.is_empty() {
            if provider_used.is_empty() {
                provider_used = "seed_artist_fallback".to_string();
                query_sent = p_art.clone();
            }
            if let Ok(sr) = search_catalog(&p_art).await {
                for tr in sr.tracks {
                    raw_candidates.push((tr, false));
                }
            }
        }
        for fav in fav_artists.iter().take(2) {
            if let Ok(sr) = search_catalog(fav).await {
                for tr in sr.tracks.into_iter().take(4) {
                    raw_candidates.push((tr, false));
                }
            }
        }
    }

    // Filter: anti-homonym, derived-version guard, dedupe, and artist diversity caps
    let mut final_queue: Vec<TrackInfo> = Vec::with_capacity(25);
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut seen_keys: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut artist_counts: HashMap<String, usize> = HashMap::new();
    seen_ids.insert(seed_track.id.clone());
    seen_keys.insert((seed_title_norm.clone(), seed_primary_norm.clone()));

    for (tr, trusted) in raw_candidates {
        if final_queue.len() >= 25 {
            break;
        }
        let tr_title_clean = strip_invisible_chars(&tr.title);
        let tr_artist_clean = strip_invisible_chars(&tr.artist);
        let tr_title_norm = normalize_match_text(&strip_noise_brackets(&tr_title_clean));
        let tr_artist_norm = primary_artist_norm(&tr_artist_clean);

        if seen_ids.contains(&tr.id) || seen_keys.contains(&(tr_title_norm.clone(), tr_artist_norm.clone())) {
            continue;
        }
        let hay = format!("{} {}", tr_title_clean, tr_artist_clean);
        if derived_rejection_reason(&seed_search_q, &hay).is_some() {
            continue;
        }
        // Anti-homonym HARD guard: discard non-seed artists whose title matches seed_title or shares >= 2 leading words
        if tr_artist_norm != seed_primary_norm
            && (tr_title_norm == seed_title_norm || shares_title_prefix(&seed_title_clean, &tr_title_clean))
        {
            let _ = trusted;
            continue;
        }
        // Diversity cap: max 3 from seed_artist, max 2 per related artist
        let cap = if tr_artist_norm == seed_primary_norm { 3 } else { 2 };
        let cnt = artist_counts.get(&tr_artist_norm).copied().unwrap_or(0);
        if cnt >= cap {
            continue;
        }

        seen_ids.insert(tr.id.clone());
        seen_keys.insert((tr_title_norm, tr_artist_norm.clone()));
        *artist_counts.entry(tr_artist_norm).or_insert(0) += 1;
        final_queue.push(tr);
    }

    let first_5 = final_queue
        .iter()
        .take(5)
        .map(|t| format!("{} - {}", t.title, t.artist))
        .collect::<Vec<_>>()
        .join(" | ");
    crate::native_audio::log_audio(&format!(
        "[QUEUE_RECOMMEND_DEBUG] seed_track_id='{}' seed_title='{}' seed_artist='{}' seed_video_id={:?} source_context={} provider_called={} query_sent='{}' count={} first_5='{}'",
        seed_track.id,
        seed_track.title,
        seed_track.artist,
        seed_vid,
        source_context,
        provider_used,
        query_sent,
        final_queue.len(),
        first_5
    ));

    final_queue
}

pub fn is_suspicious_non_album_cover(url: &str) -> bool {
    let u = url.trim().to_lowercase();
    if u.is_empty() || u == "none" {
        return true;
    }
    u.contains("i.ytimg.com")
        || u.contains("yt3.ggpht.com")
        || u.contains("yt3.googleusercontent.com")
        || u.contains("lh3.googleusercontent.com")
        || u.contains("dzcdn.net/images/artist/")
        || u.contains("/artist/")
}

pub async fn resolve_official_album_cover(artist: &str, title: &str) -> Option<(String, &'static str)> {
    let clean_art = artist
        .split(&[',', '&', ';'][..])
        .next()
        .unwrap_or(artist)
        .trim();
    let clean_tit = title
        .replace('\u{2060}', "")
        .replace('\u{200B}', "")
        .replace('\u{FEFF}', "")
        .trim()
        .to_string();
    if clean_tit.is_empty() {
        return None;
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .ok()?;

    // 1. Deezer track search -> album.cover_xl / cover_big
    let dz_q = format!("artist:\"{}\" track:\"{}\"", clean_art, clean_tit);
    let dz_url = format!(
        "https://api.deezer.com/search?q={}&limit=5",
        urlencoding::encode(&dz_q)
    );
    if let Ok(resp) = client.get(&dz_url).send().await {
        if let Ok(v) = resp.json::<serde_json::Value>().await {
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                for item in arr {
                    let cov = item
                        .pointer("/album/cover_xl")
                        .or_else(|| item.pointer("/album/cover_big"))
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .trim();
                    if !cov.is_empty() && !is_suspicious_non_album_cover(cov) {
                        return Some((cov.to_string(), "deezer_album"));
                    }
                }
            }
        }
    }

    // 2. Fallback: iTunes 600x600bb official artwork
    let it_q = format!("{} {}", clean_art, clean_tit);
    let it_url = format!(
        "https://itunes.apple.com/search?term={}&entity=song&limit=3",
        urlencoding::encode(&it_q)
    );
    if let Ok(resp) = client.get(&it_url).send().await {
        if let Ok(v) = resp.json::<serde_json::Value>().await {
            if let Some(arr) = v.get("results").and_then(|d| d.as_array()) {
                for item in arr {
                    if let Some(art100) = item.get("artworkUrl100").and_then(|c| c.as_str()) {
                        let hd = art100.replace("100x100bb", "600x600bb");
                        if !hd.is_empty() {
                            return Some((hd, "itunes_600"));
                        }
                    }
                }
            }
        }
    }

    None
}

pub async fn search_ytm_playlists(
    query: &str,
    max_playlists: usize,
    max_tracks: usize,
) -> Vec<TrackInfo> {
    fn collect_browse_ids(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                if let Some(bid) = v
                    .pointer("/navigationEndpoint/browseEndpoint/browseId")
                    .and_then(|x| x.as_str())
                {
                    if bid.starts_with("VL") && !out.contains(&bid.to_string()) {
                        out.push(bid.to_string());
                    }
                }
                for child in map.values() {
                    collect_browse_ids(child, out);
                }
            }
            Value::Array(arr) => {
                for child in arr {
                    collect_browse_ids(child, out);
                }
            }
            _ => {}
        }
    }

    fn collect_playlist_tracks(v: &Value, out: &mut Vec<TrackInfo>, limit: usize) {
        if out.len() >= limit {
            return;
        }
        match v {
            Value::Object(map) => {
                if let Some(item) = map.get("musicResponsiveListItemRenderer") {
                    let vid = item
                        .pointer("/playlistItemData/videoId")
                        .or_else(|| item.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim();
                    if vid.len() == 11 {
                        let cols = item.get("flexColumns").and_then(|x| x.as_array());
                        let title = cols
                            .and_then(|c| c.first())
                            .and_then(|c0| c0.pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs/0/text"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let mut artist_parts: Vec<String> = Vec::new();
                        if let Some(runs) = cols
                            .and_then(|c| c.get(1))
                            .and_then(|c1| c1.pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs"))
                            .and_then(|x| x.as_array())
                        {
                            for r in runs {
                                let txt = r.get("text").and_then(|x| x.as_str()).unwrap_or("").trim();
                                let is_artist = r
                                    .pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
                                    .and_then(|x| x.as_str())
                                    .map(|p| p.contains("ARTIST"))
                                    .unwrap_or(false);
                                if is_artist && !txt.is_empty() && !artist_parts.iter().any(|p| p == txt) {
                                    artist_parts.push(txt.to_string());
                                }
                            }
                            if artist_parts.is_empty() {
                                if let Some(first_txt) = runs.first().and_then(|r| r.get("text")).and_then(|x| x.as_str()) {
                                    let t = first_txt.trim();
                                    if !t.is_empty() && !t.eq_ignore_ascii_case("song") && !t.eq_ignore_ascii_case("canción") {
                                        artist_parts.push(t.to_string());
                                    }
                                }
                            }
                        }
                        let artist = artist_parts.join(", ");
                        let cover_url = item
                            .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                            .and_then(|a| a.as_array())
                            .and_then(|a| a.last())
                            .and_then(|t| t.get("url"))
                            .and_then(|u| u.as_str())
                            .map(|s| s.to_string());
                        let dur_txt = item
                            .pointer("/fixedColumns/0/musicResponsiveListItemFixedColumnRenderer/text/runs/0/text")
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        let duration_ms = parse_ytm_duration_ms(dur_txt);
                        if !title.is_empty() && !artist.is_empty() {
                            out.push(TrackInfo {
                                id: format!("yt_{}", vid),
                                uri: format!("yt:video:{}", vid),
                                title,
                                artist,
                                artists: Vec::new(),
                                album: String::new(),
                                duration_ms,
                                cover_url,
                                source: "innertube_playlist".to_string(),
                                local_path: None,
                                explicit: false,
                            });
                        }
                    }
                }
                for child in map.values() {
                    if out.len() >= limit {
                        break;
                    }
                    collect_playlist_tracks(child, out, limit);
                }
            }
            Value::Array(arr) => {
                for child in arr {
                    if out.len() >= limit {
                        break;
                    }
                    collect_playlist_tracks(child, out, limit);
                }
            }
            _ => {}
        }
    }

    let client = shared_http_client();
    let search_body = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB_REMIX",
                "clientVersion": "1.20241125.01.00"
            }
        },
        "query": query,
        "params": "EgWKAQIoAWoKEAkQBRAKEAMQBA%3D%3D"
    });
    let resp = match client
        .post("https://music.youtube.com/youtubei/v1/search?prettyPrint=false")
        .header("Origin", "https://music.youtube.com")
        .timeout(Duration::from_millis(1800))
        .json(&search_body)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return Vec::new(),
    };
    let Ok(val) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let mut browse_ids = Vec::new();
    collect_browse_ids(&val, &mut browse_ids);
    browse_ids.truncate(max_playlists.max(1));

    let mut out = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for bid in browse_ids {
        if out.len() >= max_tracks {
            break;
        }
        let browse_body = serde_json::json!({
            "context": {
                "client": {
                    "clientName": "WEB_REMIX",
                    "clientVersion": "1.20241125.01.00"
                }
            },
            "browseId": bid
        });
        if let Ok(br) = client
            .post("https://music.youtube.com/youtubei/v1/browse?prettyPrint=false")
            .header("Origin", "https://music.youtube.com")
            .timeout(Duration::from_millis(1800))
            .json(&browse_body)
            .send()
            .await
        {
            if br.status().is_success() {
                if let Ok(bval) = br.json::<Value>().await {
                    let mut raw = Vec::new();
                    collect_playlist_tracks(&bval, &mut raw, max_tracks);
                    for t in raw {
                        if seen_ids.insert(t.id.clone()) {
                            out.push(t);
                            if out.len() >= max_tracks {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    out
}
