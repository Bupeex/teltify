use std::f32::consts::PI;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rodio::{OutputStream, OutputStreamBuilder, Sink, Source};

use crate::backend::free_stream::{
    infer_required_user_agent, resolve_validated_stream_for_track, shared_stream_http1_client,
    shared_stream_http_client, ValidatedAudioStream,
};

pub fn audio_log_dir() -> std::path::PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("Teltify")
        .join("logs")
}

pub fn audio_log_path() -> std::path::PathBuf {
    audio_log_dir().join("audio_debug.log")
}

pub fn log_audio(msg: &str) {
    use std::io::Write;
    static LOG_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    let _g = LOG_LOCK.get_or_init(|| Mutex::new(())).lock();
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let line = format!("[{}.{:03}] {}", ts_ms / 1000, ts_ms % 1000, msg);
    eprintln!("{}", line);
    let dir = audio_log_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(audio_log_path())
    {
        let _ = writeln!(f, "{}", line);
        let _ = f.flush();
    }
}

pub fn init_audio_log() {
    log_audio("=== NEW SESSION ===");
}

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpatialEffect {
    Normal,
    ClosedRoom,
    ConcertHall,
    CarSubBass,
    Surround8D,
}

#[allow(dead_code)]
impl SpatialEffect {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal / Estudio",
            Self::ClosedRoom => "Habitación cerrada",
            Self::ConcertHall => "Sala de Conciertos",
            Self::CarSubBass => "Coche / Subgraves",
            Self::Surround8D => "8D Envolvente",
        }
    }
    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Normal => "Sonido original sin coloración",
            Self::ClosedRoom => "Fiesta desde fuera (Low-pass + sala corta)",
            Self::ConcertHall => "Estadio amplio con eco espacial",
            Self::CarSubBass => "Cabina cerrada + pegada 60-100 Hz",
            Self::Surround8D => "Movimiento estéreo suave 360° (0.12 Hz)",
        }
    }
    pub const ALL: &'static [SpatialEffect] = &[
        Self::Normal,
        Self::ClosedRoom,
        Self::ConcertHall,
        Self::CarSubBass,
        Self::Surround8D,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize, Default)]
pub enum AudioEffect {
    #[default]
    Ninguno,
    Underwater,
    SlowedReverb,
    RadioTelefono,
    Echo,
    Chorus,
    Reverb,
    Audio8D,
}

impl AudioEffect {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ninguno => "Ninguno",
            Self::Underwater => "Underwater",
            Self::SlowedReverb => "Slowed + Reverb",
            Self::RadioTelefono => "Radio / Teléfono",
            Self::Echo => "Echo",
            Self::Chorus => "Chorus",
            Self::Reverb => "Reverb",
            Self::Audio8D => "8D Audio",
        }
    }
    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Ninguno => "Sonido original sin coloración",
            Self::Underwater => "Paso bajo suave y tono sumergido",
            Self::SlowedReverb => "Velocidad ~0.85x + reverb espacial",
            Self::RadioTelefono => "Filtro banda estrecha estilo radio",
            Self::Echo => "Eco con retardo y decaimiento suave",
            Self::Chorus => "Doble modulación coral estéreo",
            Self::Reverb => "Reverberación de sala cálida",
            Self::Audio8D => "Autopanning envolvente 360°",
        }
    }
    pub const ALL: &'static [AudioEffect] = &[
        Self::Ninguno,
        Self::Underwater,
        Self::SlowedReverb,
        Self::RadioTelefono,
        Self::Echo,
        Self::Chorus,
        Self::Reverb,
        Self::Audio8D,
    ];
}

impl std::fmt::Display for AudioEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Debug)]
pub struct DspParams {
    pub eq_enabled: bool,
    pub eq_bands: [f32; 10], // -12..+12 dB
    pub auto_preamp: bool,
    pub preamp_db: f32,       // 0..18 dB
    pub bass_boost_db: f32,   // 0..15 dB
    pub instrumental: bool,
    pub spatial: SpatialEffect,
    pub audio_effect: AudioEffect,
    pub effect_intensity: f32, // 0.0..1.0
}

