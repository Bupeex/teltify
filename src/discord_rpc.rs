use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DISCORD_CLIENT_ID: &str = "1580605784243445832";

#[derive(Clone, Debug, PartialEq)]
pub struct DiscordPresencePayload {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: Option<String>,
    pub lyric_line: Option<String>,
    pub active_line_in_telfi: Option<String>,
    pub is_playing: bool,
    pub pos_ms: u64,
    pub duration_ms: u64,
    pub playback_rate: f32,
    pub telfi_pos_ms: u64,
    pub lookahead_ms: i64,
    pub eval_pos_ms: u64,
    pub lrc_offset_tag_ms: i64,
    pub user_offset_ms: i64,
    pub line_start_ms: u64,
    pub line_end_ms: u64,
    pub remaining_ms: u64,
    pub enabled: bool,
    pub live_lyrics_enabled: bool,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct DiscordStatusSnapshot {
    pub connected: bool,
    pub label: String,
    pub pipe_name: String,
    pub last_error: String,
}

struct RpcShared {
    latest: Option<DiscordPresencePayload>,
    seq: u64,
    force_immediate: bool,
    force_reconnect: bool,
    shutdown: bool,
    status: DiscordStatusSnapshot,
}

fn shared_state() -> &'static (Mutex<RpcShared>, Condvar) {
    static STATE: OnceLock<(Mutex<RpcShared>, Condvar)> = OnceLock::new();
    STATE.get_or_init(|| {
        let pair = (
            Mutex::new(RpcShared {
                latest: None,
                seq: 0,
                force_immediate: false,
                force_reconnect: false,
                shutdown: false,
                status: DiscordStatusSnapshot {
                    connected: false,
                    label: "Esperando Discord...".to_string(),
                    pipe_name: "none".to_string(),
                    last_error: "none".to_string(),
                },
            }),
            Condvar::new(),
        );
        std::thread::Builder::new()
            .name("teltify-discord-rpc".to_string())
            .spawn(rpc_worker_loop)
            .ok();
        pair
    })
}

pub fn get_status() -> DiscordStatusSnapshot {
    let (mtx, _) = shared_state();
    mtx.lock()
        .map(|g| g.status.clone())
        .unwrap_or_else(|_| DiscordStatusSnapshot {
            connected: false,
            label: "Esperando Discord...".to_string(),
            pipe_name: "none".to_string(),
            last_error: "lock_err".to_string(),
        })
}

pub fn reconnect() {
    let (mtx, cv) = shared_state();
    if let Ok(mut g) = mtx.lock() {
        g.force_reconnect = true;
        g.force_immediate = true;
        g.seq = g.seq.wrapping_add(1);
        cv.notify_one();
    }
}

pub fn clear_on_exit() {
    let (mtx, cv) = shared_state();
    if let Ok(mut g) = mtx.lock() {
        g.shutdown = true;
        g.latest = Some(DiscordPresencePayload {
            track_id: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            cover_url: None,
            lyric_line: None,
            active_line_in_telfi: None,
            is_playing: false,
            pos_ms: 0,
            duration_ms: 0,
            playback_rate: 1.0,
            telfi_pos_ms: 0,
            lookahead_ms: 450,
            eval_pos_ms: 0,
            lrc_offset_tag_ms: 0,
            user_offset_ms: 0,
            line_start_ms: 0,
            line_end_ms: 0,
            remaining_ms: 0,
            enabled: false,
            live_lyrics_enabled: false,
            reason: "app_exit".to_string(),
        });
        g.force_immediate = true;
        g.seq = g.seq.wrapping_add(1);
        cv.notify_one();
    }
}

pub fn update_presence(payload: DiscordPresencePayload) {
    let immediate = matches!(
        payload.reason.as_str(),
        "track_change"
            | "play_pause"
            | "seek"
            | "playback_rate"
            | "lyrics_loaded"
            | "lookahead_change"
            | "toggle_rpc"
            | "toggle_lyrics"
            | "reconnect"
            | "app_exit"
    );
    let (mtx, cv) = shared_state();
    if let Ok(mut g) = mtx.lock() {
        g.latest = Some(payload);
        if immediate {
            g.force_immediate = true;
        }
        g.seq = g.seq.wrapping_add(1);
        cv.notify_one();
    }
}

