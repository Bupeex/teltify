#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod backend;
mod icons;
mod native_audio;
mod theme;
mod visualizer;

pub use backend::config;
pub use backend::models;

pub mod spotify_api {
    pub const OAUTH_REDIRECT_URI: &str = "http://127.0.0.1:8888/callback";
}

use std::collections::HashMap;
use std::time::{Duration, Instant};

use backend::free_stream::{self, ArtistProfile, ArtistSummary};
use backend::lyrics;
use backend::models::{LyricsResponse, SearchResults, TrackInfo};
use iced::alignment::Vertical;
use iced::border::Radius;
use iced::keyboard;
use iced::widget::{
    button, column, container, image as iced_image, row, scrollable, slider, stack, text,
    text_input, vertical_slider, Space,
};
use iced::window;
use iced::{Alignment, Background, Border, Color, Element, Length, Size, Subscription, Task};
use native_audio::{DspParams, NativeAudioEngine, SpatialEffect};
use theme::{
    accent_slider_style, card_style, ghost_btn_style, glass_panel_style, nav_btn_style,
    pill_btn_style, preset_btn_style, search_input_style, AppearanceMode, NeonPreset, UiTheme,
    VisualizerStyle,
};

const LOGO_BYTES: &[u8] = include_bytes!("../assets/128x128.png");

#[cfg(target_os = "windows")]
fn trim_working_set() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(not(target_os = "windows"))]
fn trim_working_set() {}

fn load_window_icon() -> Option<window::Icon> {
    let img = image::load_from_memory(LOGO_BYTES).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    window::icon::from_rgba(img.into_raw(), w, h).ok()
}

const RUST_VERSION: &str = "1.0.0";
const RUST_LATEST_JSON: &str =
    "https://github.com/alamonazaret439-sketch/Teltify-Releases/releases/download/rust-v1.0.0/latest-rust.json";

#[cfg(target_os = "windows")]
fn local_date_and_time() -> (String, String) {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st = unsafe { GetLocalTime() };
    let weekdays = ["Domingo", "Lunes", "Martes", "Miércoles", "Jueves", "Viernes", "Sábado"];
    let months = [
        "enero", "febrero", "marzo", "abril", "mayo", "junio",
        "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre",
    ];
    let wd = weekdays.get(st.wDayOfWeek as usize).copied().unwrap_or("Hoy");
    let mo = months
        .get((st.wMonth.saturating_sub(1)) as usize)
        .copied()
        .unwrap_or("");
    (
        format!("{}, {} de {}", wd, st.wDay, mo),
        format!("{:02}:{:02}", st.wHour, st.wMinute),
    )
}

#[cfg(not(target_os = "windows"))]
fn local_date_and_time() -> (String, String) {
    ("Hoy".to_string(), "00:00".to_string())
}

fn split_artists_list(artist_str: &str) -> Vec<String> {
    let mut normalized = artist_str
        .replace(" feat. ", ",")
        .replace(" ft. ", ",")
        .replace(" FEAT. ", ",")
        .replace(" FT. ", ",")
        .replace(" & ", ",")
        .replace(" x ", ",")
        .replace(';', ",");
    if normalized.trim().is_empty() {
        normalized = "Desconocido".to_string();
    }
    let mut out = Vec::new();
    for part in normalized.split(',') {
        let clean = part.trim();
        if !clean.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(clean)) {
            out.push(clean.to_string());
        }
    }
    if out.is_empty() {
        out.push(artist_str.trim().to_string());
    }
    out
}

fn main() -> iced::Result {
    iced::application(
        TeltifyNative::title,
        TeltifyNative::update,
        TeltifyNative::view,
    )
    .subscription(TeltifyNative::subscription)
    .theme(TeltifyNative::iced_theme)
    .window(window::Settings {
        size: Size::new(1280.0, 820.0),
        min_size: Some(Size::new(940.0, 640.0)),
        decorations: false,
        transparent: true,
        icon: load_window_icon(),
        ..Default::default()
    })
    .run_with(TeltifyNative::new)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NavTab {
    Home,
    NowPlaying,
    Search,
    Gems,
    Library,
    Artist,
    Wallpapers,
    Equalizer,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LyricsFontStyle {
    SfPro,
    Rounded,
    EditorialSerif,
    Condensed,
    Monospace,
}

impl LyricsFontStyle {
    fn label(self) -> &'static str {
        match self {
            Self::SfPro => "Apple SF Pro",
            Self::Rounded => "Redondeada",
            Self::EditorialSerif => "Editorial Serif",
            Self::Condensed => "Display Condensada",
            Self::Monospace => "Monoespaciada",
        }
    }
    const ALL: &'static [LyricsFontStyle] = &[
        Self::SfPro,
        Self::Rounded,
        Self::EditorialSerif,
        Self::Condensed,
        Self::Monospace,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EqPreset {
    Flat,
    BassBoost,
    BassExtreme,
    SubBassClub,
    UrbanoTrap,
    WarmGlass,
    Electronic,
    VocalClarity,
    LateNight,
}

impl EqPreset {
    fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::BassBoost => "Bass Boost",
            Self::BassExtreme => "Bass Extreme",
            Self::SubBassClub => "Sub-Bass Club",
            Self::UrbanoTrap => "Urbano / Trap",
            Self::WarmGlass => "Warm Glass",
            Self::Electronic => "Electronic",
            Self::VocalClarity => "Vocal Clarity",
            Self::LateNight => "Late Night",
        }
    }
    fn bands(self) -> [f32; 10] {
        match self {
            Self::Flat => [0.0; 10],
            Self::BassBoost => [5.0, 4.5, 3.0, 1.5, 0.0, 0.0, 0.5, 1.0, 1.0, 0.5],
            Self::BassExtreme => [8.0, 7.0, 5.0, 2.0, -1.0, -1.0, 0.5, 1.5, 2.0, 1.5],
            Self::SubBassClub => [9.0, 6.5, 3.0, 0.5, -1.0, 0.0, 1.5, 2.5, 3.0, 2.0],
            Self::UrbanoTrap => [6.0, 5.5, 3.0, 0.0, -1.5, 1.0, 2.5, 3.0, 2.5, 1.5],
            Self::WarmGlass => [2.5, 2.0, 1.5, 1.0, 0.5, 0.0, -0.5, -1.0, -1.5, -2.0],
            Self::Electronic => [4.5, 3.5, 1.0, -1.0, -1.5, 0.5, 2.0, 3.5, 4.0, 3.5],
            Self::VocalClarity => [-2.0, -1.5, -1.0, 1.0, 2.5, 4.0, 4.5, 3.0, 1.5, 0.5],
            Self::LateNight => [-3.0, -1.0, 1.0, 2.0, 1.5, 1.0, 0.5, -1.0, -2.0, -3.0],
        }
    }
    const ALL: &'static [EqPreset] = &[
        Self::Flat,
        Self::BassBoost,
        Self::BassExtreme,
        Self::SubBassClub,
        Self::UrbanoTrap,
        Self::WarmGlass,
        Self::Electronic,
        Self::VocalClarity,
        Self::LateNight,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlaybackSpeedMode {
    Normal,
    SpeedUp,
    SlowedReverb,
}

impl PlaybackSpeedMode {
    fn label(self) -> &'static str {
        match self {
            Self::Normal => "1.0x",
            Self::SpeedUp => "1.15x Speed",
            Self::SlowedReverb => "0.85x Reverb",
        }
    }
    fn next(self) -> Self {
        match self {
            Self::Normal => Self::SpeedUp,
            Self::SpeedUp => Self::SlowedReverb,
            Self::SlowedReverb => Self::Normal,
        }
    }
    fn rate(self) -> f32 {
        match self {
            Self::Normal => 1.0,
            Self::SpeedUp => 1.15,
            Self::SlowedReverb => 0.85,
        }
    }
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    Nav(NavTab),
    SearchInput(String),
    SubmitSearch,
    SearchDone(Result<(SearchResults, Vec<ArtistSummary>), String>),
    HomeLoaded(Result<SearchResults, String>),
    PlayTrack(TrackInfo, Vec<TrackInfo>),
    PlayResolved(u64, Result<(), String>),
    TogglePlay,
    PrevTrack,
    NextTrack,
    SeekChanged(f32),
    SeekReleased,
    SeekToMs(u64),
    VolumeChanged(f32),
    ToggleShuffle,
    CycleRepeat,
    ToggleLike(TrackInfo),
    OpenArtist(Option<String>, String),
    ArtistLoaded(Result<ArtistProfile, String>),
    LyricsLoaded(String, Option<LyricsResponse>),
    CoverLoaded(String, Vec<u8>),
    AccentLoaded(String, Color),
    RefreshGems,
    GemsLoaded(Vec<TrackInfo>),
    SetAppearance(AppearanceMode),
    ToggleNeon(bool),
    SetNeonPreset(NeonPreset),
    ToggleUltraTransparent(bool),
    SetVisualizerStyle(VisualizerStyle),
    ToggleQueue,
    ToggleFullscreenLyrics(bool),
    KeyPressed(keyboard::Key),
    ToggleEq(bool),
    SetEqPreset(EqPreset),
    SetEqBand(usize, f32),
    ResetEq,
    SetPreamp(f32),
    SetBassBoost(f32),
    ToggleInstrumental(bool),
    SetSpatial(SpatialEffect),
    SetCrossfade(f32),
    ToggleGapless(bool),
    ToggleAutomix(bool),
    SetLyricsFont(LyricsFontStyle),
    ToggleArtistPicker,
    ToggleFavArtist(String),
    SetHotkey(String),
    SetWallpaperMode(u8),
    SetWallpaperBlur(f32),
    SetWallpaperDim(f32),
    SetWallpaperTint(f32),
    SetWallpaperFilter(u8),
    CycleSpeedMode,
    TogglePatchNotes(bool),
    CheckUpdates,
    UpdateChecked(String),
    OpenUrl(String),
    DragWindow,
    MinimizeWindow,
    MaximizeWindow,
    CloseWindow,
    Noop,
}

struct TeltifyNative {
    audio: NativeAudioEngine,
    tab: NavTab,
    ui: UiTheme,
    visualizer_style: VisualizerStyle,
    search_query: String,
    searching: bool,
    search_results: SearchResults,
    search_artists: Vec<ArtistSummary>,
    home_tracks: Vec<TrackInfo>,
    home_loading: bool,
    gems_tracks: Vec<TrackInfo>,
    gems_loading: bool,
    liked_tracks: Vec<TrackInfo>,
    recent_tracks: Vec<TrackInfo>,
    queue: Vec<TrackInfo>,
    history: Vec<TrackInfo>,
    active_track: Option<TrackInfo>,
    active_artist: Option<ArtistProfile>,
    artist_loading: bool,
    lyrics: Option<LyricsResponse>,
    lyrics_loading: bool,
    covers: HashMap<String, iced_image::Handle>,
    blurred_covers: HashMap<String, iced_image::Handle>,
    pending_covers: HashMap<String, bool>,
    logo_handle: iced_image::Handle,
    queue_open: bool,
    fullscreen_lyrics: bool,
    last_trim: Instant,
    dsp: DspParams,
    eq_preset: EqPreset,
    crossfade_sec: u8,
    gapless_enabled: bool,
    automix_enabled: bool,
    lyrics_font: LyricsFontStyle,
    fav_artists: Vec<String>,
    artist_picker_open: bool,
    hotkey_label: String,
    wallpaper_mode: u8,
    wallpaper_blur: f32,
    wallpaper_dim: f32,
    wallpaper_tint: f32,
    wallpaper_filter: u8,
    speed_mode: PlaybackSpeedMode,
    lyrics_scroll_id: scrollable::Id,
    last_scrolled_lyric: Option<usize>,
    patch_notes_open: bool,
    update_status: Option<String>,
    cover_motion_phase: f32,
    is_playing: bool,
    is_resolving: bool,
    play_seq: u64,
    pos_ms: u64,
    duration_ms: u64,
    seeking_ms: Option<f32>,
    volume_pct: f32,
    shuffle: bool,
    repeat_one: bool,
    spectrum: [f32; 32],
    status_toast: Option<String>,
}