impl Default for DspParams {
    fn default() -> Self {
        Self {
            eq_enabled: false,
            eq_bands: [0.0; 10],
            auto_preamp: true,
            preamp_db: 0.0,
            bass_boost_db: 0.0,
            instrumental: false,
            spatial: SpatialEffect::Normal,
            audio_effect: AudioEffect::Ninguno,
            effect_intensity: 0.65,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AudioSnapshot {
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub finished_naturally: bool,
    pub recover_pos_ms: Option<u64>,
    pub spectrum: [f32; 32],
}

struct StreamBufInner {
    data: Vec<u8>,
    eof: bool,
    cancelled: bool,
    error: Option<String>,
    total_len: Option<u64>,
}

struct ProgressiveStreamReader {
    shared: Arc<(Mutex<StreamBufInner>, Condvar)>,
    pos: u64,
}

impl ProgressiveStreamReader {
    fn new(shared: Arc<(Mutex<StreamBufInner>, Condvar)>) -> Self {
        Self { shared, pos: 0 }
    }
}

impl Read for ProgressiveStreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().map_err(|_| io::Error::other("lock poisoned"))?;
        loop {
            if guard.cancelled {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            if let Some(ref err) = guard.error {
                return Err(io::Error::other(err.clone()));
            }
            let avail = guard.data.len() as u64;
            if self.pos < avail {
                let start = self.pos as usize;
                let n = buf.len().min(guard.data.len() - start);
                buf[..n].copy_from_slice(&guard.data[start..start + n]);
                self.pos += n as u64;
                return Ok(n);
            }
            if guard.eof {
                return Ok(0);
            }
            guard = cv.wait(guard).map_err(|_| io::Error::other("lock poisoned"))?;
        }
    }
}

impl Seek for ProgressiveStreamReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().map_err(|_| io::Error::other("lock poisoned"))?;
        let target: i64 = match pos {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::Current(delta) => self.pos as i64 + delta,
            SeekFrom::End(delta) => {
                let known_len = guard
                    .total_len
                    .or_else(|| if guard.eof { Some(guard.data.len() as u64) } else { None });
                if let Some(total) = known_len {
                    total as i64 + delta
                } else {
                    let deadline = Instant::now() + Duration::from_millis(2000);
                    while !guard.eof && !guard.cancelled && guard.error.is_none() {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        let (g2, _) = cv.wait_timeout(guard, rem).map_err(|_| io::Error::other("lock poisoned"))?;
                        guard = g2;
                    }
                    guard.data.len() as i64 + delta
                }
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        let target_u64 = target as u64;
        let deadline = Instant::now() + Duration::from_millis(2000);
        while target_u64 > guard.data.len() as u64 && !guard.eof && !guard.cancelled && guard.error.is_none() {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (g2, _) = cv.wait_timeout(guard, rem).map_err(|_| io::Error::other("lock poisoned"))?;
            guard = g2;
        }
        self.pos = target_u64.min(guard.data.len() as u64);
        Ok(self.pos)
    }
}

struct AudioProbeStats {
    frames_a: AtomicU64,
    nan_a: AtomicU64,
    peak_a_x10000: AtomicU64,
    nan_b: AtomicU64,
    peak_b_x10000: AtomicU64,
    nan_c: AtomicU64,
    peak_c_x10000: AtomicU64,
    range_req_count: AtomicU64,
    last_http_status: AtomicU64,
    range_mismatch: AtomicU64,
    content_length: AtomicU64,
    wasapi_callbacks: AtomicU64,
}

impl AudioProbeStats {
    fn new() -> Self {
        Self {
            frames_a: AtomicU64::new(0),
            nan_a: AtomicU64::new(0),
            peak_a_x10000: AtomicU64::new(0),
            nan_b: AtomicU64::new(0),
            peak_b_x10000: AtomicU64::new(0),
            nan_c: AtomicU64::new(0),
            peak_c_x10000: AtomicU64::new(0),
            range_req_count: AtomicU64::new(0),
            last_http_status: AtomicU64::new(0),
            range_mismatch: AtomicU64::new(0),
            content_length: AtomicU64::new(0),
            wasapi_callbacks: AtomicU64::new(0),
        }
    }
    fn reset_window(&self) -> (u64, u64, f32, u64, f32, u64, f32, u64) {
        let fa = self.frames_a.swap(0, Ordering::Relaxed);
        let na = self.nan_a.swap(0, Ordering::Relaxed);
        let pa = self.peak_a_x10000.swap(0, Ordering::Relaxed) as f32 / 10000.0;
        let nb = self.nan_b.swap(0, Ordering::Relaxed);
        let pb = self.peak_b_x10000.swap(0, Ordering::Relaxed) as f32 / 10000.0;
        let nc = self.nan_c.swap(0, Ordering::Relaxed);
        let pc = self.peak_c_x10000.swap(0, Ordering::Relaxed) as f32 / 10000.0;
        let wc = self.wasapi_callbacks.swap(0, Ordering::Relaxed);
        (fa, na, pa, nb, pb, nc, pc, wc)
    }
}

#[derive(Clone, Copy)]
struct BiquadState {
    z1: f32,
    z2: f32,
}

impl BiquadState {
    fn new() -> Self {
        Self { z1: 0.0, z2: 0.0 }
    }
    #[inline]
    fn process(&mut self, x: f32, b0: f32, b1: f32, b2: f32, a1: f32, a2: f32) -> f32 {
        if !x.is_finite() || !self.z1.is_finite() || !self.z2.is_finite() {
            self.z1 = 0.0;
            self.z2 = 0.0;
            return 0.0;
        }
        let y = b0 * x + self.z1;
        self.z1 = b1 * x - a1 * y + self.z2;
        self.z2 = b2 * x - a2 * y;
        if !y.is_finite() || !self.z1.is_finite() || !self.z2.is_finite() {
            self.z1 = 0.0;
            self.z2 = 0.0;
            return 0.0;
        }
        y
    }
}

fn peaking_coeffs(sr: f32, freq: f32, q: f32, gain_db: f32) -> (f32, f32, f32, f32, f32) {
    let sr_safe = sr.max(8000.0);
    let q_safe = q.max(0.1);
    let a = 10.0_f32.powf(gain_db.clamp(-24.0, 24.0) / 40.0);
    let w0 = 2.0 * PI * freq.clamp(20.0, sr_safe * 0.48) / sr_safe;
    let alpha = w0.sin() / (2.0 * q_safe);
    let cos_w0 = w0.cos();
    let b0 = 1.0 + alpha * a;
    let b1 = -2.0 * cos_w0;
    let b2 = 1.0 - alpha * a;
    let a0 = (1.0 + alpha / a).max(1e-6);
    let a1 = -2.0 * cos_w0;
    let a2 = 1.0 - alpha / a;
    (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
}

fn lowpass_coeffs(sr: f32, freq: f32, q: f32) -> (f32, f32, f32, f32, f32) {
    let sr_safe = sr.max(8000.0);
    let q_safe = q.max(0.1);
    let w0 = 2.0 * PI * freq.clamp(20.0, sr_safe * 0.48) / sr_safe;
    let alpha = w0.sin() / (2.0 * q_safe);
    let cos_w0 = w0.cos();
    let b1 = 1.0 - cos_w0;
    let b0 = b1 * 0.5;
    let b2 = b0;
    let a0 = (1.0 + alpha).max(1e-6);
    let a1 = -2.0 * cos_w0;
    let a2 = 1.0 - alpha;
    (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
}

fn highpass_coeffs(sr: f32, freq: f32, q: f32) -> (f32, f32, f32, f32, f32) {
    let sr_safe = sr.max(8000.0);
    let q_safe = q.max(0.1);
    let w0 = 2.0 * PI * freq.clamp(20.0, sr_safe * 0.48) / sr_safe;
    let alpha = w0.sin() / (2.0 * q_safe);
    let cos_w0 = w0.cos();
    let b0 = (1.0 + cos_w0) * 0.5;
    let b1 = -(1.0 + cos_w0);
    let b2 = b0;
    let a0 = (1.0 + alpha).max(1e-6);
    let a1 = -2.0 * cos_w0;
    let a2 = 1.0 - alpha;
    (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
}

struct DspChainSource<S> {
    inner: S,
    channels: u16,
    sample_rate: u32,
    dsp: Arc<Mutex<DspParams>>,
    cached_dsp: DspParams,
    smoothed_eq_bands: [f32; 10],
    smoothed_intensity: f32,
    spectrum: Arc<Mutex<[f32; 32]>>,
    acc: [f32; 32],
    sample_idx: usize,
    band_idx: usize,
    // Per-channel filters (L/R)
    eq_states: [[BiquadState; 10]; 2],
    bass_states: [BiquadState; 2],
    bass_swap_states: [BiquadState; 2],
    bass_swap_db: Arc<Mutex<f32>>,
    cached_bass_swap_db: f32,
    lp_states: [BiquadState; 2],
    underwater_lp1: [BiquadState; 2],
    underwater_lp2: [BiquadState; 2],
    radio_hp: [BiquadState; 2],
    radio_hp2: [BiquadState; 2],
    radio_lp: [BiquadState; 2],
    radio_lp2: [BiquadState; 2],
    echo_lp: [BiquadState; 2],
    // Stereo pair buffer for Mid/Side & 8D panning
    pending_r: Option<f32>,
    phase_8d: f32,
    chorus_phase: f32,
    // Pre-allocated delay buffers (zero allocations in audio callback)
    delay_buf: Vec<f32>,
    delay_pos: usize,
    echo_buf_l: Vec<f32>,
    echo_buf_r: Vec<f32>,
    echo_pos_l: usize,
    echo_pos_r: usize,
    chorus_buf_l: Vec<f32>,
    chorus_buf_r: Vec<f32>,
    chorus_pos: usize,
    reverb_buf_l: Vec<f32>,
    reverb_buf_r: Vec<f32>,
    reverb_pos: usize,
    // Freeverb-style 4 comb + 2 allpass per channel (pre-allocated)
    comb_l: [Vec<f32>; 4],
    comb_r: [Vec<f32>; 4],
    comb_pos_l: [usize; 4],
    comb_pos_r: [usize; 4],
    comb_damp_l: [f32; 4],
    comb_damp_r: [f32; 4],
    allpass_l: [Vec<f32>; 2],
    allpass_r: [Vec<f32>; 2],
    allpass_pos_l: [usize; 2],
    allpass_pos_r: [usize; 2],
    dbg_frames: usize,
    dbg_in_sq: f64,
    dbg_out_sq: f64,
    dbg_max_delta: f32,
    counter: usize,
    probe: Arc<AudioProbeStats>,
    target_vol_bits: Arc<AtomicU32>,
    desired_playing: Arc<AtomicBool>,
    smoothed_vol: f32,
    fade_gain: f32,
}

impl<S> DspChainSource<S>
where
    S: Source<Item = f32>,
{
    fn new(
        inner: S,
        dsp: Arc<Mutex<DspParams>>,
        spectrum: Arc<Mutex<[f32; 32]>>,
        bass_swap_db: Arc<Mutex<f32>>,
        probe: Arc<AudioProbeStats>,
    ) -> Self {
        let channels = inner.channels().max(1);
        let sample_rate = inner.sample_rate().max(8000);
        let delay_len = (sample_rate as usize * 2 * 95) / 1000; // ~95ms stereo delay
        let echo_len_l = ((sample_rate as usize * 320) / 1000).max(128);
        let echo_len_r = ((sample_rate as usize * 365) / 1000).max(128);
        let chorus_len = ((sample_rate as usize * 50) / 1000).max(64);
        let reverb_len = ((sample_rate as usize * 180) / 1000).max(256);
        let sr_scale = (sample_rate as f32 / 44100.0).max(0.25);
        let comb_lens_l = [1116usize, 1188, 1277, 1356].map(|n| ((n as f32 * sr_scale).round() as usize).max(32));
        let comb_lens_r = [1116usize + 23, 1188 + 23, 1277 + 23, 1356 + 23].map(|n| ((n as f32 * sr_scale).round() as usize).max(32));
        let ap_lens_l = [556usize, 441].map(|n| ((n as f32 * sr_scale).round() as usize).max(16));
        let ap_lens_r = [556usize + 23, 441 + 23].map(|n| ((n as f32 * sr_scale).round() as usize).max(16));
        let cached_dsp = dsp.lock().map(|g| g.clone()).unwrap_or_default();
        let smoothed_eq_bands = cached_dsp.eq_bands;
        let smoothed_intensity = cached_dsp.effect_intensity.clamp(0.0, 1.0);
        let cached_bass_swap_db = bass_swap_db.lock().map(|g| *g).unwrap_or(0.0);
        Self {
            inner,
            channels,
            sample_rate,
            dsp,
            cached_dsp,
            smoothed_eq_bands,
            smoothed_intensity,
            spectrum,
            acc: [0.0; 32],
            sample_idx: 0,
            band_idx: 0,
            eq_states: [[BiquadState::new(); 10]; 2],
            bass_states: [BiquadState::new(); 2],
            bass_swap_states: [BiquadState::new(); 2],
            bass_swap_db,
            cached_bass_swap_db,
            lp_states: [BiquadState::new(); 2],
            underwater_lp1: [BiquadState::new(); 2],
            underwater_lp2: [BiquadState::new(); 2],
            radio_hp: [BiquadState::new(); 2],
            radio_hp2: [BiquadState::new(); 2],
            radio_lp: [BiquadState::new(); 2],
            radio_lp2: [BiquadState::new(); 2],
            echo_lp: [BiquadState::new(); 2],
            pending_r: None,
            phase_8d: 0.0,
            chorus_phase: 0.0,
            delay_buf: vec![0.0; delay_len.max(64)],
            delay_pos: 0,
            echo_buf_l: vec![0.0; echo_len_l],
            echo_buf_r: vec![0.0; echo_len_r],
            echo_pos_l: 0,
            echo_pos_r: 0,
            chorus_buf_l: vec![0.0; chorus_len],
            chorus_buf_r: vec![0.0; chorus_len],
            chorus_pos: 0,
            reverb_buf_l: vec![0.0; reverb_len],
            reverb_buf_r: vec![0.0; reverb_len],
            reverb_pos: 0,
            comb_l: comb_lens_l.map(|n| vec![0.0; n]),
            comb_r: comb_lens_r.map(|n| vec![0.0; n]),
            comb_pos_l: [0; 4],
            comb_pos_r: [0; 4],
            comb_damp_l: [0.0; 4],
            comb_damp_r: [0.0; 4],
            allpass_l: ap_lens_l.map(|n| vec![0.0; n]),
            allpass_r: ap_lens_r.map(|n| vec![0.0; n]),
            allpass_pos_l: [0; 2],
            allpass_pos_r: [0; 2],
            dbg_frames: 0,
            dbg_in_sq: 0.0,
            dbg_out_sq: 0.0,
            dbg_max_delta: 0.0,
            counter: 0,
            probe,
            target_vol_bits: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            desired_playing: Arc::new(AtomicBool::new(true)),
            smoothed_vol: 1.0,
            fade_gain: 0.0,
        }
    }

    fn with_lockfree(
        mut self,
        target_vol_bits: Arc<AtomicU32>,
        desired_playing: Arc<AtomicBool>,
    ) -> Self {
        let init_v = f32::from_bits(target_vol_bits.load(Ordering::Relaxed));
        self.smoothed_vol = if init_v.is_finite() { init_v.clamp(0.0, 1.0) } else { 0.5 };
        self.fade_gain = if desired_playing.load(Ordering::Relaxed) { 1.0 } else { 0.0 };
        self.target_vol_bits = target_vol_bits;
        self.desired_playing = desired_playing;
        self
    }

    fn process_frame(&mut self, l_in: f32, r_in: f32) -> (f32, f32) {
        let sr = self.sample_rate as f32;
        let mut l = if l_in.is_finite() { l_in } else { 0.0 };
        let mut r = if r_in.is_finite() { r_in } else { 0.0 };

        // 1. Preamp
        if self.cached_dsp.preamp_db > 0.05 {
            let g = 10.0_f32.powf(self.cached_dsp.preamp_db / 20.0);
            l *= g;
            r *= g;
        }

        // 2. Sub-Bass boost (85 Hz)
        let extra_bass = match self.cached_dsp.spatial {
            SpatialEffect::CarSubBass => 5.5,
            _ => 0.0,
        };
        let total_bass = (self.cached_dsp.bass_boost_db + extra_bass).clamp(0.0, 18.0);
        if total_bass > 0.1 {
            let (b0, b1, b2, a1, a2) = peaking_coeffs(sr, 85.0, 0.8, total_bass);
            l = self.bass_states[0].process(l, b0, b1, b2, a1, a2);
            r = self.bass_states[1].process(r, b0, b1, b2, a1, a2);
        }

        // 2b. Automix Bass-Swap (< 140 Hz, strictly <= 0 dB)
        if self.cached_bass_swap_db < -0.05 {
            let (b0, b1, b2, a1, a2) = peaking_coeffs(sr, 140.0, 0.707, self.cached_bass_swap_db);
            l = self.bass_swap_states[0].process(l, b0, b1, b2, a1, a2);
            r = self.bass_swap_states[1].process(r, b0, b1, b2, a1, a2);
        }

        // Smooth coefficient ramping for EQ & effect intensity (prevents clicks/pops)
        for bi in 0..10 {
            let target_db = if self.cached_dsp.eq_enabled {
                self.cached_dsp.eq_bands[bi].clamp(-12.0, 12.0)
            } else {
                0.0
            };
            self.smoothed_eq_bands[bi] += (target_db - self.smoothed_eq_bands[bi]) * 0.004;
        }
        let target_wet = self.cached_dsp.effect_intensity.clamp(0.0, 1.0);
        self.smoothed_intensity += (target_wet - self.smoothed_intensity) * 0.004;

        // 3. 10-band EQ + Auto preamp
        if self.cached_dsp.eq_enabled {
            if self.cached_dsp.auto_preamp {
                let max_pos = self.smoothed_eq_bands.iter().copied().fold(0.0_f32, f32::max);
                if max_pos > 0.05 {
                    let att = 10.0_f32.powf((-max_pos * 0.75) / 20.0);
                    l *= att;
                    r *= att;
                }
            }
            const FREQS: [f32; 10] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
            for (bi, &freq) in FREQS.iter().enumerate() {
                let db = self.smoothed_eq_bands[bi];
                if db.abs() > 0.08 {
                    let (b0, b1, b2, a1, a2) = peaking_coeffs(sr, freq, 1.15, db);
                    l = self.eq_states[0][bi].process(l, b0, b1, b2, a1, a2);
                    r = self.eq_states[1][bi].process(r, b0, b1, b2, a1, a2);
                }
            }
        }

        // 4. Instrumental / Karaoke (Mid-Side attenuation keeping sub-bass punch)
        if self.cached_dsp.instrumental {
            let side = (l - r) * 0.5;
            let mid = (l + r) * 0.5;
            // Keep 20% mid for bass/kick body + boosted stereo side
            let out_l = side * 1.18 + mid * 0.16;
            let out_r = -side * 1.18 + mid * 0.16;
            l = out_l;
            r = out_r;
        }

        // 5. Real DSP Audio Effects (dry/wet controlled by smoothed_intensity)
        let wet = self.smoothed_intensity;
        let eff_in_l = l;
        let eff_in_r = r;
        match self.cached_dsp.audio_effect {
            AudioEffect::Ninguno => {}
            AudioEffect::Underwater => {
                let cutoff = (900.0 - 520.0 * wet).clamp(360.0, 950.0);
                let (b0, b1, b2, a1, a2) = lowpass_coeffs(sr, cutoff, 1.05);
                let wl1 = self.underwater_lp1[0].process(l, b0, b1, b2, a1, a2);
                let wr1 = self.underwater_lp1[1].process(r, b0, b1, b2, a1, a2);
                let wl2 = self.underwater_lp2[0].process(wl1, b0, b1, b2, a1, a2);
                let wr2 = self.underwater_lp2[1].process(wr1, b0, b1, b2, a1, a2);
                let rlen = self.reverb_buf_l.len();
                let tap = (self.reverb_pos + rlen - (rlen / 3)) % rlen;
                let tail_l = self.reverb_buf_l[tap];
                let tail_r = self.reverb_buf_r[tap];
                self.reverb_buf_l[self.reverb_pos] = (wl2 + tail_r * 0.25).clamp(-1.0, 1.0);
                self.reverb_buf_r[self.reverb_pos] = (wr2 + tail_l * 0.25).clamp(-1.0, 1.0);
                self.reverb_pos = (self.reverb_pos + 1) % rlen;
                let eff_l = wl2 * 0.92 + tail_l * 0.14;
                let eff_r = wr2 * 0.92 + tail_r * 0.14;
                let mix = (0.35 + 0.65 * wet).clamp(0.0, 1.0);
                l = l * (1.0 - mix) + eff_l * mix;
                r = r * (1.0 - mix) + eff_r * mix;
            }
            AudioEffect::RadioTelefono => {
                let (hb0, hb1, hb2, ha1, ha2) = highpass_coeffs(sr, 540.0, 0.85);
                let (lb0, lb1, lb2, la1, la2) = lowpass_coeffs(sr, 2650.0, 0.85);
                let hl1 = self.radio_hp[0].process(l, hb0, hb1, hb2, ha1, ha2);
                let hr1 = self.radio_hp[1].process(r, hb0, hb1, hb2, ha1, ha2);
                let hl2 = self.radio_hp2[0].process(hl1, hb0, hb1, hb2, ha1, ha2);
                let hr2 = self.radio_hp2[1].process(hr1, hb0, hb1, hb2, ha1, ha2);
                let ll1 = self.radio_lp[0].process(hl2, lb0, lb1, lb2, la1, la2);
                let lr1 = self.radio_lp[1].process(hr2, lb0, lb1, lb2, la1, la2);
                let ll2 = self.radio_lp2[0].process(ll1, lb0, lb1, lb2, la1, la2);
                let lr2 = self.radio_lp2[1].process(lr1, lb0, lb1, lb2, la1, la2);
                let sat_l = (ll2 * 1.45).tanh() * 0.88;
                let sat_r = (lr2 * 1.45).tanh() * 0.88;
                let mix = (0.35 + 0.65 * wet).clamp(0.0, 1.0);
                l = l * (1.0 - mix) + sat_l * mix;
                r = r * (1.0 - mix) + sat_r * mix;
            }
            AudioEffect::Echo => {
                let elen_l = self.echo_buf_l.len();
                let elen_r = self.echo_buf_r.len();
                let dl = self.echo_buf_l[self.echo_pos_l];
                let dr = self.echo_buf_r[self.echo_pos_r];
                let (b0, b1, b2, a1, a2) = lowpass_coeffs(sr, 3500.0, 0.707);
                let fl = self.echo_lp[0].process(dl, b0, b1, b2, a1, a2);
                let fr = self.echo_lp[1].process(dr, b0, b1, b2, a1, a2);
                let fb = (0.35 + 0.23 * wet).clamp(0.30, 0.58);
                self.echo_buf_l[self.echo_pos_l] = (l + fl * fb).clamp(-1.0, 1.0);
                self.echo_buf_r[self.echo_pos_r] = (r + fr * fb).clamp(-1.0, 1.0);
                self.echo_pos_l = (self.echo_pos_l + 1) % elen_l;
                self.echo_pos_r = (self.echo_pos_r + 1) % elen_r;
                let mix = (0.25 + 0.35 * wet).clamp(0.0, 0.60);
                l = l * (1.0 - mix * 0.25) + fl * mix;
                r = r * (1.0 - mix * 0.25) + fr * mix;
            }
            AudioEffect::Chorus => {
                let clen = self.chorus_buf_l.len();
                self.chorus_buf_l[self.chorus_pos] = l;
                self.chorus_buf_r[self.chorus_pos] = r;
                self.chorus_phase = (self.chorus_phase + (2.0 * PI * 1.05) / sr) % (2.0 * PI);
                let base_samp = (0.020 * sr).clamp(8.0, (clen as f32) * 0.55);
                let depth_samp = (0.007 * sr).clamp(2.0, (clen as f32) * 0.30);
                let delay_l = (base_samp + self.chorus_phase.sin() * depth_samp).clamp(1.0, (clen - 2) as f32);
                let delay_r = (base_samp + (self.chorus_phase + PI * 0.5).sin() * depth_samp).clamp(1.0, (clen - 2) as f32);
                let read_lerp = |buf: &[f32], pos: usize, d: f32| -> f32 {
                    let i0 = d.floor() as usize;
                    let frac = d - (i0 as f32);
                    let idx0 = (pos + clen - i0) % clen;
                    let idx1 = (pos + clen - (i0 + 1)) % clen;
                    buf[idx0] * (1.0 - frac) + buf[idx1] * frac
                };
                let cl = read_lerp(&self.chorus_buf_l, self.chorus_pos, delay_l);
                let cr = read_lerp(&self.chorus_buf_r, self.chorus_pos, delay_r);
                self.chorus_pos = (self.chorus_pos + 1) % clen;
                let mix = (0.35 + 0.25 * wet).clamp(0.0, 0.60);
                l = l * (1.0 - mix * 0.5) + cl * mix;
                r = r * (1.0 - mix * 0.5) + cr * mix;
            }
            AudioEffect::Reverb | AudioEffect::SlowedReverb => {
                let room = 0.86_f32;
                let damp1 = 0.35_f32;
                let damp2 = 1.0 - damp1;
                let mut acc_l = 0.0_f32;
                let mut acc_r = 0.0_f32;
                for i in 0..4 {
                    let cl = self.comb_l[i].len();
                    let pl = self.comb_pos_l[i];
                    let out_l = self.comb_l[i][pl];
                    self.comb_damp_l[i] = out_l * damp2 + self.comb_damp_l[i] * damp1;
                    self.comb_l[i][pl] = (l * 0.35 + self.comb_damp_l[i] * room).clamp(-1.0, 1.0);
                    self.comb_pos_l[i] = (pl + 1) % cl;
                    acc_l += out_l;

                    let cr = self.comb_r[i].len();
                    let pr = self.comb_pos_r[i];
                    let out_r = self.comb_r[i][pr];
                    self.comb_damp_r[i] = out_r * damp2 + self.comb_damp_r[i] * damp1;
                    self.comb_r[i][pr] = (r * 0.35 + self.comb_damp_r[i] * room).clamp(-1.0, 1.0);
                    self.comb_pos_r[i] = (pr + 1) % cr;
                    acc_r += out_r;
                }
                let mut wet_l = acc_l * 0.32;
                let mut wet_r = acc_r * 0.32;
                for i in 0..2 {
                    let al = self.allpass_l[i].len();
                    let pl = self.allpass_pos_l[i];
                    let bufl = self.allpass_l[i][pl];
                    let out_l = -wet_l + bufl;
                    self.allpass_l[i][pl] = (wet_l + bufl * 0.5).clamp(-1.0, 1.0);
                    self.allpass_pos_l[i] = (pl + 1) % al;
                    wet_l = out_l;

                    let ar = self.allpass_r[i].len();
                    let pr = self.allpass_pos_r[i];
                    let bufr = self.allpass_r[i][pr];
                    let out_r = -wet_r + bufr;
                    self.allpass_r[i][pr] = (wet_r + bufr * 0.5).clamp(-1.0, 1.0);
                    self.allpass_pos_r[i] = (pr + 1) % ar;
                    wet_r = out_r;
                }
                let mix = (0.28 + 0.30 * wet).clamp(0.0, 0.58);
                l = l * (1.0 - mix * 0.40) + wet_l * mix;
                r = r * (1.0 - mix * 0.40) + wet_r * mix;
            }
            AudioEffect::Audio8D => {
                self.phase_8d = (self.phase_8d + (2.0 * PI * 0.14) / sr) % (2.0 * PI);
                let norm_pan = self.phase_8d.sin() * 0.5 + 0.5;
                let theta = norm_pan * std::f32::consts::FRAC_PI_2;
                let floor = if wet >= 0.98 { 0.0 } else { 0.12 };
                let target_gl = (theta.cos()).max(floor);
                let target_gr = (theta.sin()).max(floor);
                let gl = 1.0 * (1.0 - wet) + target_gl * wet * 1.15;
                let gr = 1.0 * (1.0 - wet) + target_gr * wet * 1.15;
                let rlen = self.reverb_buf_l.len();
                let tap = (self.reverb_pos + rlen - (rlen / 3)) % rlen;
                let tail_l = self.reverb_buf_l[tap];
                let tail_r = self.reverb_buf_r[tap];
                self.reverb_buf_l[self.reverb_pos] = (l * gl + tail_r * 0.24).clamp(-1.0, 1.0);
                self.reverb_buf_r[self.reverb_pos] = (r * gr + tail_l * 0.24).clamp(-1.0, 1.0);
                self.reverb_pos = (self.reverb_pos + 1) % rlen;
                l = l * gl + tail_l * (0.22 * wet);
                r = r * gr + tail_r * (0.22 * wet);
            }
        }
        if self.cached_dsp.audio_effect != AudioEffect::Ninguno {
            self.dbg_frames += 1;
            self.dbg_in_sq += (eff_in_l * eff_in_l + eff_in_r * eff_in_r) as f64 * 0.5;
            self.dbg_out_sq += (l * l + r * r) as f64 * 0.5;
            let d = (l - eff_in_l).abs().max((r - eff_in_r).abs());
            if d > self.dbg_max_delta {
                self.dbg_max_delta = d;
            }
            if self.dbg_frames >= (self.sample_rate as usize).max(8000) {
                let n = self.dbg_frames as f64;
                let rms_in = (self.dbg_in_sq / n).sqrt() as f32;
                let rms_out = (self.dbg_out_sq / n).sqrt() as f32;
                log_audio(&format!(
                    "[DSP_EFFECT_DEBUG] effect={} intensity={:.2} sr={} ch={} rms_before={:.4} rms_after={:.4} max_abs_delta={:.4}",
                    self.cached_dsp.audio_effect.label(),
                    wet,
                    self.sample_rate,
                    self.channels,
                    rms_in,
                    rms_out,
                    self.dbg_max_delta
                ));
                self.dbg_frames = 0;
                self.dbg_in_sq = 0.0;
                self.dbg_out_sq = 0.0;
                self.dbg_max_delta = 0.0;
            }
        }

        // 5b. Legacy Spatial / Immersive Effects (if active)
        match self.cached_dsp.spatial {
            SpatialEffect::Normal => {}
            SpatialEffect::ClosedRoom => {
                let (b0, b1, b2, a1, a2) = lowpass_coeffs(sr, 950.0, 0.707);
                l = self.lp_states[0].process(l, b0, b1, b2, a1, a2) * 0.92;
                r = self.lp_states[1].process(r, b0, b1, b2, a1, a2) * 0.92;
            }
            SpatialEffect::ConcertHall => {
                let dlen = self.delay_buf.len();
                let next_pos = (self.delay_pos + 1) % dlen;
                let dl = self.delay_buf[self.delay_pos];
                let dr = self.delay_buf[next_pos];
                self.delay_buf[self.delay_pos] = (l + dl * 0.36).clamp(-1.0, 1.0);
                self.delay_buf[next_pos] = (r + dr * 0.36).clamp(-1.0, 1.0);
                self.delay_pos = (self.delay_pos + 2) % dlen;
                l = l * 0.84 + dr * 0.28;
                r = r * 0.84 + dl * 0.28;
            }
            SpatialEffect::CarSubBass => {}
            SpatialEffect::Surround8D => {
                self.phase_8d = (self.phase_8d + (2.0 * PI * 0.12) / sr) % (2.0 * PI);
                let pan = self.phase_8d.sin() * 0.5 + 0.5; // 0..1
                let gl = (1.0 - pan * 0.65).clamp(0.35, 1.15);
                let gr = (0.35 + pan * 0.65).clamp(0.35, 1.15);
                l *= gl;
                r *= gr;
            }
        }

        // Soft limiter to prevent clipping + final NaN guard + filter state reset on NaN/Inf
        if !l.is_finite() || !r.is_finite() {
            self.eq_states = [[BiquadState::new(); 10]; 2];
            self.bass_states = [BiquadState::new(); 2];
            self.bass_swap_states = [BiquadState::new(); 2];
            self.lp_states = [BiquadState::new(); 2];
            self.underwater_lp1 = [BiquadState::new(); 2];
            self.underwater_lp2 = [BiquadState::new(); 2];
            self.radio_hp = [BiquadState::new(); 2];
            self.radio_hp2 = [BiquadState::new(); 2];
            self.radio_lp = [BiquadState::new(); 2];
            self.radio_lp2 = [BiquadState::new(); 2];
            self.echo_lp = [BiquadState::new(); 2];
            self.delay_buf.fill(0.0);
            self.echo_buf_l.fill(0.0);
            self.echo_buf_r.fill(0.0);
            self.chorus_buf_l.fill(0.0);
            self.chorus_buf_r.fill(0.0);
            for b in &mut self.comb_l { b.fill(0.0); }
            for b in &mut self.comb_r { b.fill(0.0); }
            self.comb_damp_l = [0.0; 4];
            self.comb_damp_r = [0.0; 4];
            for b in &mut self.allpass_l { b.fill(0.0); }
            for b in &mut self.allpass_r { b.fill(0.0); }
            self.reverb_buf_l.fill(0.0);
            self.reverb_buf_r.fill(0.0);
        }
        let ol = if l.is_finite() { l.tanh().clamp(-1.0, 1.0) } else { 0.0 };
        let or = if r.is_finite() { r.tanh().clamp(-1.0, 1.0) } else { 0.0 };
        (ol, or)
    }
}

impl<S> Iterator for DspChainSource<S>
where
    S: Source<Item = f32>,
{
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if let Some(pr) = self.pending_r.take() {
            return Some(pr);
        }
        self.counter += 1;
        if self.counter >= 512 {
            self.counter = 0;
            if let Ok(g) = self.dsp.try_lock() {
                self.cached_dsp = g.clone();
            }
            if let Ok(b) = self.bass_swap_db.try_lock() {
                self.cached_bass_swap_db = *b;
            }
        }
        // Lock-free smoothed volume + soft-pause envelope (16ms ramp, zero WASAPI pause/play spam)
        let raw_v = f32::from_bits(self.target_vol_bits.load(Ordering::Relaxed));
        let target_v = if raw_v.is_finite() { raw_v.clamp(0.0, 1.0) } else { 0.5 };
        if !self.smoothed_vol.is_finite() {
            self.smoothed_vol = target_v;
        }
        let alpha = 0.004_f32;
        self.smoothed_vol += (target_v - self.smoothed_vol) * alpha;

        let want_play = self.desired_playing.load(Ordering::Relaxed);
        let fade_step = 1.0_f32 / ((self.sample_rate as f32 * 0.016).max(64.0));
        if !self.fade_gain.is_finite() {
            self.fade_gain = if want_play { 1.0 } else { 0.0 };
        }
        if want_play {
            self.fade_gain = (self.fade_gain + fade_step).min(1.0);
        } else {
            self.fade_gain = (self.fade_gain - fade_step).max(0.0);
        }

        if !want_play && self.fade_gain <= 0.0001 {
            self.probe.wasapi_callbacks.fetch_add(1, Ordering::Relaxed);
            if self.channels >= 2 {
                self.pending_r = Some(0.0);
            }
            return Some(0.0);
        }

        let l_in = self.inner.next()?;
        let r_in = if self.channels >= 2 {
            self.inner.next().unwrap_or(l_in)
        } else {
            l_in
        };
        self.probe.frames_a.fetch_add(1, Ordering::Relaxed);
        self.probe.wasapi_callbacks.fetch_add(1, Ordering::Relaxed);
        if !l_in.is_finite() || !r_in.is_finite() {
            self.probe.nan_a.fetch_add(1, Ordering::Relaxed);
        } else {
            let pa = (l_in.abs().max(r_in.abs()) * 10000.0) as u64;
            let _ = self.probe.peak_a_x10000.fetch_max(pa, Ordering::Relaxed);
        }
        let (l_dsp, r_dsp) = self.process_frame(l_in, r_in);
        let total_gain = (self.smoothed_vol * self.fade_gain).clamp(0.0, 1.0);
        let l_out = if l_dsp.is_finite() { l_dsp * total_gain } else { 0.0 };
        let r_out = if r_dsp.is_finite() { r_dsp * total_gain } else { 0.0 };
        if !l_out.is_finite() || !r_out.is_finite() {
            self.probe.nan_b.fetch_add(1, Ordering::Relaxed);
        } else {
            let pb = (l_dsp.abs().max(r_dsp.abs()) * 10000.0) as u64;
            let pc = (l_out.abs().max(r_out.abs()) * 10000.0) as u64;
            let _ = self.probe.peak_b_x10000.fetch_max(pb, Ordering::Relaxed);
            let _ = self.probe.peak_c_x10000.fetch_max(pc, Ordering::Relaxed);
        }
        if self.channels >= 2 {
            self.pending_r = Some(r_out);
        }

        // Spectrum tap
        let abs = l_out.abs().max(r_out.abs());
        self.acc[self.band_idx] = self.acc[self.band_idx].max(abs);
        self.sample_idx += 1;
        if self.sample_idx % 24 == 0 {
            self.band_idx = (self.band_idx + 1) % 32;
        }
        if self.sample_idx >= 1024 {
            self.sample_idx = 0;
            if let Ok(mut guard) = self.spectrum.try_lock() {
                for i in 0..32 {
                    let target = (self.acc[i] * 2.4).clamp(0.04, 1.0);
                    guard[i] = guard[i] * 0.62 + target * 0.38;
                    self.acc[i] = 0.0;
                }
            }
        }

        Some(l_out)
    }
}

impl<S> Source for DspChainSource<S>
where
    S: Source<Item = f32>,
{
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.pending_r = None;
        self.inner.try_seek(pos)
    }
}

struct EngineState {
    _stream: Option<OutputStream>,
    sink: Option<Sink>,
    crossfade_sink: Option<Sink>,
    crossfade_active: bool,
    crossfade_cancel: Option<Arc<AtomicBool>>,
    crossfade_buf: Option<Arc<(Mutex<StreamBufInner>, Condvar)>>,
    volume_pct: f32,
    is_paused: bool,
    started_at: Option<Instant>,
    paused_pos_ms: u64,
    duration_ms: u64,
    active_cancel: Option<Arc<AtomicBool>>,
    active_buf: Option<Arc<(Mutex<StreamBufInner>, Condvar)>>,
    spectrum: Arc<Mutex<[f32; 32]>>,
    dsp: Arc<Mutex<DspParams>>,
    speed: f32,
    play_gen: u64,
    active_bass_db: Arc<Mutex<f32>>,
    crossfade_bass_db: Arc<Mutex<f32>>,
    device_name: Option<String>,
    active_default_device_name: Option<String>,
    probe: Arc<AudioProbeStats>,
    last_rebuild_at: Option<Instant>,
    rebuild_count: u32,
    desired_playing: bool,
    track_title: String,
    target_vol_bits: Arc<AtomicU32>,
    desired_playing_atomic: Arc<AtomicBool>,
}

#[cfg(target_os = "windows")]
fn boost_process_power_qos_windows() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        THREAD_POWER_THROTTLING_CURRENT_VERSION,
    };
    unsafe {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn boost_process_power_qos_windows() {}

#[cfg(target_os = "windows")]
fn boost_audio_thread_windows() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, SetThreadPriority, ThreadPowerThrottling,
        THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            &state as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn boost_audio_thread_windows() {}

fn current_default_device_name() -> Option<String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    rodio::cpal::default_host()
        .default_output_device()
        .and_then(|d| d.name().ok())
}

fn open_stream_for_device(name: Option<&str>) -> Option<OutputStream> {
    if let Some(target) = name {
        use rodio::cpal::traits::{DeviceTrait, HostTrait};
        let host = rodio::cpal::default_host();
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                if dev.name().ok().as_deref() == Some(target) {
                    if let Ok(builder) = OutputStreamBuilder::from_device(dev) {
                        if let Ok(stream) = builder.open_stream() {
                            return Some(stream);
                        }
                    }
                }
            }
        }
    }
    OutputStreamBuilder::open_default_stream().ok()
}