fn clean_rpc_text(s: &str, max_chars: usize, fallback: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|&c| !matches!(c, '\u{2060}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\r' | '\n'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    let count = trimmed.chars().count();
    let mut out = if count > max_chars {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s = s.trim_end().to_string();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    };
    if out.chars().count() < 2 {
        out = format!("♪ {}", out);
    }
    out
}

#[cfg(target_os = "windows")]
fn send_ipc_frame(pipe: &mut std::fs::File, opcode: u32, json: &str) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = json.as_bytes();
    let len = bytes.len() as u32;
    let mut header = [0u8; 8];
    header[0..4].copy_from_slice(&opcode.to_le_bytes());
    header[4..8].copy_from_slice(&len.to_le_bytes());
    pipe.write_all(&header)?;
    pipe.write_all(bytes)?;
    pipe.flush()
}

#[cfg(target_os = "windows")]
fn read_ipc_frame(pipe: &mut std::fs::File) -> std::io::Result<(u32, String)> {
    use std::io::Read;
    let mut header = [0u8; 8];
    pipe.read_exact(&mut header)?;
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "ipc frame too large",
        ));
    }
    let mut buf = vec![0u8; len];
    pipe.read_exact(&mut buf)?;
    let body = String::from_utf8_lossy(&buf).to_string();
    Ok((opcode, body))
}