impl TeltifyNative {
    fn new() -> (Self, Task<Message>) {
        let app = Self {
            audio: NativeAudioEngine::new(),
            tab: NavTab::Home,
            ui: UiTheme::default(),
            visualizer_style: VisualizerStyle::Bars,
            search_query: String::new(),
            searching: false,
            search_results: SearchResults {
                tracks: Vec::new(),
                playlists: Vec::new(),
            },
            search_artists: Vec::new(),
            home_tracks: Vec::new(),
            home_loading: true,
            gems_tracks: Vec::new(),
            gems_loading: false,
            liked_tracks: Vec::new(),
            recent_tracks: Vec::new(),
            queue: Vec::new(),
            history: Vec::new(),
            active_track: None,
            active_artist: None,
            artist_loading: false,
            lyrics: None,
            lyrics_loading: false,
            covers: HashMap::new(),
            blurred_covers: HashMap::new(),
            pending_covers: HashMap::new(),
            logo_handle: iced_image::Handle::from_bytes(LOGO_BYTES),
            queue_open: false,
            fullscreen_lyrics: false,
            last_trim: Instant::now(),
            dsp: DspParams::default(),
            eq_preset: EqPreset::LateNight,
            crossfade_sec: 0,
            gapless_enabled: true,
            automix_enabled: false,
            lyrics_font: LyricsFontStyle::SfPro,
            fav_artists: vec!["Quevedo".into(), "Omar Courtz".into(), "Bad Bunny".into()],
            artist_picker_open: false,
            hotkey_label: "Semicolon".into(),
            wallpaper_mode: 3,
            wallpaper_blur: 8.0,
            wallpaper_dim: 36.0,
            wallpaper_tint: 80.0,
            wallpaper_filter: 0,
            speed_mode: PlaybackSpeedMode::Normal,
            lyrics_scroll_id: scrollable::Id::unique(),
            last_scrolled_lyric: None,
            patch_notes_open: false,
            update_status: None,
            cover_motion_phase: 0.0,
            is_playing: false,
            is_resolving: false,
            play_seq: 0,
            pos_ms: 0,
            duration_ms: 0,
            seeking_ms: None,
            volume_pct: 82.0,
            shuffle: false,
            repeat_one: false,
            spectrum: [0.05; 32],
            status_toast: None,
        };

        let warmup = Task::perform(
            async {
                free_stream::warmup_ytdlp().await;
                tokio::time::sleep(Duration::from_millis(1200)).await;
                trim_working_set();
            },
            |_| Message::Noop,
        );
        let load_home = Task::perform(
            async {
                let (a, b) = tokio::join!(
                    free_stream::search_catalog("Quevedo Bad Bunny"),
                    free_stream::search_catalog("Omar Courtz Mora Feid"),
                );
                let mut merged = Vec::new();
                let mut seen = std::collections::HashSet::new();
                for res in [a, b] {
                    if let Ok(sr) = res {
                        for tr in sr.tracks {
                            if seen.insert(tr.id.clone()) {
                                merged.push(tr);
                            }
                        }
                    }
                }
                if merged.is_empty() {
                    Err("Sin resultados".to_string())
                } else {
                    Ok(SearchResults {
                        tracks: merged,
                        playlists: Vec::new(),
                    })
                }
            },
            Message::HomeLoaded,
        );

        (app, Task::batch([warmup, load_home]))
    }

    fn title(&self) -> String {
        if let Some(ref tr) = self.active_track {
            format!("{} · {} — Teltify Rust v{}", tr.title, tr.artist, RUST_VERSION)
        } else {
            format!("Teltify Rust v{} — Nativo WGPU", RUST_VERSION)
        }
    }

    fn iced_theme(&self) -> iced::Theme {
        iced::Theme::Dark
    }

    fn subscription(&self) -> Subscription<Message> {
        let interval = if self.is_playing || (self.ui.neon_enabled && self.ui.neon_preset == NeonPreset::DynamicRgb) {
            Duration::from_millis(65)
        } else {
            Duration::from_millis(300)
        };
        let tick = iced::time::every(interval).map(|_| Message::Tick);
        let keys = keyboard::on_key_press(|key, _mods| Some(Message::KeyPressed(key)));
        Subscription::batch([tick, keys])
    }

    fn queue_cover_urls(&mut self, urls: Vec<String>) -> Task<Message> {
        let mut tasks = Vec::new();
        for url in urls.into_iter().take(20) {
            if !url.is_empty() && !self.covers.contains_key(&url) && !self.pending_covers.contains_key(&url) {
                if self.covers.len() >= 32 {
                    self.covers.clear();
                }
                self.pending_covers.insert(url.clone(), true);
                tasks.push(Task::perform(
                    async move {
                        let bytes = free_stream::shared_http_client()
                            .get(&url)
                            .timeout(Duration::from_secs(6))
                            .send()
                            .await
                            .ok()?
                            .bytes()
                            .await
                            .ok()?;
                        Some((url, bytes.to_vec()))
                    },
                    |res| match res {
                        Some((u, b)) => Message::CoverLoaded(u, b),
                        None => Message::Noop,
                    },
                ));
            }
        }
        Task::batch(tasks)
    }

    fn queue_cover_tasks(&mut self, tracks: &[TrackInfo]) -> Task<Message> {
        let urls: Vec<String> = tracks
            .iter()
            .take(18)
            .filter_map(|t| t.cover_url.clone())
            .collect();
        self.queue_cover_urls(urls)
    }