#[derive(Clone)]
pub struct NativeAudioEngine {
    inner: Arc<Mutex<EngineState>>,
    gen_counter: Arc<AtomicU64>,
    target_vol_bits: Arc<AtomicU32>,
    desired_playing_atomic: Arc<AtomicBool>,
    state_seq: Arc<AtomicU64>,
    last_vol_log_at: Arc<Mutex<Option<Instant>>>,
}

async fn pipe_ytdlp_from_offset(
    artist: &str,
    title: &str,
    uri: &str,
    skip_bytes: u64,
    shared_dl: &Arc<(Mutex<StreamBufInner>, Condvar)>,
    cancel_dl: &Arc<AtomicBool>,
    play_gen: u64,
    probe_dl: &Arc<AudioProbeStats>,
) -> Result<(), String> {
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;
    let exe = crate::backend::free_stream::ytdlp_exe_path();
    if !exe.exists() {
        return Err("yt-dlp.exe no encontrado".to_string());
    }
    let target = if let Some(vid) = uri.strip_prefix("yt:video:") {
        format!("https://www.youtube.com/watch?v={}", vid.trim())
    } else {
        let clean_art = artist.split([',', ';']).next().unwrap_or(artist).trim();
        format!("ytsearch1:{} {}", clean_art, title)
    };
    eprintln!(
        "[AUDIO_TRACE] ytdlp_pipe_fallback play_gen={} title='{}' skip_bytes={} target='{}'",
        play_gen, title, skip_bytes, target
    );
    let mut cmd = Command::new(&exe);
    cmd.args([
        "--no-config",
        "--extractor-args",
        "youtube:player_client=tv,android_vr,web",
        "-f",
        "140/bestaudio[ext=m4a]/bestaudio/best",
        "--no-playlist",
        "--no-warnings",
        "--no-check-certificates",
        "-o",
        "-",
        &target,
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd.spawn().map_err(|e| format!("spawn yt-dlp pipe: {}", e))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let mut buf = vec![0u8; 32768];
    let mut to_skip = skip_bytes;
    let mut total_written: u64 = 0;
    loop {
        if cancel_dl.load(Ordering::SeqCst) {
            let _ = child.kill().await;
            return Ok(());
        }
        match stdout.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let slice: &[u8] = if to_skip > 0 {
                    let nu = n as u64;
                    if nu <= to_skip {
                        to_skip -= nu;
                        continue;
                    } else {
                        let off = to_skip as usize;
                        to_skip = 0;
                        &buf[off..n]
                    }
                } else {
                    &buf[..n]
                };
                if !slice.is_empty() {
                    total_written += slice.len() as u64;
                    if let Ok(mut g) = shared_dl.0.lock() {
                        if skip_bytes == 0 && !g.data.is_empty() && g.total_len.is_some() {
                            // First byte from clean yt-dlp fallback: replace old partial buffer atomically
                            g.data.clear();
                            g.total_len = None;
                            g.eof = false;
                        }
                        g.data.extend_from_slice(slice);
                        shared_dl.1.notify_all();
                    }
                }
            }
            Err(e) => {
                let _ = child.kill().await;
                return Err(format!("yt-dlp pipe read: {}", e));
            }
        }
    }
    let _ = child.wait().await;
    if total_written == 0 {
        return Err("yt-dlp pipe returned 0 bytes".to_string());
    }
    if skip_bytes == 0 {
        probe_dl.content_length.store(total_written, Ordering::Relaxed);
    }
    if let Ok(mut g) = shared_dl.0.lock() {
        if skip_bytes == 0 {
            g.total_len = Some(total_written);
        }
        g.eof = true;
        shared_dl.1.notify_all();
    }
    Ok(())
}