#[cfg(target_os = "windows")]
fn connect_discord_pipe() -> Result<(std::fs::File, String), String> {
    use std::fs::OpenOptions;
    let mut last_err = "no_pipe".to_string();
    for idx in 0..=9 {
        let path = format!("\\\\.\\pipe\\discord-ipc-{}", idx);
        match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(mut pipe) => {
                let handshake = serde_json::json!({
                    "v": 1,
                    "client_id": DISCORD_CLIENT_ID
                })
                .to_string();
                if let Err(e) = send_ipc_frame(&mut pipe, 0, &handshake) {
                    last_err = format!("handshake_write: {}", e);
                    continue;
                }
                match read_ipc_frame(&mut pipe) {
                    Ok((op, body)) => {
                        if op == 1 && body.contains("READY") {
                            return Ok((pipe, path));
                        }
                        if op == 2 || body.contains("\"code\"") {
                            last_err = format!("handshake_err: {}", body);
                            continue;
                        }
                        return Ok((pipe, path));
                    }
                    Err(e) => {
                        last_err = format!("handshake_read: {}", e);
                    }
                }
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }
    Err(last_err)
}

fn rpc_worker_loop() {
    #[cfg(not(target_os = "windows"))]
    {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let (mtx, cv) = shared_state();
        let mut pipe_opt: Option<(std::fs::File, String)> = None;
        let mut backoff_secs = 3u64;
        let mut next_connect_at = Instant::now();
        let mut last_sent_seq = 0u64;
        let mut last_sent_at = Instant::now() - Duration::from_secs(30);
        let mut lyric_cooldown_ms = 2200u64;
        let mut last_sent_key = String::new();

        loop {
            let (payload_opt, seq_now, immediate, reconnect_req, shutdown) = {
                let mut g = match mtx.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                if g.seq == last_sent_seq && !g.force_reconnect && !g.shutdown {
                    let wait_dur = if pipe_opt.is_none() {
                        Duration::from_millis(1000)
                    } else {
                        Duration::from_millis(1500)
                    };
                    let (ng, _) = cv.wait_timeout(g, wait_dur).unwrap_or_else(|e| e.into_inner());
                    g = ng;
                }
                let p = g.latest.clone();
                let s = g.seq;
                let imm = g.force_immediate;
                let rec = g.force_reconnect;
                let sd = g.shutdown;
                g.force_immediate = false;
                g.force_reconnect = false;
                (p, s, imm, rec, sd)
            };

            if reconnect_req {
                pipe_opt = None;
                next_connect_at = Instant::now();
                backoff_secs = 3;
                last_sent_key.clear();
            }

            if pipe_opt.is_none() && !shutdown && Instant::now() >= next_connect_at {
                let enabled_in_settings = payload_opt.as_ref().map(|p| p.enabled).unwrap_or(true);
                match connect_discord_pipe() {
                    Ok((pipe, path)) => {
                        pipe_opt = Some((pipe, path.clone()));
                        backoff_secs = 3;
                        if let Ok(mut g) = mtx.lock() {
                            g.status = DiscordStatusSnapshot {
                                connected: true,
                                label: "Conectado a Discord".to_string(),
                                pipe_name: path.clone(),
                                last_error: "none".to_string(),
                            };
                        }
                        crate::native_audio::log_audio(&format!(
                            "[DISCORD_RPC_DEBUG] client_id_used={} enabled_in_settings={} pipe_found='{}' connect_status=ok last_error=none update_reason=connect",
                            DISCORD_CLIENT_ID, enabled_in_settings, path
                        ));
                    }
                    Err(err) => {
                        if let Ok(mut g) = mtx.lock() {
                            g.status = DiscordStatusSnapshot {
                                connected: false,
                                label: "Esperando Discord...".to_string(),
                                pipe_name: "none".to_string(),
                                last_error: err.clone(),
                            };
                        }
                        crate::native_audio::log_audio(&format!(
                            "[DISCORD_RPC_DEBUG] client_id_used={} enabled_in_settings={} pipe_found=none connect_status=waiting last_error='{}' backoff_s={}",
                            DISCORD_CLIENT_ID, enabled_in_settings, err, backoff_secs
                        ));
                        next_connect_at = Instant::now() + Duration::from_secs(backoff_secs);
                        backoff_secs = match backoff_secs {
                            3 => 10,
                            _ => 20,
                        };
                    }
                }
            }

            let Some(payload) = payload_opt else {
                if shutdown {
                    break;
                }
                continue;
            };

            if seq_now == last_sent_seq && !last_sent_key.is_empty() && !shutdown {
                continue;
            }

            // Throttle lyric-only updates to avoid Discord IPC rate limits, coalescing to the latest payload
            let elapsed_ms = last_sent_at.elapsed().as_millis() as u64;
            let cooldown_left_ms = if immediate || shutdown {
                0
            } else {
                lyric_cooldown_ms.saturating_sub(elapsed_ms)
            };
            if cooldown_left_ms > 0 {
                if let Ok(g) = mtx.lock() {
                    let wait_slice = Duration::from_millis(cooldown_left_ms.min(250));
                    let _ = cv.wait_timeout(g, wait_slice);
                }
                continue;
            }

            let Some((ref mut pipe, ref pipe_path)) = pipe_opt else {
                if shutdown {
                    break;
                }
                continue;
            };

            let pid = std::process::id();
            let (
                activity_json,
                dedup_key,
                details_dbg,
                state_dbg,
                lyric_dbg,
                large_img_dbg,
                discord_start_ts,
                discord_end_ts,
            ) =
                if !payload.enabled || payload.title.trim().is_empty() {
                    let act = serde_json::json!({
                        "cmd": "SET_ACTIVITY",
                        "args": { "pid": pid },
                        "nonce": format!("teltify_clr_{}", pid)
                    });
                    (
                        act.to_string(),
                        format!("CLEAR|{}", payload.enabled),
                        "none".to_string(),
                        "none".to_string(),
                        "none".to_string(),
                        "none".to_string(),
                        0u64,
                        0u64,
                    )
                } else {
                    let title_clean = clean_rpc_text(&payload.title, 120, "Teltify");
                    let artist_clean = clean_rpc_text(&payload.artist, 120, "Música");
                    let album_clean = clean_rpc_text(&payload.album, 100, "Teltify");
                    let has_live_lyric = payload.live_lyrics_enabled
                        && payload.lyric_line.as_ref().map(|l| !l.trim().is_empty()).unwrap_or(false);

                    let (details, state, lyric_sent) = if has_live_lyric {
                        let l_txt = clean_rpc_text(
                            payload.lyric_line.as_deref().unwrap_or(""),
                            128,
                            "♪ Instrumental",
                        );
                        let det = clean_rpc_text(
                            &format!("{} — {}", title_clean, artist_clean),
                            128,
                            &title_clean,
                        );
                        (det, l_txt.clone(), l_txt)
                    } else if !payload.is_playing {
                        (
                            clean_rpc_text(&title_clean, 128, "Teltify"),
                            clean_rpc_text(&format!("En pausa · {}", artist_clean), 128, "En pausa"),
                            "none".to_string(),
                        )
                    } else {
                        (
                            clean_rpc_text(&title_clean, 128, "Teltify"),
                            clean_rpc_text(&artist_clean, 128, "Música"),
                            "none".to_string(),
                        )
                    };

                    let mut act_obj = serde_json::json!({
                        "type": 2,
                        "status_display_type": 1,
                        "details": details,
                        "state": state,
                    });

                    let large_img_val = payload
                        .cover_url
                        .as_deref()
                        .map(|u| u.trim())
                        .filter(|u| u.starts_with("https://"))
                        .map(|u| u.to_string());

                    let large_text = if album_clean != "Teltify" {
                        format!("{} · Teltify", album_clean)
                    } else {
                        "Teltify".to_string()
                    };
                    let mut assets = serde_json::Map::new();
                    if let Some(ref img_url) = large_img_val {
                        assets.insert("large_image".to_string(), serde_json::Value::String(img_url.clone()));
                    } else {
                        assets.insert("large_image".to_string(), serde_json::Value::String("telfity_logo".to_string()));
                    }
                    assets.insert("large_text".to_string(), serde_json::Value::String(large_text));
                    act_obj["assets"] = serde_json::Value::Object(assets);

                    let (discord_start_ts, discord_end_ts) = if payload.is_playing && payload.duration_ms > 0 {
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        let rate = (payload.playback_rate as f64).clamp(0.25, 4.0);
                        let pos_clamped = payload.telfi_pos_ms.min(payload.duration_ms);
                        let wall_elapsed_ms = ((pos_clamped as f64) / rate).round() as u64;
                        let wall_total_ms = ((payload.duration_ms as f64) / rate).round() as u64;
                        let start_ms = now_ms.saturating_sub(wall_elapsed_ms);
                        let end_ms = start_ms.saturating_add(wall_total_ms);
                        if start_ms < end_ms {
                            act_obj["timestamps"] = serde_json::json!({
                                "start": start_ms,
                                "end": end_ms
                            });
                            (start_ms, end_ms)
                        } else {
                            (0, 0)
                        }
                    } else {
                        (0, 0)
                    };

                    let cmd = serde_json::json!({
                        "cmd": "SET_ACTIVITY",
                        "args": {
                            "pid": pid,
                            "activity": act_obj
                        },
                        "nonce": format!("teltify_{}_{}", pid, seq_now)
                    });
                    let key = format!(
                        "{}|{}|{}|{}|{}",
                        payload.enabled,
                        payload.is_playing,
                        details,
                        state,
                        large_img_val.as_deref().unwrap_or("logo")
                    );
                    (
                        cmd.to_string(),
                        key,
                        details,
                        state,
                        lyric_sent,
                        large_img_val.unwrap_or_else(|| "telfity_logo".to_string()),
                        discord_start_ts,
                        discord_end_ts,
                    )
                };

            if dedup_key == last_sent_key && !immediate && !shutdown {
                last_sent_seq = seq_now;
                continue;
            }

            let ipc_t0 = Instant::now();
            if let Err(e) = send_ipc_frame(pipe, 1, &activity_json) {
                let err_s = e.to_string();
                let ipc_send_ms = ipc_t0.elapsed().as_millis() as u64;
                crate::native_audio::log_audio(&format!(
                    "[DISCORD_LYRICS_SYNC_DEBUG] track_id='{}' telfi_pos_ms={} lookahead_ms={} eval_pos_ms={} lrc_offset_tag_ms={} user_offset_ms={} playback_rate={:.2} active_line_in_telfi='{}' line_sent_to_discord='{}' line_start_ms={} line_end_ms={} remaining_ms={} cooldown_left_ms={} ipc_send_ms={} discord_start_ts={} discord_end_ts={} rate_limited_or_err='{}'",
                    payload.track_id,
                    payload.telfi_pos_ms,
                    payload.lookahead_ms,
                    payload.eval_pos_ms,
                    payload.lrc_offset_tag_ms,
                    payload.user_offset_ms,
                    payload.playback_rate,
                    payload.active_line_in_telfi.as_deref().unwrap_or("none"),
                    lyric_dbg,
                    payload.line_start_ms,
                    payload.line_end_ms,
                    payload.remaining_ms,
                    cooldown_left_ms,
                    ipc_send_ms,
                    discord_start_ts,
                    discord_end_ts,
                    err_s
                ));
                pipe_opt = None;
                next_connect_at = Instant::now() + Duration::from_secs(3);
                if let Ok(mut g) = mtx.lock() {
                    g.status = DiscordStatusSnapshot {
                        connected: false,
                        label: "Esperando Discord...".to_string(),
                        pipe_name: "none".to_string(),
                        last_error: err_s,
                    };
                }
                if shutdown {
                    break;
                }
                continue;
            }

            let mut ack_err = "none".to_string();
            if let Ok((_, resp_body)) = read_ipc_frame(pipe) {
                let low = resp_body.to_ascii_lowercase();
                if low.contains("\"evt\":\"error\"") || low.contains("rate_limit") {
                    ack_err = resp_body.clone();
                    lyric_cooldown_ms = (lyric_cooldown_ms + 1500).clamp(4000, 6000);
                } else if lyric_cooldown_ms > 2200 {
                    lyric_cooldown_ms = lyric_cooldown_ms.saturating_sub(400).max(2200);
                }
            }
            let ipc_send_ms = ipc_t0.elapsed().as_millis() as u64;

            last_sent_seq = seq_now;
            last_sent_at = Instant::now();
            last_sent_key = dedup_key;

            crate::native_audio::log_audio(&format!(
                "[DISCORD_LYRICS_SYNC_DEBUG] track_id='{}' telfi_pos_ms={} lookahead_ms={} eval_pos_ms={} lrc_offset_tag_ms={} user_offset_ms={} playback_rate={:.2} active_line_in_telfi='{}' line_sent_to_discord='{}' line_start_ms={} line_end_ms={} remaining_ms={} cooldown_left_ms={} ipc_send_ms={} discord_start_ts={} discord_end_ts={} rate_limited_or_err='{}'",
                payload.track_id,
                payload.telfi_pos_ms,
                payload.lookahead_ms,
                payload.eval_pos_ms,
                payload.lrc_offset_tag_ms,
                payload.user_offset_ms,
                payload.playback_rate,
                payload.active_line_in_telfi.as_deref().unwrap_or("none"),
                lyric_dbg,
                payload.line_start_ms,
                payload.line_end_ms,
                payload.remaining_ms,
                cooldown_left_ms,
                ipc_send_ms,
                discord_start_ts,
                discord_end_ts,
                ack_err
            ));
            crate::native_audio::log_audio(&format!(
                "[DISCORD_RPC_DEBUG] client_id_used={} enabled_in_settings={} pipe_found='{}' connect_status=ok last_error='{}' payload_sent=(activity_type=Listening details='{}' state='{}' timestamps={} large_image='{}') lyrics_line_sent='{}' update_reason={}",
                DISCORD_CLIENT_ID,
                payload.enabled,
                pipe_path,
                ack_err,
                details_dbg,
                state_dbg,
                payload.is_playing && payload.duration_ms > 0,
                large_img_dbg,
                lyric_dbg,
                payload.reason
            ));

            if shutdown {
                break;
            }
        }
    }
}