    fn start_track(&mut self, track: TrackInfo, upcoming: Vec<TrackInfo>) -> Task<Message> {
        if let Some(prev) = self.active_track.clone() {
            if prev.id != track.id {
                self.history.push(prev);
                if self.history.len() > 50 {
                    self.history.remove(0);
                }
            }
        }

        self.recent_tracks.retain(|t| t.id != track.id);
        self.recent_tracks.insert(0, track.clone());
        if self.recent_tracks.len() > 30 {
            self.recent_tracks.truncate(30);
        }

        self.play_seq += 1;
        let seq = self.play_seq;
        self.active_track = Some(track.clone());
        self.queue = upcoming;
        self.is_resolving = true;
        self.is_playing = true;
        self.pos_ms = 0;
        self.duration_ms = track.duration_ms;
        self.lyrics = None;
        self.lyrics_loading = true;
        self.status_toast = Some(format!("Cargando {}...", track.title));

        let audio = self.audio.clone();
        let uri = track.uri.clone();
        let artist = track.artist.clone();
        let title = track.title.clone();
        let dur = track.duration_ms;

        let play_task = Task::perform(
            async move { audio.play_track(uri, artist, title, dur).await },
            move |res| Message::PlayResolved(seq, res),
        );

        let tid = track.id.clone();
        let l_art = track.artist.clone();
        let l_tit = track.title.clone();
        let l_alb = if track.album.is_empty() { None } else { Some(track.album.clone()) };
        let l_dur = if track.duration_ms > 0 { Some(track.duration_ms) } else { None };
        let lyrics_task = Task::perform(
            async move {
                let res = lyrics::fetch_lyrics(&l_art, &l_tit, l_alb.as_deref(), l_dur)
                    .await
                    .ok();
                (tid, res)
            },
            |(id, res)| Message::LyricsLoaded(id, res),
        );

        let mut tasks = vec![play_task, lyrics_task, self.queue_cover_tasks(std::slice::from_ref(&track))];

        if let Some(ref c_url) = track.cover_url {
            let cu = c_url.clone();
            let tid2 = track.id.clone();
            tasks.push(Task::perform(
                async move {
                    let cols = free_stream::extract_palette_3_colors(&cu).await;
                    let c = cols.first().map(|rgb| Color::from_rgb8(rgb.r, rgb.g, rgb.b));
                    (tid2, c)
                },
                |(id, col)| match col {
                    Some(c) => Message::AccentLoaded(id, c),
                    None => Message::Noop,
                },
            ));
        }

        Task::batch(tasks)
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Tick => {
                if self.last_trim.elapsed() >= Duration::from_secs(20) {
                    self.last_trim = Instant::now();
                    trim_working_set();
                }
                if self.ui.neon_enabled && self.ui.neon_preset == NeonPreset::DynamicRgb {
                    self.ui.rgb_hue = (self.ui.rgb_hue + 4.5) % 360.0;
                }
                let snap = self.audio.snapshot();
                if !self.is_resolving {
                    self.is_playing = snap.is_playing;
                    if self.seeking_ms.is_none() {
                        self.pos_ms = snap.position_ms;
                    }
                    if snap.duration_ms > 0 {
                        self.duration_ms = snap.duration_ms;
                    }
                }
                self.spectrum = snap.spectrum;
                if self.is_playing {
                    self.cover_motion_phase = (self.cover_motion_phase + 0.04) % (std::f32::consts::TAU);
                }
                if snap.finished_naturally && !self.is_resolving {
                    if self.repeat_one {
                        if let Some(tr) = self.active_track.clone() {
                            return self.start_track(tr, self.queue.clone());
                        }
                    } else {
                        return self.update(Message::NextTrack);
                    }
                }
                if self.fullscreen_lyrics {
                    if let Some(ref lyr) = self.lyrics {
                        if lyr.synced && !lyr.lines.is_empty() {
                            let active_idx = lyr.lines.iter().rposition(|l| l.time_ms <= self.pos_ms + 220);
                            if active_idx != self.last_scrolled_lyric {
                                self.last_scrolled_lyric = active_idx;
                                if let Some(idx) = active_idx {
                                    let target_y = (idx.saturating_sub(2) as f32) * 54.0;
                                    return scrollable::scroll_to(
                                        self.lyrics_scroll_id.clone(),
                                        scrollable::AbsoluteOffset { x: 0.0, y: target_y },
                                    );
                                }
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::Nav(t) => {
                self.tab = t;
                if t == NavTab::Gems && self.gems_tracks.is_empty() && !self.gems_loading {
                    return self.update(Message::RefreshGems);
                }
                Task::none()
            }
            Message::SearchInput(q) => {
                self.search_query = q;
                Task::none()
            }
            Message::SubmitSearch => {
                let q = self.search_query.trim().to_string();
                if q.is_empty() {
                    return Task::none();
                }
                self.tab = NavTab::Search;
                self.searching = true;
                Task::perform(
                    async move {
                        let (cat, arts) = tokio::join!(
                            free_stream::search_catalog(&q),
                            free_stream::search_artists(&q),
                        );
                        Ok((cat?, arts.unwrap_or_default()))
                    },
                    Message::SearchDone,
                )
            }
            Message::SearchDone(res) => {
                self.searching = false;
                if let Ok((r, arts)) = res {
                    let mut urls: Vec<String> = r
                        .tracks
                        .iter()
                        .take(16)
                        .filter_map(|t| t.cover_url.clone())
                        .collect();
                    for a in arts.iter().take(6) {
                        if let Some(u) = a.picture_xl.clone().or_else(|| a.picture_small.clone()) {
                            urls.push(u);
                        }
                    }
                    let cover_task = self.queue_cover_urls(urls);
                    self.search_results = r;
                    self.search_artists = arts;
                    return cover_task;
                }
                Task::none()
            }
            Message::HomeLoaded(res) => {
                self.home_loading = false;
                if let Ok(r) = res {
                    let clean_tracks: Vec<TrackInfo> = r
                        .tracks
                        .into_iter()
                        .filter(|t| {
                            let low = format!("{} {}", t.title, t.artist).to_lowercase();
                            !low.contains("karaoke")
                                && !low.contains("instrumental")
                                && !low.contains("backing business")
                        })
                        .collect();
                    let cover_task = self.queue_cover_tasks(&clean_tracks);
                    self.home_tracks = clean_tracks;
                    return cover_task;
                }
                Task::none()
            }
            Message::PlayTrack(tr, up) => self.start_track(tr, up),
            Message::PlayResolved(seq, res) => {
                if seq != self.play_seq {
                    return Task::none();
                }
                self.is_resolving = false;
                match res {
                    Ok(()) => {
                        self.is_playing = true;
                        self.status_toast = None;
                    }
                    Err(e) => {
                        self.is_playing = false;
                        self.status_toast = Some(format!("Error de audio: {}", e));
                    }
                }
                Task::none()
            }
            Message::TogglePlay => {
                self.audio.toggle_play();
                let snap = self.audio.snapshot();
                self.is_playing = snap.is_playing;
                Task::none()
            }
            Message::PrevTrack => {
                if self.pos_ms > 3000 {
                    self.audio.seek(0);
                    self.pos_ms = 0;
                    return Task::none();
                }
                if let Some(prev) = self.history.pop() {
                    let mut up = self.queue.clone();
                    if let Some(cur) = self.active_track.clone() {
                        up.insert(0, cur);
                    }
                    return self.start_track(prev, up);
                }
                self.audio.seek(0);
                self.pos_ms = 0;
                Task::none()
            }
            Message::NextTrack => {
                if !self.queue.is_empty() {
                    let next_idx = if self.shuffle && self.queue.len() > 1 {
                        rand::random::<usize>() % self.queue.len()
                    } else {
                        0
                    };
                    let mut rest = self.queue.clone();
                    let next = rest.remove(next_idx);
                    return self.start_track(next, rest);
                }
                if !self.home_tracks.is_empty() {
                    let idx = rand::random::<usize>() % self.home_tracks.len();
                    let next = self.home_tracks[idx].clone();
                    return self.start_track(next, Vec::new());
                }
                Task::none()
            }
            Message::SeekChanged(val) => {
                self.seeking_ms = Some(val);
                Task::none()
            }
            Message::SeekReleased => {
                if let Some(ms) = self.seeking_ms.take() {
                    self.audio.seek(ms as u64);
                    self.pos_ms = ms as u64;
                }
                Task::none()
            }
            Message::SeekToMs(ms) => {
                self.audio.seek(ms);
                self.pos_ms = ms;
                Task::none()
            }
            Message::VolumeChanged(v) => {
                self.volume_pct = v.clamp(0.0, 100.0);
                self.audio.set_volume(self.volume_pct);
                Task::none()
            }
            Message::ToggleShuffle => {
                self.shuffle = !self.shuffle;
                Task::none()
            }
            Message::CycleRepeat => {
                self.repeat_one = !self.repeat_one;
                Task::none()
            }
            Message::ToggleLike(tr) => {
                if let Some(pos) = self.liked_tracks.iter().position(|x| x.id == tr.id) {
                    self.liked_tracks.remove(pos);
                } else {
                    self.liked_tracks.insert(0, tr);
                }
                Task::none()
            }
            Message::OpenArtist(id, name) => {
                self.tab = NavTab::Artist;
                self.artist_loading = true;
                Task::perform(
                    async move { free_stream::get_artist_profile(id, name).await },
                    Message::ArtistLoaded,
                )
            }
            Message::ArtistLoaded(res) => {
                self.artist_loading = false;
                if let Ok(prof) = res {
                    let mut urls: Vec<String> = prof
                        .top_tracks
                        .iter()
                        .take(15)
                        .filter_map(|t| t.cover_url.clone())
                        .collect();
                    if let Some(u) = prof.artist.picture_xl.clone().or_else(|| prof.artist.picture_small.clone()) {
                        urls.insert(0, u);
                    }
                    let ct = self.queue_cover_urls(urls);
                    self.active_artist = Some(prof);
                    return ct;
                }
                Task::none()
            }
            Message::LyricsLoaded(tid, res) => {
                if self.active_track.as_ref().map(|t| &t.id) == Some(&tid) {
                    self.lyrics_loading = false;
                    self.lyrics = res;
                }
                Task::none()
            }
            Message::CoverLoaded(url, bytes) => {
                self.pending_covers.remove(&url);
                if self.blurred_covers.len() >= 18 {
                    self.blurred_covers.clear();
                }
                if let Some(blur_bytes) = visualizer::blurred_cover_bytes(&bytes) {
                    self.blurred_covers
                        .insert(url.clone(), iced_image::Handle::from_bytes(blur_bytes));
                }
                // Detect predominantly white covers to set pearl-white accent
                if self.active_track.as_ref().and_then(|t| t.cover_url.as_ref()) == Some(&url) {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        let small = img.resize_exact(16, 16, image::imageops::FilterType::Nearest).to_rgb8();
                        let mut sum_lum = 0u64;
                        let count = (small.width() * small.height()) as u64;
                        for px in small.pixels() {
                            sum_lum += (px[0] as u64 * 299 + px[1] as u64 * 587 + px[2] as u64 * 114) / 1000;
                        }
                        if count > 0 && (sum_lum / count) >= 200 {
                            self.ui.cover_accent = Color::from_rgb8(232, 236, 244);
                        }
                    }
                }
                self.covers.insert(url, iced_image::Handle::from_bytes(bytes));
                Task::none()
            }
            Message::AccentLoaded(tid, col) => {
                if self.active_track.as_ref().map(|t| &t.id) == Some(&tid) {
                    self.ui.cover_accent = col;
                }
                Task::none()
            }
            Message::RefreshGems => {
                self.gems_loading = true;
                let seed = self
                    .recent_tracks
                    .first()
                    .or_else(|| self.liked_tracks.first())
                    .map(|t| t.artist.split(',').next().unwrap_or(&t.artist).trim().to_string())
                    .unwrap_or_else(|| "Quevedo Mora Feid".to_string());
                Task::perform(
                    async move {
                        free_stream::search_catalog(&seed)
                            .await
                            .map(|r| r.tracks)
                            .unwrap_or_default()
                    },
                    Message::GemsLoaded,
                )
            }
            Message::GemsLoaded(tracks) => {
                self.gems_loading = false;
                let ct = self.queue_cover_tasks(&tracks);
                self.gems_tracks = tracks;
                ct
            }
            Message::SetAppearance(m) => {
                self.ui.appearance = m;
                Task::none()
            }
            Message::ToggleNeon(v) => {
                self.ui.neon_enabled = v;
                Task::none()
            }
            Message::SetNeonPreset(p) => {
                self.ui.neon_preset = p;
                self.ui.neon_enabled = true;
                Task::none()
            }
            Message::ToggleQueue => {
                self.queue_open = !self.queue_open;
                Task::none()
            }
            Message::ToggleFullscreenLyrics(v) => {
                self.fullscreen_lyrics = v;
                Task::none()
            }
            Message::KeyPressed(key) => {
                match key {
                    keyboard::Key::Character(ref c) if c.eq_ignore_ascii_case("f") && self.tab != NavTab::Search => {
                        self.fullscreen_lyrics = !self.fullscreen_lyrics;
                    }
                    keyboard::Key::Named(keyboard::key::Named::Escape) if self.fullscreen_lyrics => {
                        self.fullscreen_lyrics = false;
                    }
                    _ => {}
                }
                Task::none()
            }
            Message::ToggleEq(v) => {
                self.dsp.eq_enabled = v;
                self.audio.update_dsp(self.dsp.clone());
                Task::none()
            }
            Message::SetEqPreset(p) => {
                self.eq_preset = p;
                self.dsp.eq_enabled = true;
                self.dsp.eq_bands = p.bands();
                self.audio.update_dsp(self.dsp.clone());
                Task::none()
            }
            Message::SetEqBand(idx, val) => {
                if idx < 10 {
                    self.dsp.eq_enabled = true;
                    self.dsp.eq_bands[idx] = val.clamp(-12.0, 12.0);
                    self.audio.update_dsp(self.dsp.clone());
                }
                Task::none()
            }
            Message::ResetEq => {
                self.eq_preset = EqPreset::Flat;
                self.dsp.eq_bands = [0.0; 10];
                self.dsp.preamp_db = 0.0;
                self.dsp.bass_boost_db = 0.0;
                self.audio.update_dsp(self.dsp.clone());
                Task::none()
            }
            Message::SetPreamp(v) => {
                self.dsp.preamp_db = v.clamp(0.0, 18.0);
                self.audio.update_dsp(self.dsp.clone());
                Task::none()
            }
            Message::SetBassBoost(v) => {
                self.dsp.bass_boost_db = v.clamp(0.0, 15.0);
                self.audio.update_dsp(self.dsp.clone());
                Task::none()
            }
            Message::ToggleInstrumental(v) => {
                self.dsp.instrumental = v;
                self.audio.update_dsp(self.dsp.clone());
                Task::none()
            }
            Message::SetSpatial(s) => {
                self.dsp.spatial = s;
                self.audio.update_dsp(self.dsp.clone());
                Task::none()
            }
            Message::SetCrossfade(v) => {
                self.crossfade_sec = v.round().clamp(0.0, 10.0) as u8;
                Task::none()
            }
            Message::ToggleGapless(v) => {
                self.gapless_enabled = v;
                Task::none()
            }
            Message::ToggleAutomix(v) => {
                self.automix_enabled = v;
                Task::none()
            }
            Message::SetLyricsFont(f) => {
                self.lyrics_font = f;
                Task::none()
            }
            Message::ToggleArtistPicker => {
                self.artist_picker_open = !self.artist_picker_open;
                Task::none()
            }
            Message::ToggleFavArtist(name) => {
                if let Some(pos) = self.fav_artists.iter().position(|a| a == &name) {
                    self.fav_artists.remove(pos);
                } else {
                    self.fav_artists.push(name);
                }
                let q = self.fav_artists.join(" ");
                if !q.is_empty() {
                    return Task::perform(
                        async move { free_stream::search_catalog(&q).await },
                        Message::HomeLoaded,
                    );
                }
                Task::none()
            }
            Message::SetHotkey(hk) => {
                self.hotkey_label = hk;
                Task::none()
            }
            Message::SetWallpaperMode(m) => {
                self.wallpaper_mode = m;
                Task::none()
            }
            Message::SetWallpaperBlur(v) => {
                self.wallpaper_blur = v.clamp(0.0, 30.0);
                Task::none()
            }
            Message::SetWallpaperDim(v) => {
                self.wallpaper_dim = v.clamp(0.0, 85.0);
                Task::none()
            }
            Message::SetWallpaperTint(v) => {
                self.wallpaper_tint = v.clamp(0.0, 100.0);
                Task::none()
            }
            Message::SetWallpaperFilter(f) => {
                self.wallpaper_filter = f;
                Task::none()
            }
            Message::CycleSpeedMode => {
                self.speed_mode = self.speed_mode.next();
                self.audio.set_speed(self.speed_mode.rate());
                if self.speed_mode == PlaybackSpeedMode::SlowedReverb {
                    self.dsp.spatial = SpatialEffect::ConcertHall;
                    self.audio.update_dsp(self.dsp.clone());
                } else if self.dsp.spatial == SpatialEffect::ConcertHall {
                    self.dsp.spatial = SpatialEffect::Normal;
                    self.audio.update_dsp(self.dsp.clone());
                }
                Task::none()
            }
            Message::TogglePatchNotes(v) => {
                self.patch_notes_open = v;
                Task::none()
            }
            Message::CheckUpdates => {
                self.update_status = Some("Comprobando Teltify-Releases...".to_string());
                Task::perform(
                    async {
                        match free_stream::shared_http_client()
                            .get(RUST_LATEST_JSON)
                            .timeout(Duration::from_secs(6))
                            .send()
                            .await
                        {
                            Ok(r) if r.status().is_success() => {
                                if let Ok(v) = r.json::<serde_json::Value>().await {
                                    let ver = v.get("version").and_then(|s| s.as_str()).unwrap_or(RUST_VERSION);
                                    if ver == RUST_VERSION {
                                        format!("Ya tienes la última versión (Teltify Rust v{})", RUST_VERSION)
                                    } else {
                                        format!("Nueva versión disponible: v{} (descarga en GitHub Releases)", ver)
                                    }
                                } else {
                                    format!("Versión actual: v{}", RUST_VERSION)
                                }
                            }
                            _ => format!("Versión actual: v{} (sin conexión con GitHub)", RUST_VERSION),
                        }
                    },
                    Message::UpdateChecked,
                )
            }
            Message::UpdateChecked(s) => {
                self.update_status = Some(s);
                Task::none()
            }
            Message::OpenUrl(url) => {
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    let _ = std::process::Command::new("cmd")
                        .args(["/C", "start", "", &url])
                        .creation_flags(0x08000000)
                        .spawn();
                }
                Task::none()
            }
            Message::ToggleUltraTransparent(v) => {
                self.ui.ultra_transparent = v;
                Task::none()
            }
            Message::SetVisualizerStyle(s) => {
                self.visualizer_style = s;
                Task::none()
            }
            Message::DragWindow => window::get_latest().and_then(window::drag),
            Message::MinimizeWindow => {
                trim_working_set();
                window::get_latest().and_then(|id| window::minimize(id, true))
            }
            Message::MaximizeWindow => window::get_latest().and_then(window::toggle_maximize),
            Message::CloseWindow => {
                self.audio.stop();
                window::get_latest().and_then(window::close)
            }
            Message::Noop => Task::none(),
        }
    }

    fn format_ms(ms: u64) -> String {
        let total = ms / 1000;
        let m = total / 60;
        let s = total % 60;
        format!("{}:{:02}", m, s)
    }

    fn is_liked(&self, id: &str) -> bool {
        self.liked_tracks.iter().any(|t| t.id == id)
    }

    fn render_cover(&self, url: &Option<String>, size: f32, radius: f32) -> Element<'_, Message> {
        let content: Element<'_, Message> = if let Some(handle) = url.as_ref().and_then(|u| self.covers.get(u)) {
            iced_image::Image::new(handle.clone())
                .width(Length::Fixed(size))
                .height(Length::Fixed(size))
                .content_fit(iced::ContentFit::Cover)
                .into()
        } else {
            text("♪")
                .size((size * 0.4).max(14.0))
                .color(self.ui.text_secondary())
                .into()
        };

        container(content)
            .width(Length::Fixed(size))
            .height(Length::Fixed(size))
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(Color::from_rgba8(255, 255, 255, 0.06))),
                border: Border {
                    color: Color::from_rgba8(255, 255, 255, 0.14),
                    width: 1.0,
                    radius: Radius::from(radius),
                },
                ..Default::default()
            })
            .into()
    }

    fn render_artist_links<'a>(&'a self, artist_str: &'a str, size: f32, color: Color) -> Element<'a, Message> {
        let artists = split_artists_list(artist_str);
        let mut r = row![].spacing(0).align_y(Alignment::Center);
        let total = artists.len();
        for (i, art) in artists.into_iter().enumerate() {
            let click_name = art.clone();
            let label = if i + 1 < total {
                format!("{}, ", art)
            } else {
                art
            };
            r = r.push(
                button(text(label).size(size).color(color))
                    .padding([0, 0])
                    .style(ghost_btn_style())
                    .on_press(Message::OpenArtist(None, click_name)),
            );
        }
        r.into()
    }

    fn render_track_row<'a>(
        &'a self,
        idx: usize,
        track: &'a TrackInfo,
        upcoming: Vec<TrackInfo>,
    ) -> Element<'a, Message> {
        let is_active = self.active_track.as_ref().map(|t| &t.id) == Some(&track.id);
        let liked = self.is_liked(&track.id);
        let accent = self.ui.accent();

        let play_btn = button(
            row![
                text(format!("{}", idx + 1))
                    .size(12)
                    .width(Length::Fixed(22.0))
                    .color(if is_active { accent } else { self.ui.text_secondary() }),
                self.render_cover(&track.cover_url, 42.0, 8.0),
                column![
                    text(&track.title)
                        .size(14)
                        .color(if is_active { accent } else { self.ui.text_primary() }),
                    self.render_artist_links(&track.artist, 12.0, self.ui.text_secondary()),
                ]
                .spacing(2)
                .width(Length::Fill),
                text(Self::format_ms(track.duration_ms))
                    .size(12)
                    .color(self.ui.text_secondary()),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([6, 10])
        .style(ghost_btn_style())
        .on_press(Message::PlayTrack(track.clone(), upcoming));

        let like_btn = button(icons::heart(
            if liked { accent } else { self.ui.text_secondary() },
            liked,
            14.0,
        ))
        .padding([6, 8])
        .style(ghost_btn_style())
        .on_press(Message::ToggleLike(track.clone()));

        let play_icon_btn = button(icons::play(
            if is_active { accent } else { self.ui.text_secondary() },
            13.0,
        ))
        .padding([6, 8])
        .style(ghost_btn_style())
        .on_press(Message::PlayTrack(track.clone(), vec![]));

        container(
            row![play_btn, like_btn, play_icon_btn]
                .spacing(4)
                .align_y(Alignment::Center),
        )
        .padding([2, 6])
        .style(move |_| container::Style {
            background: Some(Background::Color(if is_active {
                Color::from_rgba(accent.r, accent.g, accent.b, 0.14)
            } else {
                Color::TRANSPARENT
            })),
            border: Border {
                color: if is_active {
                    Color::from_rgba(accent.r, accent.g, accent.b, 0.35)
                } else {
                    Color::TRANSPARENT
                },
                width: 1.0,
                radius: Radius::from(10.0),
            },
            ..Default::default()
        })
        .into()
    }

    fn view_titlebar(&self) -> Element<'_, Message> {
        let drag_handle = button(
            row![
                iced_image::Image::new(self.logo_handle.clone())
                    .width(Length::Fixed(26.0))
                    .height(Length::Fixed(26.0))
                    .content_fit(iced::ContentFit::Contain),
                text("Teltify").size(15).color(Color::WHITE),
                container(
                    text(if self.ui.appearance == AppearanceMode::LiquidGlass {
                        "Liquid Glass"
                    } else {
                        "Ultra-Ligero"
                    })
                    .size(11)
                    .color(self.ui.text_secondary())
                )
                .padding([4, 10])
                .style(|_| card_style(&self.ui, 999.0)),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([4, 8])
        .style(ghost_btn_style())
        .on_press(Message::DragWindow);

        let search_box = text_input("Buscar canciones o artistas...", &self.search_query)
            .on_input(Message::SearchInput)
            .on_submit(Message::SubmitSearch)
            .padding([8, 16])
            .width(Length::Fixed(360.0))
            .style(search_input_style(&self.ui));

        let win_controls = row![
            container(text("1 Proceso Nativo").size(11).color(Color::from_rgb8(52, 211, 153)))
                .padding([4, 10])
                .style(|_| card_style(&self.ui, 999.0)),
            button(icons::minus(self.ui.text_secondary(), 14.0)).padding([6, 10]).style(ghost_btn_style()).on_press(Message::MinimizeWindow),
            button(icons::square(self.ui.text_secondary(), 13.0)).padding([6, 10]).style(ghost_btn_style()).on_press(Message::MaximizeWindow),
            button(icons::close_x(Color::from_rgb8(248, 113, 113), 14.0)).padding([6, 10]).style(ghost_btn_style()).on_press(Message::CloseWindow),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        container(
            row![
                drag_handle,
                Space::with_width(Length::Fill),
                search_box,
                Space::with_width(Length::Fill),
                win_controls,
            ]
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([8, 14])
        .style(|_| container::Style {
            background: Some(Background::Color(self.ui.sidebar_bg())),
            border: Border {
                color: self.ui.border_color(),
                width: 0.0,
                radius: Radius::from(0.0),
            },
            ..Default::default()
        })
        .into()
    }

    fn view_sidebar(&self) -> Element<'_, Message> {
        let nav_item = |icon: iced::widget::svg::Svg<'static>, label: &'static str, target: NavTab| {
            let active = self.tab == target;
            button(
                row![icon, text(label).size(13.5)]
                    .spacing(10)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([9, 12])
            .style(nav_btn_style(&self.ui, active))
            .on_press(Message::Nav(target))
        };

        let ic = |active: bool| {
            if active {
                Color::WHITE
            } else {
                Color::from_rgba8(255, 255, 255, 0.65)
            }
        };

        let liked_label = format!("Tus me gusta ({})", self.liked_tracks.len());
        let liked_badge = container(icons::heart(Color::WHITE, true, 12.0))
            .width(Length::Fixed(24.0))
            .height(Length::Fixed(24.0))
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb8(244, 63, 94))),
                border: Border {
                    radius: Radius::from(6.0),
                    ..Default::default()
                },
                ..Default::default()
            });
        let liked_btn = button(
            row![liked_badge, text(liked_label).size(13)]
                .spacing(10)
                .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([8, 12])
        .style(nav_btn_style(&self.ui, self.tab == NavTab::Library))
        .on_press(Message::Nav(NavTab::Library));

        container(
            column![
                nav_item(icons::home(ic(self.tab == NavTab::Home), 16.0), "Inicio", NavTab::Home),
                nav_item(icons::disc(ic(self.tab == NavTab::NowPlaying), 16.0), "Reproduciendo", NavTab::NowPlaying),
                nav_item(icons::search(ic(self.tab == NavTab::Search), 16.0), "Buscar", NavTab::Search),
                nav_item(icons::gem(ic(self.tab == NavTab::Gems), 16.0), "Joyas para ti", NavTab::Gems),
                nav_item(icons::library(ic(self.tab == NavTab::Library), 16.0), "Biblioteca", NavTab::Library),
                Space::with_height(16),
                text("PLAYLISTS").size(11).color(self.ui.text_secondary()),
                liked_btn,
                Space::with_height(Length::Fill),
                text("ESTUDIO").size(11).color(self.ui.text_secondary()),
                nav_item(icons::wallpaper(ic(self.tab == NavTab::Wallpapers), 16.0), "Fondos", NavTab::Wallpapers),
                nav_item(icons::sliders(ic(self.tab == NavTab::Equalizer), 16.0), "Ecualizador", NavTab::Equalizer),
                nav_item(icons::settings(ic(self.tab == NavTab::Settings), 16.0), "Ajustes", NavTab::Settings),
            ]
            .spacing(5),
        )
        .width(Length::Fixed(215.0))
        .height(Length::Fill)
        .padding([14, 12])
        .style(|_| container::Style {
            background: Some(Background::Color(self.ui.sidebar_bg())),
            border: Border {
                color: self.ui.border_color(),
                width: 1.0,
                radius: Radius::from(16.0),
            },
            ..Default::default()
        })
        .into()
    }

    fn view_home(&self) -> Element<'_, Message> {
        let mut col = column![
            text("INICIO · RUST NATIVO").size(11).color(self.ui.accent()),
            text("Buenas tardes").size(28).color(self.ui.text_primary()),
            text("Audio streaming directo por WASAPI/Symphonia sin WebView2 ni descargas al disco.")
                .size(13)
                .color(self.ui.text_secondary()),
        ]
        .spacing(6);

        if self.home_loading {
            col = col.push(
                container(text("Cargando recomendaciones...").size(14).color(self.ui.text_secondary()))
                    .padding(20)
                    .width(Length::Fill)
                    .style(|_| glass_panel_style(&self.ui, 16.0)),
            );
        } else {
            let mut quick_grid = row![].spacing(10);
            for (i, tr) in self.home_tracks.iter().take(4).enumerate() {
                let upcoming: Vec<TrackInfo> = self.home_tracks.iter().skip(i + 1).cloned().collect();
                let card = button(
                    row![
                        self.render_cover(&tr.cover_url, 52.0, 10.0),
                        column![
                            text(&tr.title).size(13).color(self.ui.text_primary()),
                            text(&tr.artist).size(11).color(self.ui.text_secondary()),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                )
                .width(Length::Fill)
                .padding(8)
                .style(ghost_btn_style())
                .on_press(Message::PlayTrack(tr.clone(), upcoming));
                quick_grid = quick_grid.push(
                    container(card)
                        .width(Length::Fill)
                        .style(|_| card_style(&self.ui, 12.0)),
                );
            }
            col = col.push(quick_grid);

            let mut list = column![].spacing(4);
            for (i, tr) in self.home_tracks.iter().skip(4).take(14).enumerate() {
                let upcoming: Vec<TrackInfo> = self.home_tracks.iter().skip(i + 5).cloned().collect();
                list = list.push(self.render_track_row(i, tr, upcoming));
            }
            col = col.push(
                container(column![text("Selección · Para ti").size(18).color(self.ui.text_primary()), list].spacing(12))
                    .padding(18)
                    .width(Length::Fill)
                    .style(|_| glass_panel_style(&self.ui, 18.0)),
            );
        }

        scrollable(container(col).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_search(&self) -> Element<'_, Message> {
        let mut col = column![
            text("BUSCADOR").size(11).color(self.ui.accent()),
            text("Resultados").size(26).color(self.ui.text_primary()),
        ]
        .spacing(8);

        if self.searching {
            col = col.push(text("Buscando en el catálogo...").size(14).color(self.ui.text_secondary()));
        } else if self.search_results.tracks.is_empty() && self.search_artists.is_empty() {
            col = col.push(
                container(text("Escribe arriba una canción o artista y pulsa Enter.").size(14).color(self.ui.text_secondary()))
                    .padding(20)
                    .width(Length::Fill)
                    .style(|_| glass_panel_style(&self.ui, 16.0)),
            );
        } else {
            if !self.search_artists.is_empty() {
                let mut art_row = row![].spacing(10);
                for art in self.search_artists.iter().take(5) {
                    let a_id = art.id.clone();
                    let a_name = art.name.clone();
                    let pic = art.picture_xl.clone().or_else(|| art.picture_small.clone());
                    art_row = art_row.push(
                        button(
                            column![
                                self.render_cover(&pic, 64.0, 999.0),
                                text(&art.name).size(13).color(self.ui.text_primary()),
                            ]
                            .spacing(6)
                            .align_x(Alignment::Center),
                        )
                        .padding(12)
                        .style(ghost_btn_style())
                        .on_press(Message::OpenArtist(Some(a_id), a_name)),
                    );
                }
                col = col.push(
                    container(column![text("Artistas").size(16), art_row].spacing(10))
                        .padding(16)
                        .width(Length::Fill)
                        .style(|_| glass_panel_style(&self.ui, 16.0)),
                );
            }

            let mut list = column![].spacing(6);
            for (i, tr) in self.search_results.tracks.iter().take(20).enumerate() {
                let upcoming: Vec<TrackInfo> = self.search_results.tracks.iter().skip(i + 1).cloned().collect();
                list = list.push(self.render_track_row(i, tr, upcoming));
            }
            col = col.push(
                container(column![text("Canciones").size(16), list].spacing(10))
                    .padding(16)
                    .width(Length::Fill)
                    .style(|_| glass_panel_style(&self.ui, 16.0)),
            );
        }

        scrollable(container(col).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_now_playing(&self) -> Element<'_, Message> {
        let Some(ref tr) = self.active_track else {
            return container(
                column![
                    text("Sin reproducción activa").size(22).color(self.ui.text_primary()),
                    text("Elige una canción en Inicio o Buscar para empezar.").size(14).color(self.ui.text_secondary()),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into();
        };

        let primary_artist = tr.artist.split(',').next().unwrap_or(&tr.artist).trim().to_string();
        let left = container(
            column![
                self.render_cover(&tr.cover_url, 250.0, 18.0),
                text(&tr.title).size(22).color(self.ui.text_primary()),
                button(text(&tr.artist).size(14).color(self.ui.accent()))
                    .padding([4, 8])
                    .style(ghost_btn_style())
                    .on_press(Message::OpenArtist(None, primary_artist)),
                visualizer::spectrum_view(
                    self.spectrum,
                    self.visualizer_style,
                    self.ui.accent(),
                    self.is_playing
                ),
            ]
            .spacing(12)
            .align_x(Alignment::Center),
        )
        .width(Length::Fixed(340.0))
        .padding(22)
        .style(|_| glass_panel_style(&self.ui, 20.0));

        let right_content: Element<'_, Message> = if self.lyrics_loading {
            text("Buscando letra sincronizada...").size(15).color(self.ui.text_secondary()).into()
        } else if let Some(ref lyr) = self.lyrics {
            if lyr.synced && !lyr.lines.is_empty() {
                let active_idx = lyr
                    .lines
                    .iter()
                    .rposition(|l| l.time_ms <= self.pos_ms + 220);
                let mut lcol = column![].spacing(12);
                for (i, line) in lyr.lines.iter().enumerate() {
                    let is_cur = active_idx == Some(i);
                    let is_past = active_idx.map(|a| i < a).unwrap_or(false);
                    lcol = lcol.push(
                        button(
                            text(&line.text)
                                .size(if is_cur { 22 } else { 17 })
                                .color(if is_cur {
                                    Color::WHITE
                                } else if is_past {
                                    Color::from_rgba8(255, 255, 255, 0.35)
                                } else {
                                    Color::from_rgba8(255, 255, 255, 0.62)
                                }),
                        )
                        .padding([4, 8])
                        .style(ghost_btn_style())
                        .on_press(Message::SeekToMs(line.time_ms)),
                    );
                }
                scrollable(lcol).height(Length::Fill).into()
            } else if lyr.plain_lyrics.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
                let plain = lyr.plain_lyrics.as_deref().unwrap_or("");
                scrollable(text(plain).size(16).color(self.ui.text_primary()))
                    .height(Length::Fill)
                    .into()
            } else {
                text("No se encontró letra confirmada.").size(15).color(self.ui.text_secondary()).into()
            }
        } else {
            text("No se encontró letra confirmada.").size(15).color(self.ui.text_secondary()).into()
        };

        let right = container(right_content)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(24)
            .style(|_| glass_panel_style(&self.ui, 20.0));

        container(row![left, right].spacing(20).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([16, 24])
            .into()
    }

    fn view_artist(&self) -> Element<'_, Message> {
        let content: Element<'_, Message> = if self.artist_loading {
            text("Cargando perfil del artista...").size(15).color(self.ui.text_secondary()).into()
        } else if let Some(ref prof) = self.active_artist {
            let mut list = column![].spacing(6);
            for (i, tr) in prof.top_tracks.iter().take(15).enumerate() {
                let up: Vec<TrackInfo> = prof.top_tracks.iter().skip(i + 1).cloned().collect();
                list = list.push(self.render_track_row(i, tr, up));
            }
            let pic = prof.artist.picture_xl.clone().or_else(|| prof.artist.picture_small.clone());
            let listeners_txt = if prof.artist.nb_fan > 0 {
                format!("{} oyentes", prof.artist.nb_fan)
            } else {
                "Catálogo oficial".to_string()
            };
            column![
                container(
                    row![
                        self.render_cover(&pic, 110.0, 999.0),
                        column![
                            text("ARTISTA").size(11).color(self.ui.accent()),
                            text(&prof.artist.name).size(30).color(self.ui.text_primary()),
                            text(listeners_txt).size(13).color(self.ui.text_secondary()),
                        ]
                        .spacing(6),
                    ]
                    .spacing(18)
                    .align_y(Alignment::Center),
                )
                .padding(20)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 18.0)),
                container(column![text("Canciones populares").size(18), list].spacing(10))
                    .padding(18)
                    .width(Length::Fill)
                    .style(|_| glass_panel_style(&self.ui, 18.0)),
            ]
            .spacing(16)
            .into()
        } else {
            text("Selecciona un artista para ver su perfil.").size(14).color(self.ui.text_secondary()).into()
        };

        scrollable(container(content).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_gems(&self) -> Element<'_, Message> {
        let header = row![
            column![
                text("DESCUBRIMIENTO").size(11).color(self.ui.accent()),
                text("Joyas para ti").size(26).color(self.ui.text_primary()),
            ]
            .spacing(4)
            .width(Length::Fill),
            button(text("Refrescar").size(13))
                .padding([8, 16])
                .style(pill_btn_style(&self.ui, true))
                .on_press(Message::RefreshGems),
        ]
        .align_y(Alignment::Center);

        let mut list = column![].spacing(6);
        for (i, tr) in self.gems_tracks.iter().take(16).enumerate() {
            let up: Vec<TrackInfo> = self.gems_tracks.iter().skip(i + 1).cloned().collect();
            list = list.push(self.render_track_row(i, tr, up));
        }

        let body = container(column![header, list].spacing(16))
            .padding(20)
            .width(Length::Fill)
            .style(|_| glass_panel_style(&self.ui, 18.0));

        scrollable(container(body).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_library(&self) -> Element<'_, Message> {
        let mut liked_col = column![].spacing(6);
        for (i, tr) in self.liked_tracks.iter().enumerate() {
            let up: Vec<TrackInfo> = self.liked_tracks.iter().skip(i + 1).cloned().collect();
            liked_col = liked_col.push(self.render_track_row(i, tr, up));
        }
        let mut rec_col = column![].spacing(6);
        for (i, tr) in self.recent_tracks.iter().take(12).enumerate() {
            let up: Vec<TrackInfo> = self.recent_tracks.iter().skip(i + 1).cloned().collect();
            rec_col = rec_col.push(self.render_track_row(i, tr, up));
        }

        let col = column![
            text("BIBLIOTECA").size(11).color(self.ui.accent()),
            text("Tu música").size(26).color(self.ui.text_primary()),
            container(column![text("Tus me gusta").size(17), liked_col].spacing(10))
                .padding(18)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 18.0)),
            container(column![text("Escuchado recientemente").size(17), rec_col].spacing(10))
                .padding(18)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 18.0)),
        ]
        .spacing(14);

        scrollable(container(col).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_wallpapers(&self) -> Element<'_, Message> {
        let modes = [
            (0u8, "Sincronizar con Wallpaper Engine", "Usa automáticamente el mismo fondo activo en tu escritorio."),
            (1u8, "Fondo Independiente", "Elige cualquier fondo de tu biblioteca solo para Teltify."),
            (2u8, "Archivo Local", "Usa cualquier imagen o fondo propio de tu PC."),
            (3u8, "Apple Liquid Glass", "Cristal fluido translúcido con los colores vivos de tu música."),
        ];
        let mut mode_row = row![].spacing(10);
        for (id, title, desc) in modes {
            let active = self.wallpaper_mode == id;
            mode_row = mode_row.push(
                button(
                    column![
                        text(title).size(13),
                        text(desc).size(11).color(self.ui.text_secondary()),
                    ]
                    .spacing(4),
                )
                .padding(14)
                .width(Length::Fill)
                .style(pill_btn_style(&self.ui, active))
                .on_press(Message::SetWallpaperMode(id)),
            );
        }

        let controls = container(
            column![
                row![
                    text(format!("Desenfoque óptico (Blur): {} px", self.wallpaper_blur as u32)).size(13).width(Length::Fill),
                    slider(0.0..=30.0, self.wallpaper_blur, Message::SetWallpaperBlur)
                        .style(accent_slider_style(&self.ui))
                        .width(Length::Fixed(240.0)),
                ]
                .align_y(Alignment::Center),
                row![
                    text(format!("Oscurecimiento del vidrio: {}%", self.wallpaper_dim as u32)).size(13).width(Length::Fill),
                    slider(0.0..=85.0, self.wallpaper_dim, Message::SetWallpaperDim)
                        .style(accent_slider_style(&self.ui))
                        .width(Length::Fixed(240.0)),
                ]
                .align_y(Alignment::Center),
                row![
                    text(format!("Tinte ambiental de portada: {}%", self.wallpaper_tint as u32)).size(13).width(Length::Fill),
                    slider(0.0..=100.0, self.wallpaper_tint, Message::SetWallpaperTint)
                        .style(accent_slider_style(&self.ui))
                        .width(Length::Fixed(240.0)),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(12),
        )
        .padding(18)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let filters = ["Todos (0)", "Video MP4/WebM (0)", "Escena (0)", "Web (0)"];
        let mut frow = row![].spacing(8);
        for (idx, lbl) in filters.iter().enumerate() {
            frow = frow.push(
                button(text(*lbl).size(12))
                    .padding([6, 14])
                    .style(pill_btn_style(&self.ui, self.wallpaper_filter == idx as u8))
                    .on_press(Message::SetWallpaperFilter(idx as u8)),
            );
        }

        let col = column![
            text("INTEGRACIÓN NATIVA EN RUST").size(11).color(self.ui.accent()),
            text("Estudio Wallpaper Engine").size(28).color(self.ui.text_primary()),
            text("Usa Apple Liquid Glass con la carátula difuminada en tiempo real o configura tus parámetros visuales.").size(13).color(self.ui.text_secondary()),
            mode_row,
            controls,
            frow,
        ]
        .spacing(14);

        scrollable(container(col).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_equalizer(&self) -> Element<'_, Message> {
        let header = row![
            column![
                text("AUDIO & VISUALIZACIÓN").size(11).color(self.ui.accent()),
                text("Ecualizador de 10 Bandas").size(28).color(self.ui.text_primary()),
                text("Ecualizador paramétrico DSP en tiempo real sobre WASAPI.").size(13).color(self.ui.text_secondary()),
            ]
            .spacing(4)
            .width(Length::Fill),
            button(text("Reiniciar").size(12))
                .padding([8, 16])
                .style(pill_btn_style(&self.ui, false))
                .on_press(Message::ResetEq),
            button(text(if self.dsp.eq_enabled { "EQ Activado" } else { "EQ Desactivado" }).size(12))
                .padding([8, 16])
                .style(pill_btn_style(&self.ui, self.dsp.eq_enabled))
                .on_press(Message::ToggleEq(!self.dsp.eq_enabled)),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let mut preset_row = row![].spacing(8);
        for &p in EqPreset::ALL {
            preset_row = preset_row.push(
                button(text(p.label()).size(12))
                    .padding([6, 12])
                    .style(pill_btn_style(&self.ui, self.eq_preset == p && self.dsp.eq_enabled))
                    .on_press(Message::SetEqPreset(p)),
            );
        }

        let preamp_card = container(
            column![
                row![
                    text("Ganancia Extra (Preamp)").size(14).width(Length::Fill),
                    text(format!("{:.1} dB", self.dsp.preamp_db)).size(13).color(self.ui.accent()),
                ],
                slider(0.0..=18.0, self.dsp.preamp_db, Message::SetPreamp)
                    .style(accent_slider_style(&self.ui)),
                row![
                    button(text("0 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, self.dsp.preamp_db < 1.0)).on_press(Message::SetPreamp(0.0)),
                    button(text("+4 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.preamp_db - 4.0).abs() < 0.5)).on_press(Message::SetPreamp(4.0)),
                    button(text("+8 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.preamp_db - 8.0).abs() < 0.5)).on_press(Message::SetPreamp(8.0)),
                    button(text("+12 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.preamp_db - 12.0).abs() < 0.5)).on_press(Message::SetPreamp(12.0)),
                    button(text("+16 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.preamp_db - 16.0).abs() < 0.5)).on_press(Message::SetPreamp(16.0)),
                ]
                .spacing(6),
            ]
            .spacing(10),
        )
        .padding(16)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let bass_card = container(
            column![
                row![
                    text("Graves y Sub-Bass (60 / 110 Hz)").size(14).width(Length::Fill),
                    text(format!("+{:.1} dB", self.dsp.bass_boost_db)).size(13).color(self.ui.accent()),
                ],
                slider(0.0..=15.0, self.dsp.bass_boost_db, Message::SetBassBoost)
                    .style(accent_slider_style(&self.ui)),
                row![
                    button(text("Off").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, self.dsp.bass_boost_db < 0.5)).on_press(Message::SetBassBoost(0.0)),
                    button(text("+3 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.bass_boost_db - 3.0).abs() < 0.5)).on_press(Message::SetBassBoost(3.0)),
                    button(text("+6 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.bass_boost_db - 6.0).abs() < 0.5)).on_press(Message::SetBassBoost(6.0)),
                    button(text("+9 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.bass_boost_db - 9.0).abs() < 0.5)).on_press(Message::SetBassBoost(9.0)),
                    button(text("+12 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.bass_boost_db - 12.0).abs() < 0.5)).on_press(Message::SetBassBoost(12.0)),
                    button(text("+15 dB").size(11)).padding([4, 10]).style(pill_btn_style(&self.ui, (self.dsp.bass_boost_db - 15.0).abs() < 0.5)).on_press(Message::SetBassBoost(15.0)),
                ]
                .spacing(6),
            ]
            .spacing(10),
        )
        .padding(16)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        const BAND_LABELS: [&str; 10] = ["32", "64", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
        let mut bands_row = row![].spacing(12).align_y(Alignment::Center);
        for (idx, lbl) in BAND_LABELS.iter().enumerate() {
            let db = self.dsp.eq_bands[idx];
            bands_row = bands_row.push(
                column![
                    text(format!("{:+.1}", db)).size(11).color(self.ui.text_secondary()),
                    vertical_slider(-12.0..=12.0, db, move |v| Message::SetEqBand(idx, v))
                        .height(Length::Fixed(145.0))
                        .style(accent_slider_style(&self.ui)),
                    text(*lbl).size(11).color(self.ui.text_secondary()),
                ]
                .spacing(6)
                .width(Length::Fill)
                .align_x(Alignment::Center),
            );
        }

        let karaoke_card = container(
            row![
                column![
                    text("Modo Instrumental / Karaoke").size(15),
                    text("Aísla la voz manteniendo graves (<150 Hz) y pegada del beat.").size(12).color(self.ui.text_secondary()),
                ]
                .width(Length::Fill),
                button(text(if self.dsp.instrumental { "Instrumental Activo" } else { "Activar Instrumental" }).size(12))
                    .padding([8, 16])
                    .style(pill_btn_style(&self.ui, self.dsp.instrumental))
                    .on_press(Message::ToggleInstrumental(!self.dsp.instrumental)),
            ]
            .align_y(Alignment::Center),
        )
        .padding(16)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let mut spatial_row = row![].spacing(10);
        for &sp in SpatialEffect::ALL {
            spatial_row = spatial_row.push(
                button(
                    column![
                        text(sp.label()).size(12.5),
                        text(sp.subtitle()).size(10.5).color(self.ui.text_secondary()),
                    ]
                    .spacing(4),
                )
                .padding(12)
                .width(Length::Fill)
                .style(pill_btn_style(&self.ui, self.dsp.spatial == sp))
                .on_press(Message::SetSpatial(sp)),
            );
        }

        let mut vis_row = row![].spacing(8);
        for &v in VisualizerStyle::ALL {
            vis_row = vis_row.push(
                button(text(v.label()).size(12))
                    .padding([6, 12])
                    .style(pill_btn_style(&self.ui, self.visualizer_style == v))
                    .on_press(Message::SetVisualizerStyle(v)),
            );
        }

        let col = column![
            header,
            preset_row,
            row![preamp_card, bass_card].spacing(12),
            container(bands_row).padding(18).width(Length::Fill).style(|_| glass_panel_style(&self.ui, 16.0)),
            karaoke_card,
            container(column![text("Efectos Inmersivos (Atmósferas Acústicas)").size(15), spatial_row].spacing(10))
                .padding(16)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 16.0)),
            container(column![text("Estilo de visualizador suave").size(15), vis_row].spacing(10))
                .padding(16)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 16.0)),
        ]
        .spacing(14);

        scrollable(container(col).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_settings(&self) -> Element<'_, Message> {
        let app_row = row![
            button(
                column![
                    text("1. Liquid Glass Completo").size(14),
                    text("Transparencias y bordes especulares sobre GPU WGPU").size(11).color(self.ui.text_secondary()),
                ]
                .spacing(4),
            )
            .padding([12, 16])
            .width(Length::Fill)
            .style(pill_btn_style(&self.ui, self.ui.appearance == AppearanceMode::LiquidGlass))
            .on_press(Message::SetAppearance(AppearanceMode::LiquidGlass)),
            button(
                column![
                    text("2. Ultra-Ligero (Sin Transparencias)").size(14),
                    text("Tema oscuro sólido para mínimo consumo").size(11).color(self.ui.text_secondary()),
                ]
                .spacing(4),
            )
            .padding([12, 16])
            .width(Length::Fill)
            .style(pill_btn_style(&self.ui, self.ui.appearance == AppearanceMode::UltraLight))
            .on_press(Message::SetAppearance(AppearanceMode::UltraLight)),
        ]
        .spacing(12);

        let mut neon_presets = row![].spacing(8);
        for &p in NeonPreset::ALL {
            let pcol = p.preview_color(self.ui.cover_accent, self.ui.rgb_hue);
            let is_sel = self.ui.neon_enabled && self.ui.neon_preset == p;
            neon_presets = neon_presets.push(
                button(text(p.label()).size(12))
                    .padding([6, 12])
                    .style(preset_btn_style(pcol, is_sel))
                    .on_press(Message::SetNeonPreset(p)),
            );
        }

        let mut vis_row = row![].spacing(8);
        for &v in VisualizerStyle::ALL {
            vis_row = vis_row.push(
                button(text(v.label()).size(12))
                    .padding([6, 12])
                    .style(pill_btn_style(&self.ui, self.visualizer_style == v))
                    .on_press(Message::SetVisualizerStyle(v)),
            );
        }

        let mut fonts_row = row![].spacing(8);
        for &f in LyricsFontStyle::ALL {
            fonts_row = fonts_row.push(
                button(text(f.label()).size(12))
                    .padding([6, 12])
                    .style(pill_btn_style(&self.ui, self.lyrics_font == f))
                    .on_press(Message::SetLyricsFont(f)),
            );
        }

        let transitions_card = container(
            column![
                text("Reproducción y Transiciones").size(16),
                row![
                    column![
                        text(format!("Crossfade ({}s)", self.crossfade_sec)).size(14),
                        text("0s lo desactiva · 1-10s mezcla progresiva entre canciones").size(11.5).color(self.ui.text_secondary()),
                    ]
                    .width(Length::Fill),
                    slider(0.0..=10.0, self.crossfade_sec as f32, Message::SetCrossfade)
                        .style(accent_slider_style(&self.ui))
                        .width(Length::Fixed(180.0)),
                ]
                .align_y(Alignment::Center),
                row![
                    column![
                        text("Reproducción sin pausas (Gapless)").size(14),
                        text("Precarga el siguiente tema para eliminar silencios").size(11.5).color(self.ui.text_secondary()),
                    ]
                    .width(Length::Fill),
                    button(text(if self.gapless_enabled { "Activado" } else { "Desactivado" }).size(12))
                        .padding([6, 14])
                        .style(pill_btn_style(&self.ui, self.gapless_enabled))
                        .on_press(Message::ToggleGapless(!self.gapless_enabled)),
                ]
                .align_y(Alignment::Center),
                row![
                    column![
                        text("Modo Automix DJ").size(14),
                        text("Enlace rítmico suave estilo Apple Music").size(11.5).color(self.ui.text_secondary()),
                    ]
                    .width(Length::Fill),
                    button(text(if self.automix_enabled { "Activado" } else { "Desactivado" }).size(12))
                        .padding([6, 14])
                        .style(pill_btn_style(&self.ui, self.automix_enabled))
                        .on_press(Message::ToggleAutomix(!self.automix_enabled)),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(12),
        )
        .padding(18)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let mut fav_picker = row![].spacing(8);
        if self.artist_picker_open {
            const POPULAR: &[&str] = &[
                "Quevedo", "Bad Bunny", "Omar Courtz", "Drake", "Feid",
                "La Pantera", "Lucho RK", "Mora", "Bryson Tiller", "Dei V",
            ];
            for &art in POPULAR {
                let sel = self.fav_artists.iter().any(|a| a == art);
                fav_picker = fav_picker.push(
                    button(text(art).size(11.5))
                        .padding([5, 10])
                        .style(pill_btn_style(&self.ui, sel))
                        .on_press(Message::ToggleFavArtist(art.to_string())),
                );
            }
        }

        let fav_card = container(
            column![
                row![
                    column![
                        text("Artistas favoritos (Para ti)").size(16),
                        text(format!("Activos: {}", self.fav_artists.join(", "))).size(12).color(self.ui.text_secondary()),
                    ]
                    .width(Length::Fill),
                    button(text(if self.artist_picker_open { "Listo" } else { "Elegir artistas" }).size(12))
                        .padding([8, 16])
                        .style(pill_btn_style(&self.ui, self.artist_picker_open))
                        .on_press(Message::ToggleArtistPicker),
                ]
                .align_y(Alignment::Center),
                fav_picker,
            ]
            .spacing(10),
        )
        .padding(18)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let hotkey_card = container(
            column![
                text("Atajo global · Isla Flotante (sobre juegos)").size(15),
                text("Escribe la tecla que prefieras (ej. Semicolon, F9, F10, P, Tab) para desplegar la Isla Flotante.").size(12).color(self.ui.text_secondary()),
                row![
                    text_input("Tecla...", &self.hotkey_label)
                        .on_input(Message::SetHotkey)
                        .padding([8, 14])
                        .width(Length::Fixed(180.0))
                        .style(search_input_style(&self.ui)),
                    button(text("Semicolon").size(12)).padding([6, 12]).style(pill_btn_style(&self.ui, self.hotkey_label == "Semicolon")).on_press(Message::SetHotkey("Semicolon".into())),
                    button(text("F10").size(12)).padding([6, 12]).style(pill_btn_style(&self.ui, self.hotkey_label == "F10")).on_press(Message::SetHotkey("F10".into())),
                    button(text("Insert").size(12)).padding([6, 12]).style(pill_btn_style(&self.ui, self.hotkey_label == "Insert")).on_press(Message::SetHotkey("Insert".into())),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10),
        )
        .padding(18)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let updates_card = container(
            column![
                row![
                    column![
                        text(format!("Actualizaciones automáticas (Teltify Rust v{})", RUST_VERSION)).size(16),
                        text("Comprueba actualizaciones en Teltify-Releases con verificación SHA-256.").size(12).color(self.ui.text_secondary()),
                    ]
                    .width(Length::Fill),
                    button(text("Notas del parche").size(12))
                        .padding([8, 14])
                        .style(pill_btn_style(&self.ui, false))
                        .on_press(Message::TogglePatchNotes(true)),
                    button(text(format!("Buscar actualizaciones (v{})", RUST_VERSION)).size(12))
                        .padding([8, 14])
                        .style(pill_btn_style(&self.ui, true))
                        .on_press(Message::CheckUpdates),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                if let Some(ref st) = self.update_status {
                    Element::from(text(st).size(12).color(self.ui.accent()))
                } else {
                    Element::from(Space::with_height(0))
                },
            ]
            .spacing(8),
        )
        .padding(18)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let credits_card = container(
            row![
                text("Creado por Nazaret").size(15).color(Color::from_rgb8(250, 204, 21)).width(Length::Fill),
                button(text("GitHub").size(12))
                    .padding([6, 14])
                    .style(pill_btn_style(&self.ui, false))
                    .on_press(Message::OpenUrl("https://github.com/alamonazaret439-sketch/Teltify".into())),
                button(text("@nazaret_mag").size(12))
                    .padding([6, 14])
                    .style(pill_btn_style(&self.ui, true))
                    .on_press(Message::OpenUrl("https://instagram.com/nazaret_mag".into())),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding(18)
        .width(Length::Fill)
        .style(|_| glass_panel_style(&self.ui, 16.0));

        let col = column![
            text("CONFIGURACIÓN · RUST NATIVO").size(11).color(self.ui.accent()),
            text("Ajustes").size(28).color(self.ui.text_primary()),
            transitions_card,
            container(column![text("Tipografía de las Letras (Modo Telfi)").size(16), fonts_row].spacing(12))
                .padding(18)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 16.0)),
            container(column![text("Apariencia Visual").size(16), app_row].spacing(12))
                .padding(18)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 16.0)),
            container(
                column![
                    row![
                        column![
                            text("Efectos Neón en toda la app").size(16),
                            text("Ilumina bordes, barras, controles y tarjetas en tiempo real.").size(12).color(self.ui.text_secondary()),
                        ]
                        .width(Length::Fill),
                        button(text(if self.ui.neon_enabled { "Activado" } else { "Desactivado" }).size(12))
                            .padding([8, 16])
                            .style(pill_btn_style(&self.ui, self.ui.neon_enabled))
                            .on_press(Message::ToggleNeon(!self.ui.neon_enabled)),
                    ]
                    .align_y(Alignment::Center),
                    neon_presets,
                ]
                .spacing(12),
            )
            .padding(18)
            .width(Length::Fill)
            .style(|_| glass_panel_style(&self.ui, 16.0)),
            container(
                row![
                    column![
                        text("Modo totalmente transparente").size(16),
                        text("Ventana nativa transparente sobre el escritorio.").size(12).color(self.ui.text_secondary()),
                    ]
                    .width(Length::Fill),
                    button(text(if self.ui.ultra_transparent { "Activado" } else { "Desactivado" }).size(12))
                        .padding([8, 16])
                        .style(pill_btn_style(&self.ui, self.ui.ultra_transparent))
                        .on_press(Message::ToggleUltraTransparent(!self.ui.ultra_transparent)),
                ]
                .align_y(Alignment::Center),
            )
            .padding(18)
            .width(Length::Fill)
            .style(|_| glass_panel_style(&self.ui, 16.0)),
            fav_card,
            hotkey_card,
            updates_card,
            container(column![text("Estilo de visualizador suave").size(16), vis_row].spacing(12))
                .padding(18)
                .width(Length::Fill)
                .style(|_| glass_panel_style(&self.ui, 16.0)),
            credits_card,
        ]
        .spacing(14);

        scrollable(container(col).width(Length::Fill).padding([12, 24]))
            .height(Length::Fill)
            .into()
    }

    fn view_player_bar(&self) -> Element<'_, Message> {
        let accent = self.ui.accent();
        let (title_s, artist_s, cover_opt, liked, track_opt) = if let Some(ref tr) = self.active_track {
            (
                tr.title.as_str(),
                tr.artist.as_str(),
                tr.cover_url.clone(),
                self.is_liked(&tr.id),
                Some(tr.clone()),
            )
        } else {
            ("Sin reproducción activa", "Elige una canción", None, false, None)
        };

        let left = row![
            button(self.render_cover(&cover_opt, 50.0, 10.0))
                .padding(0)
                .style(ghost_btn_style())
                .on_press(Message::Nav(NavTab::NowPlaying)),
            column![
                text(title_s).size(14).color(self.ui.text_primary()),
                text(artist_s).size(12).color(self.ui.text_secondary()),
            ]
            .spacing(2)
            .width(Length::Fill),
            if let Some(tr) = track_opt {
                Element::from(
                    button(icons::heart(
                        if liked { accent } else { self.ui.text_secondary() },
                        liked,
                        15.0,
                    ))
                    .padding([6, 8])
                    .style(ghost_btn_style())
                    .on_press(Message::ToggleLike(tr)),
                )
            } else {
                Element::from(Space::with_width(0))
            },
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .width(Length::FillPortion(3));

        let max_ms = self.duration_ms.max(1) as f32;
        let cur_ms = self.seeking_ms.unwrap_or(self.pos_ms as f32).min(max_ms);

        let play_icon: Element<'_, Message> = if self.is_resolving {
            text("...").size(14).color(Color::BLACK).into()
        } else if self.is_playing {
            icons::pause(Color::BLACK, 16.0).into()
        } else {
            icons::play(Color::BLACK, 16.0).into()
        };

        let center = column![
            row![
                button(icons::shuffle(if self.shuffle { accent } else { self.ui.text_secondary() }, 14.0))
                    .padding([6, 8])
                    .style(ghost_btn_style())
                    .on_press(Message::ToggleShuffle),
                button(icons::prev(Color::WHITE, 16.0))
                    .padding([6, 10])
                    .style(ghost_btn_style())
                    .on_press(Message::PrevTrack),
                button(
                    container(play_icon)
                        .width(Length::Fixed(36.0))
                        .height(Length::Fixed(36.0))
                        .align_x(Alignment::Center)
                        .align_y(Alignment::Center),
                )
                .padding(0)
                .style(|_, status| {
                    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
                    button::Style {
                        background: Some(Background::Color(if hovered {
                            Color::from_rgb8(235, 238, 245)
                        } else {
                            Color::WHITE
                        })),
                        border: Border {
                            radius: Radius::from(999.0),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                })
                .on_press(Message::TogglePlay),
                button(icons::next(Color::WHITE, 16.0))
                    .padding([6, 10])
                    .style(ghost_btn_style())
                    .on_press(Message::NextTrack),
                button(icons::repeat(if self.repeat_one { accent } else { self.ui.text_secondary() }, 14.0))
                    .padding([6, 8])
                    .style(ghost_btn_style())
                    .on_press(Message::CycleRepeat),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            row![
                text(Self::format_ms(cur_ms as u64)).size(11).color(self.ui.text_secondary()),
                slider(0.0..=max_ms, cur_ms, Message::SeekChanged)
                    .on_release(Message::SeekReleased)
                    .style(accent_slider_style(&self.ui))
                    .width(Length::Fill),
                text(Self::format_ms(self.duration_ms)).size(11).color(self.ui.text_secondary()),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(4)
        .align_x(Alignment::Center)
        .width(Length::FillPortion(5));

        let right = row![
            button(text("Cola").size(12))
                .padding([6, 12])
                .style(pill_btn_style(&self.ui, self.queue_open))
                .on_press(Message::ToggleQueue),
            button(text("Letras").size(12))
                .padding([6, 12])
                .style(pill_btn_style(&self.ui, self.tab == NavTab::NowPlaying))
                .on_press(Message::Nav(NavTab::NowPlaying)),
            button(Element::from(icons::maximize(Color::WHITE, 14.0)))
                .padding([6, 10])
                .style(pill_btn_style(&self.ui, self.fullscreen_lyrics))
                .on_press(Message::ToggleFullscreenLyrics(!self.fullscreen_lyrics)),
            icons::volume(self.ui.text_secondary(), 15.0),
            slider(0.0..=100.0, self.volume_pct, Message::VolumeChanged)
                .style(accent_slider_style(&self.ui))
                .width(Length::Fixed(100.0)),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .width(Length::FillPortion(3));

        container(row![left, center, right].spacing(16).align_y(Alignment::Center))
            .width(Length::Fill)
            .height(Length::Fixed(82.0))
            .padding([8, 20])
            .style(|_| glass_panel_style(&self.ui, 16.0))
            .into()
    }

    fn view_fullscreen_lyrics(&self, cover_bg_opt: Option<iced_image::Handle>) -> Element<'_, Message> {
        let (date_str, time_str) = local_date_and_time();
        let top_bar = row![
            Space::with_width(Length::FillPortion(1)),
            column![
                text(date_str).size(13).color(Color::from_rgba8(255, 255, 255, 0.72)),
                text(time_str).size(42).color(Color::WHITE),
            ]
            .spacing(2)
            .align_x(Alignment::Center)
            .width(Length::FillPortion(2)),
            container(
                container(
                    row![
                        button(text(self.speed_mode.label()).size(12))
                            .padding([6, 12])
                            .style(pill_btn_style(&self.ui, self.speed_mode != PlaybackSpeedMode::Normal))
                            .on_press(Message::CycleSpeedMode),
                        button(text(if self.dsp.instrumental { "Instrumental ON" } else { "Instrumental" }).size(12))
                            .padding([6, 12])
                            .style(pill_btn_style(&self.ui, self.dsp.instrumental))
                            .on_press(Message::ToggleInstrumental(!self.dsp.instrumental)),
                        button(text("Salir (F)").size(12))
                            .padding([6, 12])
                            .style(pill_btn_style(&self.ui, false))
                            .on_press(Message::ToggleFullscreenLyrics(false)),
                        button(icons::close_x(Color::from_rgb8(248, 113, 113), 14.0))
                            .padding([6, 10])
                            .style(ghost_btn_style())
                            .on_press(Message::CloseWindow),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([6, 10])
                .style(|_| glass_panel_style(&self.ui, 999.0)),
            )
            .width(Length::FillPortion(1))
            .align_x(Alignment::End),
        ]
        .align_y(Alignment::Start)
        .width(Length::Fill);

        // Left floating queue card
        let mut qlist = column![].spacing(6);
        for (i, tr) in self.queue.iter().take(12).enumerate() {
            let up: Vec<TrackInfo> = self.queue.iter().skip(i + 1).cloned().collect();
            qlist = qlist.push(
                button(
                    row![
                        self.render_cover(&tr.cover_url, 34.0, 7.0),
                        column![
                            text(&tr.title).size(12).color(self.ui.text_primary()),
                            text(&tr.artist).size(11).color(self.ui.text_secondary()),
                        ]
                        .spacing(2),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([5, 8])
                .style(ghost_btn_style())
                .on_press(Message::PlayTrack(tr.clone(), up)),
            );
        }
        let left_queue = container(
            column![
                text("Seguir escuchando").size(12).color(self.ui.text_secondary()),
                text("Cola / Para ti").size(14).color(self.ui.text_primary()),
                scrollable(qlist).height(Length::Fill),
            ]
            .spacing(8),
        )
        .width(Length::Fixed(250.0))
        .height(Length::Fill)
        .padding(14)
        .style(|_| glass_panel_style(&self.ui, 18.0));

        // Center large synced lyrics (iPhone Apple Music style + auto-scroll)
        let (cur_sz, other_sz) = match self.lyrics_font {
            LyricsFontStyle::Condensed => (34, 22),
            LyricsFontStyle::Rounded => (30, 21),
            _ => (31, 21),
        };
        let lyrics_el: Element<'_, Message> = if self.lyrics_loading {
            text("Buscando letra sincronizada...").size(20).color(self.ui.text_secondary()).into()
        } else if let Some(ref lyr) = self.lyrics {
            if lyr.synced && !lyr.lines.is_empty() {
                let active_idx = lyr.lines.iter().rposition(|l| l.time_ms <= self.pos_ms + 220);
                let mut lcol = column![Space::with_height(80)].spacing(18).align_x(Alignment::Center);
                for (i, line) in lyr.lines.iter().enumerate() {
                    let is_cur = active_idx == Some(i);
                    let is_past = active_idx.map(|a| i < a).unwrap_or(false);
                    lcol = lcol.push(
                        button(
                            text(&line.text)
                                .size(if is_cur { cur_sz } else { other_sz })
                                .color(if is_cur {
                                    Color::WHITE
                                } else if is_past {
                                    Color::from_rgba8(255, 255, 255, 0.30)
                                } else {
                                    Color::from_rgba8(255, 255, 255, 0.56)
                                }),
                        )
                        .padding([4, 14])
                        .style(ghost_btn_style())
                        .on_press(Message::SeekToMs(line.time_ms)),
                    );
                }
                lcol = lcol.push(Space::with_height(120));
                scrollable(container(lcol).width(Length::Fill).align_x(Alignment::Center))
                    .id(self.lyrics_scroll_id.clone())
                    .height(Length::Fill)
                    .into()
            } else if let Some(ref plain) = lyr.plain_lyrics {
                scrollable(text(plain).size(20).color(Color::WHITE)).height(Length::Fill).into()
            } else {
                text("No se encontró letra confirmada.").size(19).color(self.ui.text_secondary()).into()
            }
        } else {
            text("No se encontró letra confirmada.").size(19).color(self.ui.text_secondary()).into()
        };

        let center_stage = container(lyrics_el)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .padding([8, 24]);

        let mid_row = row![left_queue, center_stage].spacing(20).height(Length::Fill);

        let bottom_dock = container(self.view_player_bar())
            .width(Length::Fixed(920.0))
            .align_x(Alignment::Center);

        let fg = container(
            column![
                top_bar,
                mid_row,
                container(bottom_dock).width(Length::Fill).align_x(Alignment::Center),
            ]
            .spacing(10)
            .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([14, 20]);

        let bg_box = container(Space::new(Length::Fill, Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb8(11, 13, 20))),
                ..Default::default()
            });

        if let Some(blur_handle) = cover_bg_opt {
            let shift_x = (self.cover_motion_phase.sin() * 14.0).round() as u16;
            let shift_y = (self.cover_motion_phase.cos() * 10.0).round() as u16;
            let cover_layer = container(
                iced_image::Image::new(blur_handle)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .content_fit(iced::ContentFit::Cover),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(iced::Padding {
                top: shift_y as f32,
                left: shift_x as f32,
                right: 0.0,
                bottom: 0.0,
            });
            let dim_alpha = (self.wallpaper_dim / 100.0).clamp(0.15, 0.85);
            let scrim = container(Space::new(Length::Fill, Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.035, 0.043, 0.063, dim_alpha))),
                    ..Default::default()
                });
            stack![bg_box, cover_layer, scrim, fg].into()
        } else {
            stack![bg_box, fg].into()
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let stage: Element<'_, Message> = match self.tab {
            NavTab::Home => self.view_home(),
            NavTab::Search => self.view_search(),
            NavTab::NowPlaying => self.view_now_playing(),
            NavTab::Artist => self.view_artist(),
            NavTab::Gems => self.view_gems(),
            NavTab::Library => self.view_library(),
            NavTab::Wallpapers => self.view_wallpapers(),
            NavTab::Equalizer => self.view_equalizer(),
            NavTab::Settings => self.view_settings(),
        };

        let mut body_row = row![
            self.view_sidebar(),
            container(stage).width(Length::Fill).height(Length::Fill),
        ]
        .spacing(10)
        .height(Length::Fill);

        if self.queue_open {
            let mut qcol = column![
                text("SEGUIR ESCUCHANDO").size(11).color(self.ui.accent()),
                text("Cola / Para ti").size(16).color(self.ui.text_primary()),
            ]
            .spacing(6);
            if self.queue.is_empty() {
                qcol = qcol.push(text("No hay canciones en cola.").size(12).color(self.ui.text_secondary()));
            } else {
                let mut qlist = column![].spacing(6);
                for (i, tr) in self.queue.iter().take(12).enumerate() {
                    let up: Vec<TrackInfo> = self.queue.iter().skip(i + 1).cloned().collect();
                    qlist = qlist.push(
                        button(
                            row![
                                self.render_cover(&tr.cover_url, 34.0, 6.0),
                                column![
                                    text(&tr.title).size(12).color(self.ui.text_primary()),
                                    text(&tr.artist).size(11).color(self.ui.text_secondary()),
                                ]
                                .spacing(2),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                        )
                        .width(Length::Fill)
                        .padding([6, 8])
                        .style(ghost_btn_style())
                        .on_press(Message::PlayTrack(tr.clone(), up)),
                    );
                }
                qcol = qcol.push(scrollable(qlist).height(Length::Fill));
            }
            let queue_panel = container(qcol)
                .width(Length::Fixed(265.0))
                .height(Length::Fill)
                .padding([14, 12])
                .style(|_| glass_panel_style(&self.ui, 16.0));
            body_row = body_row.push(queue_panel);
        }

        let root_col = column![
            self.view_titlebar(),
            container(body_row).padding([6, 10]).height(Length::Fill),
            container(self.view_player_bar()).padding([0, 10]),
        ]
        .spacing(6);

        let bg_box = container(Space::new(Length::Fill, Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(self.ui.window_bg())),
                border: Border {
                    color: self.ui.border_color(),
                    width: 1.0,
                    radius: Radius::from(16.0),
                },
                ..Default::default()
            });

        let cover_bg_opt = if !self.ui.ultra_transparent && self.ui.appearance == AppearanceMode::LiquidGlass {
            self.active_track
                .as_ref()
                .and_then(|tr| tr.cover_url.as_ref())
                .and_then(|u| self.blurred_covers.get(u))
                .cloned()
        } else {
            None
        };

        if self.fullscreen_lyrics {
            return self.view_fullscreen_lyrics(cover_bg_opt);
        }

        let fg_box = container(root_col)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([0, 0]);

        let base: Element<'_, Message> = if let Some(blur_handle) = cover_bg_opt {
            let cover_layer = iced_image::Image::new(blur_handle)
                .width(Length::Fill)
                .height(Length::Fill)
                .content_fit(iced::ContentFit::Cover);
            let dim_alpha = (self.wallpaper_dim / 100.0).clamp(0.15, 0.88);
            let scrim = container(Space::new(Length::Fill, Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.035, 0.043, 0.063, dim_alpha))),
                    ..Default::default()
                });
            stack![bg_box, cover_layer, scrim, fg_box].into()
        } else {
            stack![bg_box, fg_box].into()
        };

        let with_toast: Element<'_, Message> = if let Some(ref toast) = self.status_toast {
            let toast_el = container(
                container(text(toast).size(12).color(Color::WHITE))
                    .padding([8, 16])
                    .style(|_| glass_panel_style(&self.ui, 999.0)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Vertical::Bottom)
            .padding(iced::Padding {
                top: 0.0,
                right: 0.0,
                bottom: 96.0,
                left: 0.0,
            });
            stack![base, toast_el].into()
        } else {
            base
        };

        if self.patch_notes_open {
            let modal = container(
                container(
                    column![
                        row![
                            text(format!("Teltify Rust v{} · Notas del parche", RUST_VERSION)).size(18).color(Color::WHITE).width(Length::Fill),
                            button(icons::close_x(Color::WHITE, 14.0))
                                .padding([6, 10])
                                .style(ghost_btn_style())
                                .on_press(Message::TogglePatchNotes(false)),
                        ]
                        .align_y(Alignment::Center),
                        text("Creado por Nazaret").size(13).color(Color::from_rgb8(250, 204, 21)),
                        text("• 100% nativo en Rust (iced WGPU + WASAPI/Symphonia) en un único proceso sin WebView2.").size(13).color(self.ui.text_secondary()),
                        text("• Ecualizador de 10 bandas, Preamp, Sub-Bass, Instrumental/Karaoke y Efectos Inmersivos (8D, Sala de Conciertos, Coche, Habitación).").size(13).color(self.ui.text_secondary()),
                        text("• Modo Letras Pantalla Completa (F) con fecha/reloj, Speed Up / Slowed+Reverb, auto-scroll y portada animada.").size(13).color(self.ui.text_secondary()),
                        text("• Artistas clicables individuales, fotos de artistas y fondo adaptativo incluso en portadas blancas.").size(13).color(self.ui.text_secondary()),
                        button(text("Cerrar").size(13))
                            .padding([8, 18])
                            .style(pill_btn_style(&self.ui, true))
                            .on_press(Message::TogglePatchNotes(false)),
                    ]
                    .spacing(10),
                )
                .width(Length::Fixed(520.0))
                .padding(22)
                .style(|_| glass_panel_style(&self.ui, 18.0)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgba8(0, 0, 0, 0.65))),
                ..Default::default()
            });
            stack![with_toast, modal].into()
        } else {
            with_toast
        }
    }
}
