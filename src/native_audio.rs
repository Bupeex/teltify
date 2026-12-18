use std::f32::consts::PI;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rodio::{OutputStream, OutputStreamBuilder, Sink, Source};

use crate::backend::free_stream::{
    infer_required_user_agent, resolve_validated_stream_for_track, shared_stream_http_client,
    ValidatedAudioStream,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpatialEffect {
    Normal,
    ClosedRoom,
    ConcertHall,
    CarSubBass,
    Surround8D,
}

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

#[derive(Clone, Debug)]
pub struct DspParams {
    pub eq_enabled: bool,
    pub eq_bands: [f32; 10], // -12..+12 dB
    pub preamp_db: f32,       // 0..18 dB
    pub bass_boost_db: f32,   // 0..15 dB
    pub instrumental: bool,
    pub spatial: SpatialEffect,
}

impl Default for DspParams {
    fn default() -> Self {
        Self {
            eq_enabled: false,
            eq_bands: [0.0; 10],
            preamp_db: 0.0,
            bass_boost_db: 0.0,
            instrumental: false,
            spatial: SpatialEffect::Normal,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AudioSnapshot {
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub finished_naturally: bool,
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
                    while !guard.eof && !guard.cancelled && guard.error.is_none() {
                        guard = cv.wait(guard).map_err(|_| io::Error::other("lock poisoned"))?;
                    }
                    guard.data.len() as i64 + delta
                }
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        let target_u64 = target as u64;
        while target_u64 > guard.data.len() as u64 && !guard.eof && !guard.cancelled && guard.error.is_none() {
            guard = cv.wait(guard).map_err(|_| io::Error::other("lock poisoned"))?;
        }
        self.pos = target_u64.min(guard.data.len() as u64);
        Ok(self.pos)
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
        let y = b0 * x + self.z1;
        self.z1 = b1 * x - a1 * y + self.z2;
        self.z2 = b2 * x - a2 * y;
        y
    }
}

fn peaking_coeffs(sr: f32, freq: f32, q: f32, gain_db: f32) -> (f32, f32, f32, f32, f32) {
    let a = 10.0_f32.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * freq.min(sr * 0.45) / sr;
    let alpha = w0.sin() / (2.0 * q);
    let cos_w0 = w0.cos();
    let b0 = 1.0 + alpha * a;
    let b1 = -2.0 * cos_w0;
    let b2 = 1.0 - alpha * a;
    let a0 = 1.0 + alpha / a;
    let a1 = -2.0 * cos_w0;
    let a2 = 1.0 - alpha / a;
    (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
}

fn lowpass_coeffs(sr: f32, freq: f32, q: f32) -> (f32, f32, f32, f32, f32) {
    let w0 = 2.0 * PI * freq.min(sr * 0.45) / sr;
    let alpha = w0.sin() / (2.0 * q);
    let cos_w0 = w0.cos();
    let b1 = 1.0 - cos_w0;
    let b0 = b1 * 0.5;
    let b2 = b0;
    let a0 = 1.0 + alpha;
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
    spectrum: Arc<Mutex<[f32; 32]>>,
    acc: [f32; 32],
    sample_idx: usize,
    band_idx: usize,
    // Per-channel filters (L/R)
    eq_states: [[BiquadState; 10]; 2],
    bass_states: [BiquadState; 2],
    lp_states: [BiquadState; 2],
    // Stereo pair buffer for Mid/Side & 8D panning
    pending_r: Option<f32>,
    phase_8d: f32,
    // Simple delay line for Concert Hall
    delay_buf: Vec<f32>,
    delay_pos: usize,
    counter: usize,
}

impl<S> DspChainSource<S>
where
    S: Source<Item = f32>,
{
    fn new(inner: S, dsp: Arc<Mutex<DspParams>>, spectrum: Arc<Mutex<[f32; 32]>>) -> Self {
        let channels = inner.channels().max(1);
        let sample_rate = inner.sample_rate().max(8000);
        let delay_len = (sample_rate as usize * 2 * 95) / 1000; // ~95ms stereo delay
        let cached_dsp = dsp.lock().map(|g| g.clone()).unwrap_or_default();
        Self {
            inner,
            channels,
            sample_rate,
            dsp,
            cached_dsp,
            spectrum,
            acc: [0.0; 32],
            sample_idx: 0,
            band_idx: 0,
            eq_states: [[BiquadState::new(); 10]; 2],
            bass_states: [BiquadState::new(); 2],
            lp_states: [BiquadState::new(); 2],
            pending_r: None,
            phase_8d: 0.0,
            delay_buf: vec![0.0; delay_len.max(64)],
            delay_pos: 0,
            counter: 0,
        }
    }

    fn process_frame(&mut self, l_in: f32, r_in: f32) -> (f32, f32) {
        let sr = self.sample_rate as f32;
        let mut l = l_in;
        let mut r = r_in;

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

        // 3. 10-band EQ
        if self.cached_dsp.eq_enabled {
            const FREQS: [f32; 10] = [32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
            for (bi, &freq) in FREQS.iter().enumerate() {
                let db = self.cached_dsp.eq_bands[bi];
                if db.abs() > 0.15 {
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

        // 5. Spatial / Immersive Effects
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

        // Soft limiter to prevent clipping
        (l.tanh(), r.tanh())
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
        }
        let l_in = self.inner.next()?;
        let r_in = if self.channels >= 2 {
            self.inner.next().unwrap_or(l_in)
        } else {
            l_in
        };
        let (l_out, r_out) = self.process_frame(l_in, r_in);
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
}

#[derive(Clone)]
pub struct NativeAudioEngine {
    inner: Arc<Mutex<EngineState>>,
    gen_counter: Arc<AtomicU64>,
}

impl NativeAudioEngine {
    pub fn new() -> Self {
        let stream = OutputStreamBuilder::open_default_stream().ok();
        Self {
            inner: Arc::new(Mutex::new(EngineState {
                _stream: stream,
                sink: None,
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
            })),
            gen_counter: Arc::new(AtomicU64::new(0)),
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
            p.powf(1.85).max(0.004)
        }
    }

    pub fn set_volume(&self, pct: f32) {
        if let Ok(mut st) = self.inner.lock() {
            st.volume_pct = pct.clamp(0.0, 100.0);
            let gain = Self::perceptual_gain(st.volume_pct);
            if let Some(ref sink) = st.sink {
                sink.set_volume(gain);
            }
        }
    }

    pub fn toggle_play(&self) {
        let (should_pause, gain) = {
            let Ok(st) = self.inner.lock() else { return };
            (st.sink.is_some() && !st.is_paused, Self::perceptual_gain(st.volume_pct))
        };

        if should_pause {
            let inner = self.inner.clone();
            std::thread::spawn(move || {
                let steps = 16;
                for i in 1..=steps {
                    let frac = 1.0 - (i as f32 / steps as f32);
                    if let Ok(st) = inner.lock() {
                        if st.is_paused {
                            return;
                        }
                        if let Some(ref sink) = st.sink {
                            sink.set_volume(gain * frac);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(22));
                }
                if let Ok(mut st) = inner.lock() {
                    if let Some(ref sink) = st.sink {
                        sink.pause();
                        sink.set_volume(Self::perceptual_gain(st.volume_pct));
                    }
                    if let Some(started) = st.started_at.take() {
                        st.paused_pos_ms = st.paused_pos_ms.saturating_add(started.elapsed().as_millis() as u64);
                    }
                    st.is_paused = true;
                }
            });
        } else if let Ok(mut st) = self.inner.lock() {
            if let Some(ref sink) = st.sink {
                sink.set_volume(Self::perceptual_gain(st.volume_pct));
                sink.play();
                st.is_paused = false;
                st.started_at = Some(Instant::now());
            }
        }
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
                spectrum: [0.05; 32],
            };
        };
        let mut pos_ms = st.paused_pos_ms;
        if !st.is_paused {
            if let Some(started) = st.started_at {
                pos_ms = pos_ms.saturating_add(started.elapsed().as_millis() as u64);
            }
        }
        let finished = if let Some(ref sink) = st.sink {
            let near_end = st.duration_ms == 0 || pos_ms.saturating_add(4000) >= st.duration_ms;
            !st.is_paused && sink.empty() && pos_ms > 2500 && near_end
        } else {
            false
        };
        if finished {
            st.is_paused = true;
            st.started_at = None;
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
            spectrum: spec,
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
                if let Some(sink) = st.sink.take() {
                    sink.stop();
                }
                st.is_paused = true;
                st.started_at = None;
                st.paused_pos_ms = 0;
                st.duration_ms = duration_ms;
            }
        }

        let validated: ValidatedAudioStream = resolve_validated_stream_for_track(
            &uri,
            &artist,
            &title,
            if duration_ms > 0 { Some(duration_ms) } else { None },
        )
        .await?;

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
        let start_offset = validated.head_bytes.len() as u64;
        let total_expected = validated.total_len;

        tokio::spawn(async move {
            let need_more = total_expected.map(|t| start_offset < t).unwrap_or(true);
            if !need_more {
                return;
            }
            let ua = infer_required_user_agent(&url_dl);
            let range_hdr = format!("bytes={}-", start_offset);
            let resp = shared_stream_http_client()
                .get(&url_dl)
                .header(reqwest::header::USER_AGENT, ua)
                .header(reqwest::header::RANGE, range_hdr)
                .send()
                .await;

            match resp {
                Ok(r) if r.status().is_success() || r.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
                    let mut stream = r.bytes_stream();
                    while let Some(chunk) = stream.next().await {
                        if cancel_dl.load(Ordering::SeqCst) {
                            break;
                        }
                        match chunk {
                            Ok(b) if !b.is_empty() => {
                                if let Ok(mut g) = shared_dl.0.lock() {
                                    g.data.extend_from_slice(&b);
                                    shared_dl.1.notify_all();
                                }
                            }
                            Err(e) => {
                                if let Ok(mut g) = shared_dl.0.lock() {
                                    g.error = Some(e.to_string());
                                    shared_dl.1.notify_all();
                                }
                                return;
                            }
                            _ => {}
                        }
                    }
                    if let Ok(mut g) = shared_dl.0.lock() {
                        g.eof = true;
                        shared_dl.1.notify_all();
                    }
                }
                Ok(r) => {
                    if let Ok(mut g) = shared_dl.0.lock() {
                        g.error = Some(format!("HTTP {}", r.status()));
                        shared_dl.1.notify_all();
                    }
                }
                Err(e) => {
                    if let Ok(mut g) = shared_dl.0.lock() {
                        g.error = Some(e.to_string());
                        shared_dl.1.notify_all();
                    }
                }
            }
        });

        let inner_play = self.inner.clone();
        let reader = ProgressiveStreamReader::new(shared);
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let decoder = rodio::Decoder::new(reader).map_err(|e| format!("Decoder error: {}", e))?;
            let dec_dur = decoder.total_duration().map(|d| d.as_millis() as u64);

            let mut st = inner_play.lock().map_err(|_| "Audio lock poisoned".to_string())?;
            if st.play_gen != play_gen {
                return Ok(());
            }
            if st._stream.is_none() {
                st._stream = OutputStreamBuilder::open_default_stream().ok();
            }
            let Some(ref stream) = st._stream else {
                return Err("No WASAPI audio output device available".to_string());
            };
            let sink = Sink::connect_new(stream.mixer());
            sink.set_volume(Self::perceptual_gain(st.volume_pct));
            sink.set_speed(st.speed);
            let tap = DspChainSource::new(decoder, st.dsp.clone(), st.spectrum.clone());
            sink.append(tap);
            sink.play();

            if let Some(d) = dec_dur {
                if d > 0 {
                    st.duration_ms = d;
                }
            }
            st.sink = Some(sink);
            st.is_paused = false;
            st.paused_pos_ms = 0;
            st.started_at = Some(Instant::now());
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())??;

        Ok(())
    }
}