impl NativeAudioEngine {
    pub fn new() -> Self {
        boost_process_power_qos_windows();
        let stream = OutputStreamBuilder::open_default_stream().ok();
        let target_vol_bits = Arc::new(AtomicU32::new(Self::perceptual_gain(82.0).to_bits()));
        let desired_playing_atomic = Arc::new(AtomicBool::new(false));
        Self {
            inner: Arc::new(Mutex::new(EngineState {
                _stream: stream,
                sink: None,
                crossfade_sink: None,
                crossfade_active: false,
                crossfade_cancel: None,
                crossfade_buf: None,
                volume_pct: 82.0,
                is_paused: true,
                started_at: None,
                paused_pos_ms: 0,
                duration_ms: 0,
                active_cancel: None,
                active_buf: None,
                spectrum: Arc::new(Mutex::new([0.05; 32])),
                dsp: Arc::new(Mutex::new(DspParams::default())),
                speed: 1.0,
                play_gen: 0,
                active_bass_db: Arc::new(Mutex::new(0.0)),
                crossfade_bass_db: Arc::new(Mutex::new(0.0)),
                device_name: None,
                active_default_device_name: current_default_device_name(),
                probe: Arc::new(AudioProbeStats::new()),
                last_rebuild_at: None,
                rebuild_count: 0,
                desired_playing: false,
                track_title: String::new(),
                target_vol_bits: target_vol_bits.clone(),
                desired_playing_atomic: desired_playing_atomic.clone(),
            })),
            gen_counter: Arc::new(AtomicU64::new(0)),
            target_vol_bits,
            desired_playing_atomic,
            state_seq: Arc::new(AtomicU64::new(0)),
            last_vol_log_at: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_output_device(&self, name: Option<String>) {
        if let Ok(mut st) = self.inner.lock() {
            st.device_name = name.clone();
            if let Some(new_stream) = open_stream_for_device(name.as_deref()) {
                st._stream = Some(new_stream);
            }
        }
    }

    pub fn update_dsp(&self, params: DspParams) {
        if let Ok(st) = self.inner.lock() {
            if let Ok(mut g) = st.dsp.lock() {
                *g = params;
            }
        }
    }

    pub fn set_speed(&self, speed: f32) {
        if let Ok(mut st) = self.inner.lock() {
            let old_speed = st.speed;
            if !st.is_paused {
                if let Some(started) = st.started_at {
                    let adv = (started.elapsed().as_secs_f64() * 1000.0 * old_speed as f64).round() as u64;
                    st.paused_pos_ms = st.paused_pos_ms.saturating_add(adv);
                    st.started_at = Some(Instant::now());
                }
            }
            st.speed = speed.clamp(0.5, 2.0);
            if let Some(ref sink) = st.sink {
                sink.set_speed(st.speed);
            }
        }
    }

    fn perceptual_gain(pct: f32) -> f32 {
        let p = (pct / 100.0).clamp(0.0, 1.0);
        if p <= 0.001 {
            0.0
        } else {
            (0.55 * p + 0.45 * p * p).clamp(0.008, 1.0)
        }
    }

    pub fn set_volume(&self, pct: f32) {
        let clamped_pct = pct.clamp(0.0, 100.0);
        let gain = Self::perceptual_gain(clamped_pct);
        let safe_gain = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.5 };
        // Lock-free atomic update: zero Mutex lock, zero Sink::set_volume contention
        self.target_vol_bits.store(safe_gain.to_bits(), Ordering::Relaxed);
        let should_log = self
            .last_vol_log_at
            .try_lock()
            .map(|mut g| {
                let due = g.map(|t| t.elapsed() >= Duration::from_millis(100)).unwrap_or(true);
                if due {
                    *g = Some(Instant::now());
                }
                due
            })
            .unwrap_or(false);
        if should_log {
            let seq = self.state_seq.load(Ordering::Relaxed);
            let want = self.desired_playing_atomic.load(Ordering::Relaxed);
            log_audio(&format!(
                "[VOL_PAUSE_RACE_DEBUG] state_seq={} ui_cmd=set_vol ui_volume={:.1} atomic_volume={:.4} desired_state={} nan_detected=false stream_pause_calls_delta=0",
                seq,
                clamped_pct,
                safe_gain,
                if want { "Playing" } else { "Paused" }
            ));
        }
    }

    pub fn desired_playing(&self) -> bool {
        self.desired_playing_atomic.load(Ordering::Relaxed)
    }

    pub fn toggle_play(&self) {
        self.toggle_play_with_source("unknown");
    }

    pub fn toggle_play_with_source(&self, source: &str) {
        let seq = self.state_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (was_playing, new_playing, play_gen, title, pos_ms) = {
            let Ok(mut st) = self.inner.lock() else { return };
            let wp = st.sink.is_some() && !st.is_paused;
            let np = if st.sink.is_some() { !wp } else { false };
            let mut p = st.paused_pos_ms;
            if wp {
                if let Some(started) = st.started_at.take() {
                    let adv = (started.elapsed().as_secs_f64() * 1000.0 * st.speed as f64).round() as u64;
                    p = p.saturating_add(adv);
                }
                st.paused_pos_ms = p;
                st.is_paused = true;
                st.desired_playing = false;
            } else if st.sink.is_some() {
                st.is_paused = false;
                st.desired_playing = true;
                st.started_at = Some(Instant::now());
            }
            self.desired_playing_atomic.store(st.desired_playing, Ordering::SeqCst);
            (wp, np, st.play_gen, st.track_title.clone(), p)
        };
        let atomic_v = f32::from_bits(self.target_vol_bits.load(Ordering::Relaxed));
        log_audio(&format!(
            "[VOL_PAUSE_RACE_DEBUG] play_gen={} state_seq={} ui_cmd={} atomic_volume={:.4} desired_state={} actual_audio_state={} stream_pause_calls_delta=0 source={}",
            play_gen,
            seq,
            if was_playing { "pause" } else { "resume" },
            atomic_v,
            if new_playing { "Playing" } else { "Paused" },
            if new_playing { "Playing" } else { "Paused" },
            source
        ));
        log_audio(&format!(
            "[BG_GAME_PAUSE_DEBUG] play_gen={} track_title='{}' last_pos_ms={} pause_source={} caller_site=toggle_play_with_source is_playing_before={} is_playing_after={} desired_playing={}",
            play_gen, title, pos_ms, source, was_playing, new_playing, new_playing
        ));
    }

    pub fn seek(&self, ms: u64) {
        if let Ok(mut st) = self.inner.lock() {
            if let Some(ref sink) = st.sink {
                if sink.try_seek(Duration::from_millis(ms)).is_ok() {
                    st.paused_pos_ms = ms;
                    if !st.is_paused {
                        st.started_at = Some(Instant::now());
                    }
                }
            }
        }
    }

    pub fn stop(&self) {
        if let Ok(mut st) = self.inner.lock() {
            if let Some(ref c) = st.active_cancel {
                c.store(true, Ordering::SeqCst);
            }
            if let Some(ref buf) = st.active_buf {
                if let Ok(mut g) = buf.0.lock() {
                    g.cancelled = true;
                    buf.1.notify_all();
                }
            }
            if let Some(sink) = st.sink.take() {
                sink.stop();
            }
            st.is_paused = true;
            st.desired_playing = false;
            st.desired_playing_atomic.store(false, Ordering::SeqCst);
            st.started_at = None;
            st.paused_pos_ms = 0;
        }
    }

    pub fn snapshot(&self) -> AudioSnapshot {
        let Ok(mut st) = self.inner.lock() else {
            return AudioSnapshot {
                is_playing: false,
                position_ms: 0,
                duration_ms: 0,
                finished_naturally: false,
                recover_pos_ms: None,
                spectrum: [0.05; 32],
            };
        };
        let mut pos_ms = st.paused_pos_ms;
        if !st.is_paused {
            if let Some(started) = st.started_at {
                let adv = (started.elapsed().as_secs_f64() * 1000.0 * st.speed as f64).round() as u64;
                pos_ms = pos_ms.saturating_add(adv);
            }
        }
        let mut stalled_or_errored = false;
        let finished = if let Some(ref sink) = st.sink {
            if st.crossfade_active {
                false
            } else if !st.is_paused && sink.empty() {
                let near_end = st.duration_ms == 0 || pos_ms.saturating_add(3500) >= st.duration_ms;
                let (g_err, g_eof, g_len) = st
                    .active_buf
                    .as_ref()
                    .and_then(|b| b.0.lock().ok())
                    .map(|g| (g.error.clone(), g.eof, g.data.len()))
                    .unwrap_or((None, false, 0));
                if pos_ms > 5000 && near_end && g_err.is_none() {
                    log_audio(&format!(
                        "STOP_OR_SWITCH trigger_source=true_eof pos_ms={} dur_ms={} bytes={} g_eof={}",
                        pos_ms, st.duration_ms, g_len, g_eof
                    ));
                    true
                } else if g_err.is_some() {
                    log_audio(&format!(
                        "[ENGINE_RESTORE] engine_name=telfity_normal_segmented_range play_gen={} pos_ms={} dur_ms={} buffering_state=error reconnect_resume_pos_ms=none stop_reason=io_err_exhausted err={:?}",
                        st.play_gen, pos_ms, st.duration_ms, g_err
                    ));
                    stalled_or_errored = true;
                    false
                } else if pos_ms > 1500
                    && st.duration_ms > 15_000
                    && pos_ms.saturating_add(5000) < st.duration_ms
                    && g_len > 0
                {
                    let cooldown_ok = st
                        .last_rebuild_at
                        .map(|t| t.elapsed() >= Duration::from_millis(2500))
                        .unwrap_or(true);
                    if st.rebuild_count >= 12 && g_eof {
                        log_audio(&format!(
                            "STOP_OR_SWITCH trigger_source=truncated_eof_after_rebuilds pos_ms={} dur_ms={} bytes={} rebuilds={}",
                            pos_ms, st.duration_ms, g_len, st.rebuild_count
                        ));
                        true
                    } else if cooldown_ok {
                        st.last_rebuild_at = Some(Instant::now());
                        st.rebuild_count += 1;
                        let mut rebuilt = false;
                        if let (Some(ref stream), Some(ref buf)) = (st._stream.as_ref(), st.active_buf.as_ref()) {
                            let rdr = ProgressiveStreamReader::new(Arc::clone(buf));
                            if let Ok(dec) = rodio::Decoder::new(rdr) {
                                let new_sink = Sink::connect_new(stream.mixer());
                                new_sink.set_volume(1.0);
                                new_sink.set_speed(st.speed);
                                let tap = DspChainSource::new(
                                    dec,
                                    st.dsp.clone(),
                                    st.spectrum.clone(),
                                    st.active_bass_db.clone(),
                                    st.probe.clone(),
                                )
                                .with_lockfree(st.target_vol_bits.clone(), st.desired_playing_atomic.clone());
                                new_sink.append(tap);
                                if new_sink.try_seek(Duration::from_millis(pos_ms)).is_ok() {
                                    new_sink.play();
                                    st.sink = Some(new_sink);
                                    st.paused_pos_ms = pos_ms;
                                    st.started_at = Some(Instant::now());
                                    rebuilt = true;
                                }
                            }
                        }
                        log_audio(&format!(
                            "[BG_GAME_PAUSE_DEBUG] play_gen={} track_title='{}' last_pos_ms={} pause_source=buffer_underrun caller_site=snapshot_sink_empty rebuilt={} desired_playing={} is_playing_after=true",
                            st.play_gen, st.track_title, pos_ms, rebuilt, st.desired_playing
                        ));
                        false
                    } else {
                        false
                    }
                } else {
                    // Network underrun while stream is still downloading: keep alive (Buffering)
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        if finished {
            st.is_paused = true;
            st.desired_playing = false;
            st.started_at = None;
        } else if stalled_or_errored && !st.desired_playing {
            st.is_paused = true;
            st.started_at = None;
        } else if stalled_or_errored && st.desired_playing {
            log_audio(&format!(
                "[BG_GAME_PAUSE_DEBUG] play_gen={} track_title='{}' last_pos_ms={} pause_source=network_stall caller_site=snapshot_stalled_keep_alive desired_playing=true is_playing_after=true",
                st.play_gen, st.track_title, pos_ms
            ));
        }
        let spec = st
            .spectrum
            .lock()
            .map(|g| if st.is_paused { [0.05; 32] } else { *g })
            .unwrap_or([0.05; 32]);
        AudioSnapshot {
            is_playing: st.sink.is_some() && !st.is_paused && !finished,
            position_ms: pos_ms.min(st.duration_ms.max(pos_ms)),
            duration_ms: st.duration_ms,
            finished_naturally: finished,
            recover_pos_ms: None,
            spectrum: spec,
        }
    }

    async fn download_stream_with_resume(
        mut url_dl: String,
        mut ua_dl: String,
        start_offset: u64,
        mut total_expected: Option<u64>,
        artist_dl: String,
        title_dl: String,
        uri_dl: String,
        shared_dl: Arc<(Mutex<StreamBufInner>, Condvar)>,
        cancel_dl: Arc<AtomicBool>,
        play_gen: u64,
        probe_dl: Arc<AudioProbeStats>,
        open_stream_opt: Option<
            std::pin::Pin<
                Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>,
            >,
        >,
        video_id_dl: Option<String>,
    ) {
        probe_dl.reset_window();
        probe_dl.range_req_count.store(0, Ordering::Relaxed);
        probe_dl.last_http_status.store(0, Ordering::Relaxed);
        probe_dl.range_mismatch.store(0, Ordering::Relaxed);
        probe_dl.content_length.store(total_expected.unwrap_or(0), Ordering::Relaxed);

        struct NotifyOnDrop {
            shared: Arc<(Mutex<StreamBufInner>, Condvar)>,
        }
        impl Drop for NotifyOnDrop {
            fn drop(&mut self) {
                if let Ok(mut g) = self.shared.0.lock() {
                    if !g.eof && g.error.is_none() && !g.cancelled {
                        g.eof = true;
                    }
                    self.shared.1.notify_all();
                }
            }
        }
        let _notify_guard = NotifyOnDrop {
            shared: shared_dl.clone(),
        };

        let need_more = total_expected.map(|t| start_offset < t).unwrap_or(true);
        if !need_more {
            return;
        }
        let mut cur = start_offset;

        // First drain the already-validated open HTTP stream from `probe_and_validate_audio_stream`:
        // zero second Range request, zero 403 mid-song rejection.
        if let Some(mut open_stream) = open_stream_opt {
            probe_dl.last_http_status.store(206, Ordering::Relaxed);
            probe_dl.range_req_count.store(1, Ordering::Relaxed);
            let mut open_err = false;
            while let Some(chunk) = open_stream.next().await {
                if cancel_dl.load(Ordering::SeqCst) {
                    return;
                }
                match chunk {
                    Ok(bytes) if !bytes.is_empty() => {
                        if let Ok(mut g) = shared_dl.0.lock() {
                            g.data.extend_from_slice(&bytes);
                            shared_dl.1.notify_all();
                        }
                        cur += bytes.len() as u64;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        open_err = true;
                        log_audio(&format!(
                            "[STREAM_STALL_DEBUG] play_gen={} title='{}' cur={} open_stream_err={} action=resume_fallback",
                            play_gen, title_dl, cur, e
                        ));
                        break;
                    }
                }
            }
            if !open_err && total_expected.map(|t| cur >= t).unwrap_or(true) {
                if let Ok(mut g) = shared_dl.0.lock() {
                    g.eof = true;
                    shared_dl.1.notify_all();
                }
                return;
            }
        }

        // Single persistent streaming GET from `cur` to EOF using the same HTTP client/UA as probe:
        // avoids YouTube googlevideo.com 403 rejections caused by multi-range parallel bursts.
        let chunk_sz: u64 = 2_097_152; // 2 MB open-ended/bounded stream segments
        let mut retries: u32 = 0;
        let mut refreshed_url = false;
        let mut use_http1 = false;
        let backoffs_ms = [250u64, 600, 1200, 2000];

        loop {
            if cancel_dl.load(Ordering::SeqCst) {
                return;
            }
            if let Some(total_len) = total_expected {
                if cur >= total_len {
                    break;
                }
            }

            let (range_hdr, is_bounded) = if total_expected.is_some() {
                (format!("bytes={}-", cur), false)
            } else {
                let _ = chunk_sz;
                (format!("bytes={}-", cur), false)
            };

            let client = if use_http1 {
                shared_stream_http1_client()
            } else {
                shared_stream_http_client()
            };
            probe_dl.range_req_count.fetch_add(1, Ordering::Relaxed);
            let mut resp = client
                .get(&url_dl)
                .header(reqwest::header::USER_AGENT, &ua_dl)
                .header(reqwest::header::RANGE, &range_hdr)
                .send()
                .await;

            if let Ok(ref r) = resp {
                let st = r.status();
                if st == reqwest::StatusCode::FORBIDDEN
                    || st == reqwest::StatusCode::NOT_FOUND
                    || st == reqwest::StatusCode::GONE
                {
                    if st == reqwest::StatusCode::FORBIDDEN {
                        let alt_ua = if ua_dl.contains("iPhone") || ua_dl.contains("Android") {
                            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36"
                        } else {
                            "com.google.ios.youtube/20.03.02 (iPhone16,2; U; CPU iOS 18_2_1 like Mac OS X; en_US)"
                        };
                        let r2 = shared_stream_http_client()
                            .get(&url_dl)
                            .header(reqwest::header::USER_AGENT, alt_ua)
                            .header(reqwest::header::RANGE, &range_hdr)
                            .send()
                            .await;
                        if let Ok(ref ok2) = r2 {
                            if ok2.status().is_success() || ok2.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                                ua_dl = alt_ua.to_string();
                                resp = r2;
                            } else if ok2.status() == reqwest::StatusCode::FORBIDDEN {
                                // Some googlevideo URLs reject Range > 0; fall back to full GET without Range
                                let r_full = shared_stream_http_client()
                                    .get(&url_dl)
                                    .header(reqwest::header::USER_AGENT, &ua_dl)
                                    .send()
                                    .await;
                                resp = r_full;
                            } else {
                                resp = r2;
                            }
                        } else {
                            resp = r2;
                        }
                    }
                    let still_expired = resp
                        .as_ref()
                        .map(|r2| {
                            let s2 = r2.status();
                            s2 == reqwest::StatusCode::FORBIDDEN
                                || s2 == reqwest::StatusCode::NOT_FOUND
                                || s2 == reqwest::StatusCode::GONE
                        })
                        .unwrap_or(false);
                    if still_expired && !refreshed_url {
                        refreshed_url = true;
                        log_audio(&format!(
                            "[STREAM_STALL_DEBUG] play_gen={} title='{}' cur={} action=refresh_expired_url",
                            play_gen, title_dl, cur
                        ));
                        crate::backend::free_stream::invalidate_cached_stream(&uri_dl, &artist_dl, &title_dl).await;
                        if let Ok(fresh) = resolve_validated_stream_for_track(&uri_dl, &artist_dl, &title_dl, None).await {
                            let same_len = match (total_expected, fresh.total_len) {
                                (Some(a), Some(b)) => a == b,
                                _ => true,
                            };
                            url_dl = fresh.url.clone();
                            ua_dl = infer_required_user_agent(&url_dl).to_string();
                            if !same_len {
                                log_audio(&format!(
                                    "[STREAM_STALL_DEBUG] play_gen={} title='{}' cur={} old_len={:?} new_len={:?} action=reset_buffer_for_new_len",
                                    play_gen, title_dl, cur, total_expected, fresh.total_len
                                ));
                                cur = fresh.head_bytes.len() as u64;
                                total_expected = fresh.total_len;
                                probe_dl.content_length.store(total_expected.unwrap_or(0), Ordering::Relaxed);
                                if let Ok(mut g) = shared_dl.0.lock() {
                                    g.data = fresh.head_bytes.to_vec();
                                    g.total_len = fresh.total_len;
                                    g.eof = fresh.total_len.map(|t| g.data.len() as u64 >= t).unwrap_or(false);
                                    shared_dl.1.notify_all();
                                }
                                continue;
                            }
                            resp = shared_stream_http_client()
                                .get(&url_dl)
                                .header(reqwest::header::USER_AGENT, &ua_dl)
                                .header(reqwest::header::RANGE, &range_hdr)
                                .send()
                                .await;
                        }
                    }
                } else if !is_bounded && st == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                    resp = shared_stream_http_client()
                        .get(&url_dl)
                        .header(reqwest::header::USER_AGENT, &ua_dl)
                        .send()
                        .await;
                }
            }

            match resp {
                Ok(r) if r.status().is_success() || r.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
                    probe_dl.last_http_status.store(r.status().as_u16() as u64, Ordering::Relaxed);
                    let is_full = r.status() == reqwest::StatusCode::OK;
                    let mut range_ok = true;
                    let mut to_skip: u64 = if is_full && cur > 0 { cur } else { 0 };
                    if !is_full && cur > 0 {
                        if let Some(cr) = r.headers().get(reqwest::header::CONTENT_RANGE).and_then(|v| v.to_str().ok()) {
                            if let Some(bytes_part) = cr.strip_prefix("bytes ") {
                                if let Some((span, _)) = bytes_part.split_once('/') {
                                    if let Some((s_str, e_str)) = span.split_once('-') {
                                        if let (Ok(rs), Ok(re)) = (s_str.trim().parse::<u64>(), e_str.trim().parse::<u64>()) {
                                            if rs > cur || re < cur {
                                                probe_dl.range_mismatch.fetch_add(1, Ordering::Relaxed);
                                                range_ok = false;
                                            } else if rs < cur {
                                                to_skip = cur - rs;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !range_ok {
                        use_http1 = true;
                        log_audio(&format!(
                            "[SILENT_AUDIO_DEBUG] range_mismatch play_id={} cur={} status={} action=retry_range",
                            play_gen, cur, r.status().as_u16()
                        ));
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                    let mut stream = r.bytes_stream();
                    let mut chunk_failed = false;
                    while let Some(chunk) = stream.next().await {
                        if cancel_dl.load(Ordering::SeqCst) {
                            return;
                        }
                        match chunk {
                            Ok(b) if !b.is_empty() => {
                                retries = 0;
                                let slice: &[u8] = if to_skip > 0 {
                                    let len = b.len() as u64;
                                    if len <= to_skip {
                                        to_skip -= len;
                                        continue;
                                    } else {
                                        let off = to_skip as usize;
                                        to_skip = 0;
                                        &b[off..]
                                    }
                                } else {
                                    &b
                                };
                                cur += slice.len() as u64;
                                if let Ok(mut g) = shared_dl.0.lock() {
                                    g.data.extend_from_slice(slice);
                                    shared_dl.1.notify_all();
                                }
                            }
                            Err(e) => {
                                use_http1 = true;
                                log_audio(&format!(
                                    "NET_EVENT play_id={} title='{}' bytes={}/{:?} attempt={} err='{}' action=retry_range_http1",
                                    play_gen, title_dl, cur, total_expected, retries + 1, e
                                ));
                                chunk_failed = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    if chunk_failed {
                        if (retries as usize) < backoffs_ms.len() {
                            let wait = backoffs_ms[retries as usize];
                            retries += 1;
                            tokio::time::sleep(Duration::from_millis(wait)).await;
                            continue;
                        } else {
                            if let Ok(mut g) = shared_dl.0.lock() {
                                g.error = Some("Stream read failed after retries".to_string());
                                shared_dl.1.notify_all();
                            }
                            return;
                        }
                    }
                    if let Some(total) = total_expected {
                        if cur < total {
                            use_http1 = true;
                            log_audio(&format!(
                                "NET_EVENT play_id={} title='{}' bytes={}/{} attempt={} action=resume_truncated_http1",
                                play_gen, title_dl, cur, total, retries + 1
                            ));
                            if (retries as usize) < backoffs_ms.len() {
                                let wait = backoffs_ms[retries as usize];
                                retries += 1;
                                tokio::time::sleep(Duration::from_millis(wait)).await;
                                continue;
                            } else {
                                if let Ok(mut g) = shared_dl.0.lock() {
                                    g.error = Some("Stream truncated after retries".to_string());
                                    shared_dl.1.notify_all();
                                }
                                return;
                            }
                        }
                    }
                    if !is_bounded || is_full || total_expected.map(|t| cur >= t).unwrap_or(false) {
                        break;
                    }
                }
                Ok(r) => {
                    let st = r.status();
                    if st == reqwest::StatusCode::FORBIDDEN {
                        let already = shared_dl.0.lock().map(|g| g.data.len() as u64).unwrap_or(cur);
                        log_audio(&format!(
                            "[STREAM_STALL_DEBUG] play_gen={} title='{}' status={} cur={} action=ytdlp_pipe_fallback_clean_reset",
                            play_gen, title_dl, st, already
                        ));
                        match pipe_ytdlp_from_offset(
                            &artist_dl,
                            &title_dl,
                            &uri_dl,
                            0,
                            &shared_dl,
                            &cancel_dl,
                            play_gen,
                            &probe_dl,
                        )
                        .await
                        {
                            Ok(()) => return,
                            Err(e) => {
                                if let Ok(mut g) = shared_dl.0.lock() {
                                    g.error = Some(e);
                                    shared_dl.1.notify_all();
                                }
                                return;
                            }
                        }
                    }
                    if (st.is_server_error() || st == reqwest::StatusCode::TOO_MANY_REQUESTS)
                        && (retries as usize) < backoffs_ms.len()
                    {
                        let wait = backoffs_ms[retries as usize];
                        retries += 1;
                        eprintln!(
                            "[STREAM_STALL_DEBUG] play_gen={} title='{}' cur={} status={} attempt={} action=retry_http",
                            play_gen, title_dl, cur, st, retries
                        );
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        continue;
                    }
                    if let Ok(mut g) = shared_dl.0.lock() {
                        g.error = Some(format!("HTTP {}", st));
                        shared_dl.1.notify_all();
                    }
                    return;
                }
                Err(e) => {
                    use_http1 = true;
                    if (retries as usize) < backoffs_ms.len() {
                        let wait = backoffs_ms[retries as usize];
                        retries += 1;
                        log_audio(&format!(
                            "NET_EVENT play_id={} title='{}' bytes={}/{:?} attempt={} err='{}' action=retry_req_http1",
                            play_gen, title_dl, cur, total_expected, retries, e
                        ));
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        continue;
                    }
                    if let Ok(mut g) = shared_dl.0.lock() {
                        g.error = Some(e.to_string());
                        shared_dl.1.notify_all();
                    }
                    return;
                }
            }
        }

        eprintln!(
            "[AUDIO_TRACE] dl_done play_gen={} title='{}' bytes={} eof=true",
            play_gen, title_dl, shared_dl.0.lock().map(|g| g.data.len()).unwrap_or(0)
        );
        if let Ok(mut g) = shared_dl.0.lock() {
            g.eof = true;
            shared_dl.1.notify_all();
            let full_ok = total_expected
                .map(|t| g.data.len() as u64 == t)
                .unwrap_or_else(|| g.data.len() > 65_536);
            if full_ok {
                if let Some(vid) = video_id_dl {
                    crate::backend::free_stream::store_audio_disk_cache_bg(vid, g.data.clone());
                }
            }
        }
    }

    pub async fn play_track(
        &self,
        uri: String,
        artist: String,
        title: String,
        duration_ms: u64,
    ) -> Result<(), String> {
        let play_gen = self.gen_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel_flag = Arc::new(AtomicBool::new(false));

        {
            if let Ok(mut st) = self.inner.lock() {
                st.play_gen = play_gen;
                if let Some(ref prev_c) = st.active_cancel {
                    prev_c.store(true, Ordering::SeqCst);
                }
                if let Some(ref prev_b) = st.active_buf {
                    if let Ok(mut g) = prev_b.0.lock() {
                        g.cancelled = true;
                        prev_b.1.notify_all();
                    }
                }
                st.active_cancel = Some(cancel_flag.clone());
                if let Some(prev_cf_c) = st.crossfade_cancel.take() {
                    prev_cf_c.store(true, Ordering::SeqCst);
                }
                if let Some(prev_cf_b) = st.crossfade_buf.take() {
                    if let Ok(mut g) = prev_cf_b.0.lock() {
                        g.cancelled = true;
                        prev_cf_b.1.notify_all();
                    }
                }
                if let Some(cf_sink) = st.crossfade_sink.take() {
                    cf_sink.stop();
                }
                st.crossfade_active = false;
                if let Some(sink) = st.sink.take() {
                    sink.stop();
                }
                st.is_paused = true;
                st.started_at = None;
                st.paused_pos_ms = 0;
                st.duration_ms = duration_ms;
            }
        }

        let t_click = Instant::now();
        let t_resolve = Instant::now();
        eprintln!(
            "[AUDIO_TRACE] start play_gen={} track_id={} title='{}' artist='{}' duration_ms={}",
            play_gen, uri, title, artist, duration_ms
        );
        struct PlayPriorityGuard;
        impl Drop for PlayPriorityGuard {
            fn drop(&mut self) {
                crate::backend::free_stream::set_active_play_priority(false);
            }
        }
        crate::backend::free_stream::set_active_play_priority(true);
        let _prio_guard = PlayPriorityGuard;

        // Capa 1: Caché local LRU de audio en disco (~10-40 ms, cero red)
        let disk_hit = crate::backend::free_stream::lookup_audio_disk_cache(
            &uri,
            &artist,
            &title,
            if duration_ms > 0 { Some(duration_ms) } else { None },
        );
        let validated: ValidatedAudioStream = if let Some((vid, disk_bytes)) = disk_hit {
            let total_sz = disk_bytes.len() as u64;
            log_audio(&format!(
                "[LOAD_PERF_DEBUG] phase=resolve track_id='{}' title='{}' artist='{}' cache_hit=audio_disk t_cache_lookup_ms={} t_search_ms=0 t_resolve_stream_ms=0 resolver_used=audio_disk t_http_ttfb_ms=0 initial_buffer_bytes={} waited_for_full_file=false",
                uri,
                title,
                artist,
                t_click.elapsed().as_millis(),
                total_sz
            ));
            ValidatedAudioStream {
                url: "local://audio_cache".to_string(),
                user_agent: String::new(),
                content_type: "audio/mp4".to_string(),
                head_bytes: bytes::Bytes::from(disk_bytes),
                total_len: Some(total_sz),
                video_id: Some(vid),
                open_stream: Arc::new(tokio::sync::Mutex::new(None)),
            }
        } else {
            let cancel_wait = cancel_flag.clone();
            let resolve_fut = tokio::time::timeout(
                Duration::from_secs(12),
                resolve_validated_stream_for_track(
                    &uri,
                    &artist,
                    &title,
                    if duration_ms > 0 { Some(duration_ms) } else { None },
                ),
            );
            let cancel_poll = async move {
                loop {
                    if cancel_wait.load(Ordering::SeqCst) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(35)).await;
                }
            };
            tokio::select! {
                _ = cancel_poll => {
                    log_audio(&format!(
                        "[LOAD_PERF_DEBUG] phase=cancelled play_gen={} track_id='{}' title='{}' elapsed_ms={}",
                        play_gen, uri, title, t_click.elapsed().as_millis()
                    ));
                    return Ok(());
                }
                out = resolve_fut => {
                    match out {
                        Ok(Ok(v)) => {
                            eprintln!(
                                "[AUDIO_TRACE] resolved play_gen={} title='{}' resolve_ms={} content_type={} head_bytes={} total_len={:?}",
                                play_gen, title, t_resolve.elapsed().as_millis(), v.content_type, v.head_bytes.len(), v.total_len
                            );
                            v
                        }
                        Ok(Err(e)) => {
                            eprintln!(
                                "[AUDIO_TRACE] resolve_ERR play_gen={} title='{}' resolve_ms={} err={}",
                                play_gen, title, t_resolve.elapsed().as_millis(), e
                            );
                            return Err(e);
                        }
                        Err(_) => {
                            let msg = format!(
                                "Tiempo de espera agotado en resolución/prebúfer (>12s) cargando '{}'",
                                title
                            );
                            log_audio(&format!(
                                "[LOAD_PERF_DEBUG] phase=timeout play_gen={} track_id='{}' title='{}' elapsed_ms={}",
                                play_gen, uri, title, t_click.elapsed().as_millis()
                            ));
                            return Err(msg);
                        }
                    }
                }
            }
        };

        if cancel_flag.load(Ordering::SeqCst) {
            return Ok(());
        }

        let shared = Arc::new((
            Mutex::new(StreamBufInner {
                data: validated.head_bytes.to_vec(),
                eof: validated
                    .total_len
                    .map(|t| validated.head_bytes.len() as u64 >= t)
                    .unwrap_or(false),
                cancelled: false,
                error: None,
                total_len: validated.total_len,
            }),
            Condvar::new(),
        ));

        if let Ok(mut st) = self.inner.lock() {
            if st.play_gen != play_gen {
                return Ok(());
            }
            st.active_buf = Some(shared.clone());
        }

        let shared_dl = shared.clone();
        let cancel_dl = cancel_flag.clone();
        let url_dl = validated.url.clone();
        let ua_dl = if validated.user_agent.trim().is_empty() {
            infer_required_user_agent(&url_dl).to_string()
        } else {
            validated.user_agent.clone()
        };
        let start_offset = validated.head_bytes.len() as u64;
        let total_expected = validated.total_len;

        let title_dl = title.clone();
        let artist_dl = artist.clone();
        let uri_dl = uri.clone();
        let open_stream_opt = validated.open_stream.lock().await.take();
        let probe_for_dl = self.inner.lock().map(|st| st.probe.clone()).unwrap_or_else(|_| Arc::new(AudioProbeStats::new()));
        let is_local_disk = validated.url == "local://audio_cache";
        if !is_local_disk {
            tokio::spawn(Self::download_stream_with_resume(
                url_dl,
                ua_dl,
                start_offset,
                total_expected,
                artist_dl,
                title_dl,
                uri_dl,
                shared_dl,
                cancel_dl,
                play_gen,
                probe_for_dl,
                open_stream_opt,
                validated.video_id.clone(),
            ));
        }

        let url_host = url::Url::parse(&validated.url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "unknown".to_string());
        let total_len_dbg = validated.total_len;

        let inner_play = self.inner.clone();
        let reader = ProgressiveStreamReader::new(shared.clone());
        let title_dbg = title.clone();
        let artist_dbg = artist.clone();
        let ct_dbg = validated.content_type.clone();
        let uri_dbg = uri.clone();
        let t_dec0 = Instant::now();
        let title_for_play = title.clone();
        let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
                let decoder = rodio::Decoder::new(reader).map_err(|e| {
                    log_audio(&format!(
                        "STOP_OR_SWITCH trigger_source=decode_err play_id={} track='{} - {}' codec={} err='{}'",
                        play_gen, artist_dbg, title_dbg, ct_dbg, e
                    ));
                    format!("Decoder error: {}", e)
                })?;
                let dec_dur = decoder.total_duration().map(|d| d.as_millis() as u64);
                let in_sr = decoder.sample_rate();
                let in_ch = decoder.channels();
                log_audio(&format!(
                    "[ENGINE_RESTORE] engine_name=telfity_normal_segmented_range play_gen={} track_id='{}' title='{}' artist='{}' host={} content_type='{}' content_length={:?} in_sr={} channels={} buffering_state=playing stop_reason=none",
                    play_gen, uri_dbg, title_dbg, artist_dbg, url_host, ct_dbg, total_len_dbg, in_sr, in_ch
                ));

                let mut st = inner_play.lock().map_err(|_| "Audio lock poisoned".to_string())?;
                if st.play_gen != play_gen {
                    return Ok(());
                }
                if st.device_name.is_none() {
                    let cur_def = current_default_device_name();
                    if cur_def != st.active_default_device_name {
                        st.active_default_device_name = cur_def;
                        st._stream = open_stream_for_device(None);
                    }
                }
                if st._stream.is_none() {
                    st._stream = open_stream_for_device(st.device_name.as_deref());
                }
                let Some(ref stream) = st._stream else {
                    log_audio(&format!(
                        "STOP_OR_SWITCH trigger_source=device_err play_id={} title='{}'",
                        play_gen, title_dbg
                    ));
                    return Err("No WASAPI audio output device available".to_string());
                };
                let sink = Sink::connect_new(stream.mixer());
                sink.set_volume(1.0);
                sink.set_speed(st.speed);
                st.desired_playing_atomic.store(true, Ordering::SeqCst);
                let tap = DspChainSource::new(
                    decoder,
                    st.dsp.clone(),
                    st.spectrum.clone(),
                    st.active_bass_db.clone(),
                    st.probe.clone(),
                )
                .with_lockfree(st.target_vol_bits.clone(), st.desired_playing_atomic.clone());
                sink.append(tap);
                sink.play();
                log_audio(&format!(
                    "[LOAD_PERF_DEBUG] phase=first_audio play_gen={} track_id='{}' title='{}' t_decoder_init_ms={} t_first_audio_ms={} t_metadata_blocked=false",
                    play_gen, uri_dbg, title_dbg, t_dec0.elapsed().as_millis(), t_click.elapsed().as_millis()
                ));

                if let Some(d) = dec_dur {
                    if d > 0 {
                        st.duration_ms = d;
                    }
                }
                st.sink = Some(sink);
                st.is_paused = false;
                st.desired_playing = true;
                st.track_title = title_for_play.clone();
                st.paused_pos_ms = 0;
                st.started_at = Some(Instant::now());
                st.last_rebuild_at = None;
                st.rebuild_count = 0;
                Ok(())
            }));
            match attempt {
                Ok(r) => r,
                Err(_) => {
                    log_audio(&format!(
                        "STOP_OR_SWITCH trigger_source=panic play_id={} title='{}'",
                        play_gen, title_dbg
                    ));
                    Err("Audio thread panic recovered".to_string())
                }
            }
        })
        .await
        .map_err(|e| e.to_string())?;

        if res.is_ok() {
            let inner_hb = self.inner.clone();
            let shared_hb = shared.clone();
            let title_hb = title.clone();
            let track_id_hb = uri.clone();
            tokio::spawn(async move {
                boost_audio_thread_windows();
                let mut zero_frames_streak: u32 = 0;
                let mut last_hb_at = Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let audio_gap_ms = last_hb_at.elapsed().as_millis() as u64;
                    last_hb_at = Instant::now();
                    let (still_active, is_playing, pos_ms, dur_ms, vol, probe_opt) = {
                        let Ok(st) = inner_hb.lock() else { break };
                        if st.play_gen != play_gen || st.sink.is_none() {
                            break;
                        }
                        let mut p = st.paused_pos_ms;
                        if !st.is_paused {
                            if let Some(started) = st.started_at {
                                p = p.saturating_add(
                                    (started.elapsed().as_secs_f64() * 1000.0 * st.speed as f64).round() as u64,
                                );
                            }
                        }
                        (true, !st.is_paused, p, st.duration_ms, st.volume_pct, Some(st.probe.clone()))
                    };
                    if !still_active {
                        break;
                    }
                    let bytes_dl = shared_hb.0.lock().map(|g| g.data.len()).unwrap_or(0);
                    if is_playing {
                        if let Some(probe) = probe_opt {
                            let (fa, na, pa, nb, pb, nc, pc, wc) = probe.reset_window();
                            let gain = Self::perceptual_gain(vol);
                            let pc_scaled = (pc * gain).clamp(0.0, 1.0);
                            log_audio(&format!(
                                "[SILENT_AUDIO_DEBUG] play_id={} track_id='{}' title='{}' pos_ms={} dur_ms={} bytes_downloaded={} content_length={} range_req_count={} last_http_status={} range_mismatch={} decoded_frames_delta={} wasapi_callbacks_delta={} peak_a={:.4} nan_count_a={} peak_b={:.4} nan_count_b={} peak_c={:.4} nan_count_c={} master_curve_gain={:.4} final_gain={:.4} clock_source=wall_clock_interp",
                                play_gen,
                                track_id_hb,
                                title_hb,
                                pos_ms,
                                dur_ms,
                                bytes_dl,
                                probe.content_length.load(Ordering::Relaxed),
                                probe.range_req_count.load(Ordering::Relaxed),
                                probe.last_http_status.load(Ordering::Relaxed),
                                probe.range_mismatch.load(Ordering::Relaxed),
                                fa,
                                wc,
                                pa,
                                na,
                                pb,
                                nb,
                                pc_scaled,
                                nc,
                                gain,
                                gain
                            ));
                            if (fa == 0 || wc == 0) && dur_ms > 15_000 && pos_ms.saturating_add(5000) < dur_ms {
                                zero_frames_streak += 1;
                                if zero_frames_streak >= 2 {
                                    zero_frames_streak = 0;
                                    if let Ok(mut st) = inner_hb.lock() {
                                        if st.play_gen == play_gen && st.desired_playing {
                                            let buf_has_err = st
                                                .active_buf
                                                .as_ref()
                                                .and_then(|b| b.0.lock().ok())
                                                .map(|g| g.error.is_some())
                                                .unwrap_or(false);
                                            if buf_has_err {
                                                st.paused_pos_ms = pos_ms;
                                                st.started_at = None;
                                                st.is_paused = true;
                                                break;
                                            }
                                            let cooldown_ok = st
                                                .last_rebuild_at
                                                .map(|t| t.elapsed() >= Duration::from_millis(2500))
                                                .unwrap_or(true);
                                            if cooldown_ok {
                                                st.last_rebuild_at = Some(Instant::now());
                                                st.rebuild_count += 1;
                                                let pause_src = if wc == 0 { "wasapi_error" } else { "buffer_underrun" };
                                                log_audio(&format!(
                                                    "[BG_GAME_PAUSE_DEBUG] play_gen={} track_title='{}' last_pos_ms={} pause_source={} caller_site=audio_watchdog_recover audio_thread_gap_ms={} wc={} fa={} rebuild_count={} desired_playing=true",
                                                    play_gen, title_hb, pos_ms, pause_src, audio_gap_ms, wc, fa, st.rebuild_count
                                                ));
                                                if wc == 0 {
                                                    st._stream = open_stream_for_device(st.device_name.as_deref());
                                                }
                                                if let (Some(ref stream), Some(ref buf)) = (st._stream.as_ref(), st.active_buf.as_ref()) {
                                                    let rdr = ProgressiveStreamReader::new(Arc::clone(buf));
                                                    if let Ok(dec) = rodio::Decoder::new(rdr) {
                                                        let new_sink = Sink::connect_new(stream.mixer());
                                                        new_sink.set_volume(1.0);
                                                        new_sink.set_speed(st.speed);
                                                        let tap = DspChainSource::new(
                                                            dec,
                                                            st.dsp.clone(),
                                                            st.spectrum.clone(),
                                                            st.active_bass_db.clone(),
                                                            st.probe.clone(),
                                                        )
                                                        .with_lockfree(st.target_vol_bits.clone(), st.desired_playing_atomic.clone());
                                                        new_sink.append(tap);
                                                        if new_sink.try_seek(Duration::from_millis(pos_ms)).is_ok() {
                                                            new_sink.play();
                                                            st.sink = Some(new_sink);
                                                            st.is_paused = false;
                                                            st.paused_pos_ms = pos_ms;
                                                            st.started_at = Some(Instant::now());
                                                            log_audio(&format!(
                                                                "[SILENT_AUDIO_DEBUG] STALL_RECOVERED play_id={} title='{}' seek_pos_ms={}",
                                                                play_gen, title_hb, pos_ms
                                                            ));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                zero_frames_streak = 0;
                            }
                        }
                    }
                }
            });
        }

        if let Err(e) = res {
            crate::backend::free_stream::invalidate_cached_stream(&uri, &artist, &title).await;
            return Err(e);
        }

        Ok(())
    }

    pub fn play_ui_pop(&self) {
        if let Ok(mut st) = self.inner.lock() {
            if st.device_name.is_none() {
                let cur_def = current_default_device_name();
                if cur_def != st.active_default_device_name {
                    st.active_default_device_name = cur_def;
                    st._stream = open_stream_for_device(None);
                }
            }
            if st._stream.is_none() {
                st._stream = open_stream_for_device(st.device_name.as_deref());
            }
            if let Some(ref stream) = st._stream {
                let sr = 44100u32;
                let len = (sr as f32 * 0.016) as usize;
                let mut samples = Vec::with_capacity(len);
                for i in 0..len {
                    let t = i as f32 / len as f32;
                    let sec = i as f32 / sr as f32;
                    let env = (-t * 10.0).exp() * (t * 8.0).min(1.0);
                    let thud = (2.0 * PI * 240.0 * sec).sin() * 0.65;
                    let click = (2.0 * PI * 1150.0 * sec).sin() * 0.35 * (-t * 18.0).exp();
                    samples.push((thud + click) * env * 0.10);
                }
                let src = rodio::buffer::SamplesBuffer::new(1, sr, samples);
                let sink = Sink::connect_new(stream.mixer());
                sink.append(src);
                sink.detach();
            }
        }
    }

    pub fn is_crossfading(&self) -> bool {
        self.inner.lock().map(|st| st.crossfade_active).unwrap_or(false)
    }

    pub async fn prefetch_track(
        &self,
        uri: String,
        artist: String,
        title: String,
        duration_ms: u64,
    ) {
        let _ = resolve_validated_stream_for_track(
            &uri,
            &artist,
            &title,
            if duration_ms > 0 { Some(duration_ms) } else { None },
        )
        .await;
    }

    pub async fn crossfade_to_track(
        &self,
        uri: String,
        artist: String,
        title: String,
        duration_ms: u64,
        fade_ms: u64,
        is_automix: bool,
    ) -> Result<(), String> {
        let effective_mix_ms = if is_automix && fade_ms == 0 { 6000 } else { fade_ms };
        let (play_gen, cur_speed) = {
            let mut st = self.inner.lock().map_err(|_| "Audio lock poisoned".to_string())?;
            if st.crossfade_active {
                log_audio("[AUTOMIX_TRACE] AUTOMIX_TRIGGER_SKIPPED reason=already_crossfading");
                return Ok(());
            }
            st.crossfade_active = true;
            (st.play_gen, st.speed)
        };
        log_audio(&format!(
            "[AUTOMIX_TRACE] AUTOMIX_STATE enabled={} crossfade_sec={} effective_mix_ms={} playback_rate={:.2}",
            is_automix, fade_ms / 1000, effective_mix_ms, cur_speed
        ));
        log_audio(&format!(
            "[AUTOMIX_TRACE] AUTOMIX_PREFETCH_START transition_id={} deckB='{} - {}'",
            play_gen, artist, title
        ));

        let t_res = Instant::now();
        let cancel_b = Arc::new(AtomicBool::new(false));
        let validated = match resolve_validated_stream_for_track(
            &uri,
            &artist,
            &title,
            if duration_ms > 0 { Some(duration_ms) } else { None },
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                log_audio(&format!(
                    "[AUTOMIX_TRACE] AUTOMIX_PREFETCH_FAIL transition_id={} deckB='{}' err='{}'",
                    play_gen, title, e
                ));
                if let Ok(mut st) = self.inner.lock() {
                    st.crossfade_active = false;
                }
                return Err(e);
            }
        };
        let resolve_ms = t_res.elapsed().as_millis() as u64;

        {
            let st = self.inner.lock().map_err(|_| "Audio lock poisoned".to_string())?;
            if st.play_gen != play_gen || !st.crossfade_active {
                return Ok(());
            }
        }

        let shared = Arc::new((
            Mutex::new(StreamBufInner {
                data: validated.head_bytes.to_vec(),
                eof: validated
                    .total_len
                    .map(|t| validated.head_bytes.len() as u64 >= t)
                    .unwrap_or(false),
                cancelled: false,
                error: None,
                total_len: validated.total_len,
            }),
            Condvar::new(),
        ));

        if let Ok(mut st) = self.inner.lock() {
            if st.play_gen != play_gen {
                st.crossfade_active = false;
                return Ok(());
            }
            st.crossfade_cancel = Some(cancel_b.clone());
            st.crossfade_buf = Some(shared.clone());
        }

        let shared_dl = shared.clone();
        let cancel_dl = cancel_b.clone();
        let url_dl = validated.url.clone();
        let ua_dl = if validated.user_agent.trim().is_empty() {
            infer_required_user_agent(&url_dl).to_string()
        } else {
            validated.user_agent.clone()
        };
        let start_offset = validated.head_bytes.len() as u64;
        let total_expected = validated.total_len;

        let title_dl = title.clone();
        let artist_dl = artist.clone();
        let uri_dl = uri.clone();
        let open_stream_opt = validated.open_stream.lock().await.take();
        let probe_for_dl = self.inner.lock().map(|st| st.probe.clone()).unwrap_or_else(|_| Arc::new(AudioProbeStats::new()));
        let is_local_disk = validated.url == "local://audio_cache";
        if !is_local_disk {
            tokio::spawn(Self::download_stream_with_resume(
                url_dl,
                ua_dl,
                start_offset,
                total_expected,
                artist_dl,
                title_dl,
                uri_dl,
                shared_dl,
                cancel_dl,
                play_gen,
                probe_for_dl,
                open_stream_opt,
                validated.video_id.clone(),
            ));
        }

        let inner_play = self.inner.clone();
        let reader = ProgressiveStreamReader::new(shared.clone());
        let ct_b = validated.content_type.clone();
        let title_b_log = title.clone();
        let dec_res = tokio::task::spawn_blocking(move || -> Result<(Option<u64>, u32), String> {
            let decoder = rodio::Decoder::new(reader).map_err(|e| format!("Decoder error: {}", e))?;
            let dec_dur = decoder.total_duration().map(|d| d.as_millis() as u64);
            let in_sr_b = decoder.sample_rate();

            let mut st = inner_play.lock().map_err(|_| "Audio lock poisoned".to_string())?;
            if st.play_gen != play_gen || !st.crossfade_active {
                return Ok((None, in_sr_b));
            }
            if st.device_name.is_none() {
                let cur_def = current_default_device_name();
                if cur_def != st.active_default_device_name {
                    st.active_default_device_name = cur_def;
                    st._stream = open_stream_for_device(None);
                }
            }
            if st._stream.is_none() {
                st._stream = open_stream_for_device(st.device_name.as_deref());
            }
            let Some(ref stream) = st._stream else {
                st.crossfade_active = false;
                return Err("No WASAPI audio output device available".to_string());
            };
            if let Ok(mut b) = st.crossfade_bass_db.lock() {
                *b = if is_automix { -10.0 } else { 0.0 };
            }
            let sink_b = Sink::connect_new(stream.mixer());
            sink_b.set_volume(0.0);
            sink_b.set_speed(if is_automix { st.speed * 0.97 } else { st.speed });
            let tap = DspChainSource::new(
                decoder,
                st.dsp.clone(),
                st.spectrum.clone(),
                st.crossfade_bass_db.clone(),
                st.probe.clone(),
            )
            .with_lockfree(st.target_vol_bits.clone(), st.desired_playing_atomic.clone());
            sink_b.append(tap);
            sink_b.pause();
            st.crossfade_sink = Some(sink_b);
            Ok((dec_dur, in_sr_b))
        })
        .await;
        let (dec_dur, in_sr_b) = match dec_res {
            Ok(Ok(d)) => d,
            Ok(Err(e)) => {
                if let Ok(mut st) = self.inner.lock() {
                    st.crossfade_active = false;
                }
                log_audio(&format!(
                    "[AUTOMIX_TRACE] AUTOMIX_PREFETCH_FAIL transition_id={} deckB='{}' err='{}'",
                    play_gen, title_b_log, e
                ));
                return Err(e);
            }
            Err(e) => {
                if let Ok(mut st) = self.inner.lock() {
                    st.crossfade_active = false;
                }
                log_audio(&format!(
                    "[AUTOMIX_TRACE] AUTOMIX_PREFETCH_FAIL transition_id={} deckB='{}' join_err='{}'",
                    play_gen, title_b_log, e
                ));
                return Err(e.to_string());
            }
        };

        let buf_bytes = shared.0.lock().map(|g| g.data.len()).unwrap_or(0);
        log_audio(&format!(
            "[AUTOMIX_TRACE] AUTOMIX_PREFETCH_READY transition_id={} deckB='{}' resolve_ms={} codec='{}' in_sr_b={} buf_bytes={}",
            play_gen, title_b_log, resolve_ms, ct_b, in_sr_b, buf_bytes
        ));

        // Wait until Deck A is within effective_mix_ms of the end before starting Deck B audio
        loop {
            let (abort, should_start_mix) = {
                let Ok(st) = self.inner.lock() else { break };
                if st.play_gen != play_gen || !st.crossfade_active {
                    (true, false)
                } else {
                    let mut a_pos = st.paused_pos_ms;
                    if !st.is_paused {
                        if let Some(started) = st.started_at {
                            a_pos = a_pos.saturating_add(
                                (started.elapsed().as_secs_f64() * 1000.0 * st.speed as f64).round() as u64,
                            );
                        }
                    }
                    let a_done = st.sink.as_ref().map(|s| s.empty()).unwrap_or(true);
                    let rem = st.duration_ms.saturating_sub(a_pos);
                    (false, a_done || st.duration_ms == 0 || rem <= effective_mix_ms)
                }
            };
            if abort {
                return Ok(());
            }
            if should_start_mix {
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        if let Ok(st) = self.inner.lock() {
            if st.play_gen != play_gen || !st.crossfade_active {
                return Ok(());
            }
            if let Some(ref sb) = st.crossfade_sink {
                sb.play();
            }
        }
        log_audio(&format!(
            "[AUTOMIX_TRACE] AUTOMIX_MIX_START transition_id={} deckB='{}' effective_mix_ms={}",
            play_gen, title_b_log, effective_mix_ms
        ));

        let step_ms = 30u64;
        let steps = (effective_mix_ms / step_ms).max(10);
        let started_fade = Instant::now();
        for step in 1..=steps {
            tokio::time::sleep(Duration::from_millis(step_ms)).await;
            let t = (step as f32 / steps as f32).clamp(0.0, 1.0);
            let (gain_a, gain_b) = if is_automix {
                let raw_out = (t * PI * 0.5).cos();
                let raw_in = (t * PI * 0.5).sin();
                let sum = raw_out + raw_in;
                let norm = if sum > 1.0 { 1.0 / sum } else { 1.0 };
                (raw_out * norm, raw_in * norm)
            } else {
                (1.0 - t, t)
            };
            if let Ok(st) = self.inner.lock() {
                if st.play_gen != play_gen || !st.crossfade_active {
                    return Ok(());
                }
                let master = Self::perceptual_gain(st.volume_pct);
                let a_done = st.sink.as_ref().map(|s| s.empty()).unwrap_or(true);
                let a_final = master * gain_a;
                let b_final = master * gain_b;
                if let Some(ref sa) = st.sink {
                    sa.set_volume(a_final);
                }
                if let Some(ref sb) = st.crossfade_sink {
                    sb.set_volume(b_final);
                    if is_automix {
                        sb.set_speed(st.speed * (0.97 + 0.03 * t));
                    }
                }
                if step == 1 || step % 16 == 0 || step == steps {
                    let a_pos = st.paused_pos_ms.saturating_add(
                        st.started_at
                            .map(|s| (s.elapsed().as_secs_f64() * 1000.0 * st.speed as f64).round() as u64)
                            .unwrap_or(0),
                    );
                    let b_pos = (started_fade.elapsed().as_secs_f64() * 1000.0 * st.speed as f64).round() as u64;
                    log_audio(&format!(
                        "[AUTOMIX_TRACE] AUTOMIX_MIX_TICK transition_id={} t={:.2} posA/durA={}/{}ms posB={}ms fadeA={:.3} fadeB={:.3} master_gain={:.3} finalA={:.3} finalB={:.3}",
                        play_gen, t, a_pos, st.duration_ms, b_pos, gain_a, gain_b, master, a_final, b_final
                    ));
                }
                if is_automix {
                    if let Ok(mut ba) = st.active_bass_db.lock() {
                        *ba = -16.0 * t;
                    }
                    if let Ok(mut bb) = st.crossfade_bass_db.lock() {
                        *bb = -10.0 * (1.0 - t);
                    }
                }
                if a_done && step >= 4 {
                    if let Some(ref sb) = st.crossfade_sink {
                        sb.set_volume(master);
                        sb.set_speed(st.speed);
                    }
                    break;
                }
            }
        }

        if let Ok(mut st) = self.inner.lock() {
            if st.play_gen != play_gen || !st.crossfade_active {
                return Ok(());
            }
            if let Some(old_c) = st.active_cancel.take() {
                old_c.store(true, Ordering::SeqCst);
            }
            if let Some(old_b) = st.active_buf.take() {
                if let Ok(mut g) = old_b.0.lock() {
                    g.cancelled = true;
                    old_b.1.notify_all();
                }
            }
            if let Some(old_sink) = st.sink.take() {
                old_sink.stop();
            }
            if let Ok(mut ba) = st.active_bass_db.lock() {
                *ba = 0.0;
            }
            if let Ok(mut bb) = st.crossfade_bass_db.lock() {
                *bb = 0.0;
            }
            let master = Self::perceptual_gain(st.volume_pct);
            if let Some(sb) = st.crossfade_sink.take() {
                sb.set_volume(master);
                sb.set_speed(st.speed);
                st.sink = Some(sb);
            }
            let st_ref = &mut *st;
            std::mem::swap(&mut st_ref.active_bass_db, &mut st_ref.crossfade_bass_db);
            st.active_cancel = st.crossfade_cancel.take();
            st.active_buf = st.crossfade_buf.take();
            st.crossfade_active = false;
            st.is_paused = false;
            let elapsed_ms = (started_fade.elapsed().as_secs_f64() * 1000.0 * st.speed as f64).round() as u64;
            st.paused_pos_ms = elapsed_ms;
            st.started_at = Some(Instant::now());
            st.duration_ms = dec_dur.unwrap_or(duration_ms);
            log_audio(&format!(
                "[AUTOMIX_TRACE] AUTOMIX_PROMOTE_B transition_id={} deckB='{}' final_gain_after={:.3} deckA_cancelled_only=true dur_ms={}",
                play_gen, title_b_log, master, st.duration_ms
            ));
        }

        Ok(())
    }
}

#[cfg(test)]
mod audio_trace_tests {
    use super::*;

    #[test]
    fn trace_ni_borracho_and_caprichoso() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let engine = NativeAudioEngine::new();
            let cases = [
                ("dz:ni_borracho", "Quevedo", "NI BORRACHO", 248_000u64),
                ("dz:caprichoso", "Quevedo", "CAPRICHOSO", 186_000u64),
                ("csv:nubes", "De La Rose, Omar Courtz", "NUBES", 271_000u64),
            ];
            for (uri, artist, title, dur) in cases {
                let res = engine
                    .play_track(uri.to_string(), artist.to_string(), title.to_string(), dur)
                    .await;
                eprintln!("[AUDIO_TRACE] test_play_result title='{}' res={:?}", title, res);
                for sec in 1..=11 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let snap = engine.snapshot();
                    if sec == 1 || sec == 5 || sec == 11 || !snap.is_playing {
                        eprintln!(
                            "[AUDIO_TRACE] t={}s title='{}' is_playing={} pos_ms={} dur_ms={} finished={}",
                            sec, title, snap.is_playing, snap.position_ms, snap.duration_ms, snap.finished_naturally
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn automix_transition_test() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let engine = NativeAudioEngine::new();
            let res_a = engine
                .play_track(
                    "dz:caprichoso".to_string(),
                    "Quevedo".to_string(),
                    "CAPRICHOSO".to_string(),
                    186_000,
                )
                .await;
            eprintln!("[AUTOMIX_TICK] deckA_start res={:?}", res_a);
            tokio::time::sleep(Duration::from_secs(2)).await;
            let dur = engine.snapshot().duration_ms.max(186_000);
            let seek_pos = dur.saturating_sub(20_000);
            engine.seek(seek_pos);
            eprintln!("[AUTOMIX_TICK] seeked_deckA_to={}ms (dur={}ms)", seek_pos, dur);
            tokio::time::sleep(Duration::from_secs(9)).await;
            let res_cf = engine
                .crossfade_to_track(
                    "csv:nubes".to_string(),
                    "De La Rose, Omar Courtz".to_string(),
                    "NUBES".to_string(),
                    271_000,
                    6000,
                    true,
                )
                .await;
            eprintln!("[AUTOMIX_TICK] crossfade_complete res={:?}", res_cf);
            tokio::time::sleep(Duration::from_secs(4)).await;
            let snap_after = engine.snapshot();
            eprintln!(
                "[AUTOMIX_TICK] after_promote is_playing={} pos_ms={} dur_ms={}",
                snap_after.is_playing, snap_after.position_ms, snap_after.duration_ms
            );
            assert!(snap_after.is_playing, "Deck B should remain playing after Automix promotion");
        });
    }

    #[test]
    fn verify_three_fresh_tracks_past_2min() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let engine = NativeAudioEngine::new();
            let cases = [
                ("fresh:columbia", "Quevedo", "Columbia", 186_000u64),
                ("fresh:monaco", "Bad Bunny", "MONACO", 267_000u64),
                ("fresh:luna", "Feid, ATL Jacob", "LUNA", 196_000u64),
            ];
            for (uri, artist, title, dur) in cases {
                let res = engine
                    .play_track(uri.to_string(), artist.to_string(), title.to_string(), dur)
                    .await;
                eprintln!("[VERIFY_3_TRACKS] start title='{}' res={:?}", title, res);
                assert!(res.is_ok(), "Failed to start {}: {:?}", title, res);
                for sec in 1..=122 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let snap = engine.snapshot();
                    if sec == 55 || sec == 65 || sec == 80 || sec == 105 || sec == 120 {
                        eprintln!(
                            "[VERIFY_3_TRACKS] title='{}' sec={} is_playing={} pos_ms={} dur_ms={}",
                            title, sec, snap.is_playing, snap.position_ms, snap.duration_ms
                        );
                        assert!(snap.is_playing, "{} stopped playing at {}s", title, sec);
                    }
                }
            }
        });
    }
}
