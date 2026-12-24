use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WallpaperItem {
    pub id: String,
    pub title: String,
    pub wallpaper_type: String, // "scene" | "video" | "web" | "application" | "other"
    pub folder_path: String,
    pub file_path: String,
    pub preview_path: Option<String>,
    pub animated_preview_path: Option<String>,
    pub tags: Vec<String>,
    pub description: String,
    pub scheme_color: Option<String>, // "#RRGGBB"
    pub is_workshop: bool,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WallpaperEngineStatus {
    pub installed: bool,
    pub running: bool,
    pub install_dir: Option<String>,
    pub exe_path: Option<String>,
    pub active_profile: Option<String>,
    pub active_wallpaper: Option<WallpaperItem>,
    pub active_monitors: Vec<MonitorWallpaper>,
    pub total_wallpapers: usize,
    pub live_capture_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorWallpaper {
    pub monitor_id: String,
    pub file_path: String,
    pub wallpaper: Option<WallpaperItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundMode {
    SyncWallpaperEngine,
    IndependentWallpaper,
    CustomFile,
    AmbientGlass,
}

impl Default for BackgroundMode {
    fn default() -> Self {
        Self::SyncWallpaperEngine
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WallpaperSettings {
    pub mode: BackgroundMode,
    pub selected_wallpaper_id: Option<String>,
    pub custom_file_path: Option<String>,
    pub custom_file_kind: Option<String>, // "video" | "image"
    pub prefer_live_capture_for_scenes: bool,
    pub blur_px: f32,
    pub dim_opacity: f32,
    pub ambient_tint: f32,
    pub subtle_motion: bool,
    pub monitor_index: usize,
}

impl Default for WallpaperSettings {
    fn default() -> Self {
        Self {
            mode: BackgroundMode::AmbientGlass,
            selected_wallpaper_id: None,
            custom_file_path: None,
            custom_file_kind: None,
            prefer_live_capture_for_scenes: true,
            blur_px: 14.0,
            dim_opacity: 0.44,
            ambient_tint: 0.32,
            subtle_motion: true,
            monitor_index: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpotifyTokens {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_epoch: u64,
    pub user_display_name: Option<String>,
    pub user_product: Option<String>,
    #[serde(default)]
    pub has_streaming_scope: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SoloistStatus {
    pub installed: bool,
    pub running: bool,
    pub paired: bool,
    pub is_active: bool,
    pub device_name: String,
    pub exe_path: Option<String>,
    pub ws_port: Option<u16>,
    pub stream_quality: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub wallpaper: WallpaperSettings,
    pub spotify_client_id: String,
    #[serde(default)]
    pub spotify_client_secret: String,
    #[serde(default = "default_redirect_uri")]
    pub spotify_redirect_uri: String,
    #[serde(default)]
    pub soloist_api_key: String,
    #[serde(default)]
    pub soloist_exe_path: String,
    #[serde(default)]
    pub playback_engine: String, // "soloist" | "builtin" | ""
    pub local_music_dirs: Vec<String>,
    pub eq_enabled: bool,
    pub eq_preset: String,
    pub eq_bands: Vec<f32>,
    pub visualizer_style: String, // "bars" | "wave" | "halo" | "off"
    pub sidebar_collapsed: bool,
    #[serde(default = "default_true")]
    pub liquid_glass_enabled: bool,
    #[serde(default)]
    pub discord_client_id: String,
}

fn default_true() -> bool {
    true
}

fn default_redirect_uri() -> String {
    crate::spotify_api::OAUTH_REDIRECT_URI.to_string()
}

impl Default for AppSettings {
    fn default() -> Self {
        let mut dirs_vec = Vec::new();
        if let Some(audio_dir) = dirs::audio_dir() {
            if audio_dir.exists() {
                dirs_vec.push(audio_dir.to_string_lossy().to_string());
            }
        }
        Self {
            wallpaper: WallpaperSettings::default(),
            spotify_client_id: String::new(),
            spotify_client_secret: String::new(),
            spotify_redirect_uri: default_redirect_uri(),
            soloist_api_key: String::new(),
            soloist_exe_path: String::new(),
            playback_engine: String::new(),
            local_music_dirs: dirs_vec,
            eq_enabled: false,
            eq_preset: "Flat".to_string(),
            eq_bands: vec![0.0; 10],
            visualizer_style: "bars".to_string(),
            sidebar_collapsed: false,
            liquid_glass_enabled: true,
            discord_client_id: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Default for RgbColor {
    fn default() -> Self {
        // Neutral charcoal/graphite hsl(220, 10%, 13%) — never green on dark/white/grey covers
        Self {
            r: 30,
            g: 32,
            b: 37,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtistRef {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
}

const INDIVISIBLE_ARTISTS: &[&str] = &[
    "tyler, the creator",
    "earth, wind & fire",
    "crosby, stills & nash",
    "crosby, stills, nash & young",
    "simon & garfunkel",
    "hall & oates",
    "florence + the machine",
    "marcus mumford & sons",
    "mumford & sons",
    "above & beyond",
    "chloe x halle",
    "rae sremmurd",
];

pub fn parse_artists_fallback(raw: &str, primary_id: Option<String>) -> Vec<ArtistRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let lower = trimmed.to_lowercase();
    if INDIVISIBLE_ARTISTS.iter().any(|k| lower == *k) {
        return vec![ArtistRef {
            id: primary_id,
            name: trimmed.to_string(),
        }];
    }
    let mut normalized = trimmed.to_string();
    for marker in [" feat. ", " ft. ", " feat ", " ft ", " with ", " & ", " x "] {
        if normalized.to_lowercase().contains(marker) {
            let re_parts: Vec<String> = normalized
                .split(marker)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if re_parts.len() > 1 {
                normalized = re_parts.join(", ");
            }
        }
    }
    let mut out: Vec<ArtistRef> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (idx, part) in normalized.split(',').enumerate() {
        let name = part.trim();
        if name.is_empty() {
            continue;
        }
        let key = name.to_lowercase();
        if seen.insert(key) {
            out.push(ArtistRef {
                id: if idx == 0 { primary_id.clone() } else { None },
                name: name.to_string(),
            });
        }
    }
    if out.is_empty() {
        out.push(ArtistRef {
            id: primary_id,
            name: trimmed.to_string(),
        });
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackInfo {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub artists: Vec<ArtistRef>,
    pub album: String,
    pub duration_ms: u64,
    pub cover_url: Option<String>,
    pub source: String, // "spotify_api" | "smtc" | "local" | "demo"
    pub local_path: Option<String>,
    pub explicit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NowPlayingState {
    pub is_playing: bool,
    pub source: String, // "spotify_api" | "smtc" | "local" | "none"
    pub track: Option<TrackInfo>,
    pub progress_ms: u64,
    pub duration_ms: u64,
    pub volume_percent: u8,
    pub shuffle: bool,
    pub repeat_mode: String, // "off" | "context" | "track"
    pub is_liked: bool,
    pub device_name: Option<String>,
    pub accent_color: RgbColor,
    pub smtc_app_name: Option<String>,
}

impl Default for NowPlayingState {
    fn default() -> Self {
        Self {
            is_playing: false,
            source: "none".to_string(),
            track: None,
            progress_ms: 0,
            duration_ms: 0,
            volume_percent: 80,
            shuffle: false,
            repeat_mode: "off".to_string(),
            is_liked: false,
            device_name: None,
            accent_color: RgbColor::default(),
            smtc_app_name: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistSummary {
    pub id: String,
    pub uri: String,
    pub name: String,
    pub description: String,
    pub cover_url: Option<String>,
    pub track_count: u32,
    pub owner: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResults {
    pub tracks: Vec<TrackInfo>,
    pub playlists: Vec<PlaylistSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectDevice {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub is_active: bool,
    pub volume_percent: u8,
    pub is_restricted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueState {
    pub currently_playing: Option<TrackInfo>,
    pub queue: Vec<TrackInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricWord {
    pub time_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
    #[serde(default)]
    pub words: Vec<LyricWord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricsResponse {
    pub track_name: String,
    pub artist_name: String,
    pub synced: bool,
    pub instrumental: bool,
    pub lines: Vec<LyricLine>,
    pub plain_lyrics: Option<String>,
    pub source: String,
    #[serde(default)]
    pub lrc_offset_tag_ms: i64,
    #[serde(default)]
    pub duration_sec: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapInfo {
    pub media_server_port: u16,
    pub settings: AppSettings,
    pub spotify_connected: bool,
    pub spotify_user: Option<String>,
    pub spotify_product: Option<String>,
    pub oauth_redirect_uri: String,
    pub needs_streaming_reauth: bool,
    pub builtin_ready: bool,
    pub soloist_status: SoloistStatus,
}
