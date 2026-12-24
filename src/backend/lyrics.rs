use crate::config;
use crate::models::{LyricLine, LyricWord, LyricsResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricsCandidate {
    pub track_name: String,
    pub artist_name: String,
    pub album_name: String,
    pub duration_sec: Option<u64>,
    pub synced: bool,
    pub instrumental: bool,
    pub synced_lyrics: Option<String>,
    pub plain_lyrics: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedLyricsV2 {
    version: u8,
    saved_at_sec: u64,
    matched_artist: String,
    matched_title: String,
    matched_duration_sec: Option<u64>,
    response: LyricsResponse,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct BlockedLyricsList {
    blocked: Vec<(String, String)>,
}

fn now_epoch_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn track_hash(artist: &str, track: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(artist.trim().to_lowercase().as_bytes());
    hasher.update(b"::");
    hasher.update(track.trim().to_lowercase().as_bytes());
    format!("{:x}", hasher.finalize())[..24].to_string()
}

fn cache_v2_path(artist: &str, track: &str) -> std::path::PathBuf {
    config::lyrics_cache_dir().join(format!("v3_{}.json", track_hash(artist, track)))
}

fn manual_cache_path(artist: &str, track: &str) -> std::path::PathBuf {
    config::lyrics_cache_dir().join(format!("manual_{}.json", track_hash(artist, track)))
}

fn blocked_cache_path(artist: &str, track: &str) -> std::path::PathBuf {
    config::lyrics_cache_dir().join(format!("blocked_{}.json", track_hash(artist, track)))
}

fn strip_accents(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' | 'Á' | 'À' | 'Ä' | 'Â' => 'a',
            'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'Ó' | 'Ò' | 'Ö' | 'Ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
            'ñ' | 'Ñ' => 'n',
            _ => c,
        })
        .collect()
}

fn norm_clean(s: &str) -> String {
    let folded = strip_accents(s).to_lowercase();
    let mut out = String::with_capacity(folded.len());
    let mut prev_space = true;
    for ch in folded.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

fn spaceless_key(s: &str) -> String {
    strip_accents(s)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn strip_metadata_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            _ if paren_depth == 0 && bracket_depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split('|').next().unwrap_or(&out).trim().to_string()
}

fn split_artists(raw: &str) -> Vec<String> {
    let lower = strip_accents(raw).to_lowercase();
    let replaced = lower
        .replace(" feat. ", ",")
        .replace(" feat ", ",")
        .replace(" ft. ", ",")
        .replace(" ft ", ",")
        .replace(" x ", ",")
        .replace('&', ",")
        .replace('/', ",");
    replaced
        .split(',')
        .map(|p| norm_clean(p))
        .filter(|p| !p.is_empty())
        .collect()
}

fn levenshtein_sim(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();
    if m == 0 || n == 0 {
        return 0.0;
    }
    let mut dp: Vec<usize> = (0..=n).collect();
    for i in 1..=m {
        let mut prev = dp[0];
        dp[0] = i;
        for j in 1..=n {
            let tmp = dp[j];
            let cost = if a_chars[i - 1] == b_chars[j - 1] { 0 } else { 1 };
            dp[j] = (dp[j] + 1).min(dp[j - 1] + 1).min(prev + cost);
            prev = tmp;
        }
    }
    1.0 - (dp[n] as f32 / (m.max(n) as f32))
}

fn verify_candidate(
    req_artist: &str,
    req_title: &str,
    req_dur_sec: Option<u64>,
    cand: &LyricsCandidate,
    blocked: &[(String, String)],
) -> Result<i32, &'static str> {
    // Skip user-blocked wrong lyrics
    let cand_a_norm = norm_clean(&cand.artist_name);
    let cand_t_norm = norm_clean(&cand.track_name);
    if blocked
        .iter()
        .any(|(ba, bt)| norm_clean(ba) == cand_a_norm && norm_clean(bt) == cand_t_norm)
    {
        return Err("rejected:blocked_by_user");
    }

    // 1. Hard Reject: artist_mismatch
    let req_artists = split_artists(req_artist);
    let cand_artists = split_artists(&cand.artist_name);
    let primary_req = req_artists.first().cloned().unwrap_or_default();
    let mut best_artist_sim = 0.0f32;
    for ra in &req_artists {
        for ca in &cand_artists {
            let sim = levenshtein_sim(ra, ca);
            if sim > best_artist_sim {
                best_artist_sim = sim;
            }
        }
    }
    // Primary artist must match closely (>= 0.85, or exact if <= 6 chars)
    let mut primary_sim = 0.0f32;
    for ca in &cand_artists {
        let sim = levenshtein_sim(&primary_req, ca);
        if sim > primary_sim {
            primary_sim = sim;
        }
    }
    let artist_ok = if primary_req.chars().count() <= 6 {
        cand_artists.iter().any(|ca| ca == &primary_req) || primary_sim >= 0.90
    } else {
        primary_sim >= 0.85 || best_artist_sim >= 0.88
    };
    if !artist_ok {
        eprintln!(
            "[LYRICS_VERIFY_DEBUG] provider={} candTitle='{}' candArtist='{}' artistSim={:.2} -> rejected:artist_mismatch",
            cand.source, cand.track_name, cand.artist_name, primary_sim
        );
        return Err("rejected:artist_mismatch");
    }

    // 2. Hard Reject: title_mismatch
    let req_t_clean = norm_clean(&strip_metadata_tags(req_title));
    let cand_t_clean = norm_clean(&strip_metadata_tags(&cand.track_name));
    let req_t_sl = spaceless_key(&strip_metadata_tags(req_title));
    let cand_t_sl = spaceless_key(&strip_metadata_tags(&cand.track_name));

    let title_sim = if !req_t_sl.is_empty() && req_t_sl == cand_t_sl {
        1.0
    } else {
        levenshtein_sim(&req_t_clean, &cand_t_clean)
    };
    if title_sim < 0.82 {
        eprintln!(
            "[LYRICS_VERIFY_DEBUG] provider={} candTitle='{}' candArtist='{}' artistSim={:.2} titleSim={:.2} -> rejected:title_mismatch",
            cand.source, cand.track_name, cand.artist_name, primary_sim, title_sim
        );
        return Err("rejected:title_mismatch");
    }

    // 3. Hard Reject: duration_mismatch (strict ±3s tolerance)
    let max_diff: i64 = 3;
    let mut dur_diff_score = 0i32;
    if let (Some(rd), Some(cd)) = (req_dur_sec.filter(|&d| d > 0), cand.duration_sec.filter(|&d| d > 0)) {
        let diff = (rd as i64 - cd as i64).abs();
        if diff > max_diff {
            eprintln!(
                "[LYRICS_MATCH_DEBUG] reqTitle='{}' reqArtist='{}' reqDur={}s candTitle='{}' candArtist='{}' candDur={}s diff={}s -> rejected:duration_mismatch",
                req_title, req_artist, rd, cand.track_name, cand.artist_name, cd, diff
            );
            return Err("rejected:duration_mismatch");
        }
        dur_diff_score = -(diff as i32) * 3;
        if diff <= 2 {
            dur_diff_score += 30;
        }
    }

    let mut score = (primary_sim * 100.0) as i32 + (title_sim * 100.0) as i32 + dur_diff_score;
    if cand.synced {
        score += 40;
        if cand.synced_lyrics.as_deref().map(|s| s.contains('<')).unwrap_or(false) {
            score += 50;
        }
    }
    eprintln!(
        "[LYRICS_MATCH_DEBUG] provider={} reqTitle='{}' reqArtist='{}' reqDur={:?}s candTitle='{}' candArtist='{}' candDur={:?}s artistSim={:.2} titleSim={:.2} -> accepted (score={})",
        cand.source, req_title, req_artist, req_dur_sec, cand.track_name, cand.artist_name, cand.duration_sec, primary_sim, title_sim, score
    );
    Ok(score)
}

pub fn parse_lrc_with_offset(lrc: &str) -> (Vec<LyricLine>, i64) {
    let mut lrc_offset_tag_ms: i64 = 0;
    let mut lines = Vec::new();
    for raw_line in lrc.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest_off) = trimmed.strip_prefix("[offset:").and_then(|s| s.strip_suffix(']')) {
            if let Ok(off) = rest_off.trim().parse::<i64>() {
                lrc_offset_tag_ms = off;
            }
            continue;
        }
        let mut rest = trimmed;
        let mut timestamps = Vec::new();
        while rest.starts_with('[') {
            if let Some(close) = rest.find(']') {
                let tag = &rest[1..close];
                if let Some(ms) = parse_timestamp_ms(tag) {
                    timestamps.push(ms);
                    rest = &rest[close + 1..];
                    continue;
                }
            }
            break;
        }
        let (clean_text, words) =
            parse_enhanced_words(rest.trim(), timestamps.first().copied().unwrap_or(0));
        for ts in timestamps {
            lines.push(LyricLine {
                time_ms: ts,
                text: clean_text.clone(),
                words: words.clone(),
            });
        }
    }
    if lrc_offset_tag_ms != 0 {
        for l in &mut lines {
            l.time_ms = (l.time_ms as i64 - lrc_offset_tag_ms).max(0) as u64;
            for w in &mut l.words {
                w.time_ms = (w.time_ms as i64 - lrc_offset_tag_ms).max(0) as u64;
            }
        }
    }
    lines.sort_by_key(|l| l.time_ms);
    (lines, lrc_offset_tag_ms)
}

pub fn parse_lrc(lrc: &str) -> Vec<LyricLine> {
    parse_lrc_with_offset(lrc).0
}

fn parse_timestamp_ms(tag: &str) -> Option<u64> {
    let parts: Vec<&str> = tag.split(':').collect();
    if parts.len() != 2 {
        return None;
    }
    let mins: u64 = parts[0].trim().parse().ok()?;
    let sec_parts: Vec<&str> = parts[1].trim().split('.').collect();
    let secs: u64 = sec_parts[0].parse().ok()?;
    let frac_ms: u64 = if sec_parts.len() >= 2 {
        let f = sec_parts[1];
        match f.len() {
            1 => f.parse::<u64>().ok()? * 100,
            2 => f.parse::<u64>().ok()? * 10,
            _ => f[..3].parse::<u64>().ok()?,
        }
    } else {
        0
    };
    Some(mins * 60_000 + secs * 1_000 + frac_ms)
}

fn parse_enhanced_words(raw: &str, line_start_ms: u64) -> (String, Vec<LyricWord>) {
    if !raw.contains('<') {
        return (raw.to_string(), Vec::new());
    }
    let mut words = Vec::new();
    let mut clean_parts = Vec::new();
    let mut cur_ms = line_start_ms;
    let mut rest = raw;

    while let Some(open) = rest.find('<') {
        let before = rest[..open].trim();
        if !before.is_empty() {
            for w in before.split_whitespace() {
                clean_parts.push(w.to_string());
                words.push(LyricWord {
                    time_ms: cur_ms,
                    text: w.to_string(),
                });
            }
        }
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('>') {
            if let Some(ts) = parse_timestamp_ms(&after_open[..close]) {
                cur_ms = ts;
                rest = &after_open[close + 1..];
                continue;
            }
        }
        clean_parts.push(rest[open..].to_string());
        rest = "";
        break;
    }

    let tail = rest.trim();
    if !tail.is_empty() {
        for w in tail.split_whitespace() {
            clean_parts.push(w.to_string());
            words.push(LyricWord {
                time_ms: cur_ms,
                text: w.to_string(),
            });
        }
    }

    if words.is_empty() {
        (raw.to_string(), Vec::new())
    } else {
        (clean_parts.join(" "), words)
    }
}

fn value_to_candidate(v: &Value, source: &str) -> Option<LyricsCandidate> {
    let track_name = v.get("trackName").and_then(|x| x.as_str())?.trim().to_string();
    let artist_name = v.get("artistName").and_then(|x| x.as_str())?.trim().to_string();
    let album_name = v
        .get("albumName")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let duration_sec = v
        .get("duration")
        .and_then(|x| x.as_f64())
        .filter(|&d| d > 0.0)
        .map(|d| d.round() as u64);
    let instrumental = v
        .get("instrumental")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let synced_lyrics = v
        .get("syncedLyrics")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty());
    let plain_lyrics = v
        .get("plainLyrics")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty());
    Some(LyricsCandidate {
        track_name,
        artist_name,
        album_name,
        duration_sec,
        synced: synced_lyrics.is_some(),
        instrumental,
        synced_lyrics,
        plain_lyrics,
        source: source.to_string(),
    })
}

fn candidate_to_response(cand: &LyricsCandidate) -> LyricsResponse {
    let (lines, lrc_offset_tag_ms) = cand
        .synced_lyrics
        .as_deref()
        .map(parse_lrc_with_offset)
        .unwrap_or_default();
    LyricsResponse {
        track_name: cand.track_name.clone(),
        artist_name: cand.artist_name.clone(),
        synced: !lines.is_empty(),
        instrumental: cand.instrumental,
        lines,
        plain_lyrics: cand.plain_lyrics.clone(),
        source: cand.source.clone(),
        lrc_offset_tag_ms,
        duration_sec: cand.duration_sec,
    }
}

pub async fn fetch_lyrics(
    artist: &str,
    track: &str,
    album: Option<&str>,
    duration_ms: Option<u64>,
) -> Result<LyricsResponse, String> {
    let clean_artist = artist.trim();
    let clean_track = track.trim();
    if clean_track.is_empty() {
        return Err("No hay canción reproduciéndose.".to_string());
    }
    let req_dur_sec = duration_ms.filter(|&d| d > 0).map(|d| (d + 500) / 1000);

    // 1. User-pinned manual lyrics always take priority
    let man_path = manual_cache_path(clean_artist, clean_track);
    if let Ok(raw) = fs::read_to_string(&man_path) {
        if let Ok(res) = serde_json::from_str::<LyricsResponse>(&raw) {
            return Ok(res);
        }
    }

    // 2. lyrics_cache_v3 (18h TTL for empty/not_found, permanent for verified matches)
    let v2_path = cache_v2_path(clean_artist, clean_track);
    if let Ok(raw) = fs::read_to_string(&v2_path) {
        if let Ok(cached) = serde_json::from_str::<CachedLyricsV2>(&raw) {
            if cached.version == 3 {
                let has_content = cached.response.synced
                    || cached.response.plain_lyrics.is_some()
                    || cached.response.instrumental;
                let age = now_epoch_sec().saturating_sub(cached.saved_at_sec);
                if has_content || age < 18 * 3600 {
                    return Ok(cached.response);
                }
            }
        }
    }

    let blocked: Vec<(String, String)> = fs::read_to_string(blocked_cache_path(clean_artist, clean_track))
        .ok()
        .and_then(|r| serde_json::from_str::<BlockedLyricsList>(&r).ok())
        .map(|b| b.blocked)
        .unwrap_or_default();

    let client = crate::free_stream::shared_http_client();
    let primary_artist = split_artists(clean_artist)
        .into_iter()
        .next()
        .unwrap_or_else(|| clean_artist.to_string());
    let clean_t_nodelims = strip_metadata_tags(clean_track);
    let clean_t_nosigns = norm_clean(&clean_t_nodelims);

    let mut verified_candidates: Vec<(i32, LyricsCandidate)> = Vec::new();
    let mut had_network_error = false;

    // Helper to query LRCLIB /api/get
    for (a_try, t_try) in [
        (clean_artist.to_string(), clean_track.to_string()),
        (primary_artist.clone(), clean_t_nodelims.clone()),
        (primary_artist.clone(), clean_t_nosigns.clone()),
    ] {
        if a_try.is_empty() || t_try.is_empty() {
            continue;
        }
        let mut url = format!(
            "https://lrclib.net/api/get?artist_name={}&track_name={}",
            urlencoding::encode(&a_try),
            urlencoding::encode(&t_try)
        );
        if let Some(alb) = album.filter(|a| !a.trim().is_empty()) {
            url.push_str(&format!("&album_name={}", urlencoding::encode(alb.trim())));
        }
        if let Some(dur) = req_dur_sec {
            url.push_str(&format!("&duration={}", dur));
        }
        match client.get(&url).timeout(Duration::from_millis(3200)).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(cand) = value_to_candidate(&val, "lrclib") {
                        if let Ok(sc) = verify_candidate(clean_artist, clean_track, req_dur_sec, &cand, &blocked) {
                            verified_candidates.push((sc + 20, cand));
                            break;
                        }
                    }
                }
            }
            Err(_) => had_network_error = true,
            _ => {}
        }
    }

    // 3. Fuzzy / Artist-scan cascade on LRCLIB /api/search (handles concatenated titles like QUEVASHACERHOY?)
    if verified_candidates.is_empty() {
        let search_urls = [
            format!(
                "https://lrclib.net/api/search?artist_name={}&track_name={}",
                urlencoding::encode(&primary_artist),
                urlencoding::encode(&clean_t_nosigns)
            ),
            format!(
                "https://lrclib.net/api/search?q={}",
                urlencoding::encode(&format!("{} {}", primary_artist, clean_t_nosigns))
            ),
            // Artist-only scan for concatenated titles (QUEVASHACERHOY? -> "Qué Vas Hacer Hoy")
            format!(
                "https://lrclib.net/api/search?artist_name={}",
                urlencoding::encode(&primary_artist)
            ),
        ];

        for s_url in search_urls {
            match client.get(&s_url).timeout(Duration::from_millis(3400)).send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(arr) = resp.json::<Vec<Value>>().await {
                        for item in arr {
                            if let Some(cand) = value_to_candidate(&item, "lrclib") {
                                if let Ok(sc) = verify_candidate(
                                    clean_artist,
                                    clean_track,
                                    req_dur_sec,
                                    &cand,
                                    &blocked,
                                ) {
                                    verified_candidates.push((sc, cand));
                                }
                            }
                        }
                        if !verified_candidates.is_empty() {
                            break;
                        }
                    }
                }
                Err(_) => had_network_error = true,
                _ => {}
            }
        }
    }

    // 4. Plain-lyrics fallback (lyrics.ovh) gated strictly by artist+title
    if verified_candidates.is_empty() && !primary_artist.is_empty() && !clean_t_nosigns.is_empty() {
        let ovh_url = format!(
            "https://api.lyrics.ovh/v1/{}/{}",
            urlencoding::encode(&primary_artist),
            urlencoding::encode(&clean_t_nodelims)
        );
        if let Ok(resp) = client.get(&ovh_url).timeout(Duration::from_millis(3000)).send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(txt) = val.get("lyrics").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                        let cand = LyricsCandidate {
                            track_name: clean_t_nodelims.clone(),
                            artist_name: primary_artist.clone(),
                            album_name: String::new(),
                            duration_sec: None,
                            synced: false,
                            instrumental: false,
                            synced_lyrics: None,
                            plain_lyrics: Some(txt.trim().to_string()),
                            source: "lyrics.ovh".to_string(),
                        };
                        if let Ok(sc) = verify_candidate(clean_artist, clean_track, req_dur_sec, &cand, &blocked) {
                            verified_candidates.push((sc, cand));
                        }
                    }
                }
            }
        }
    }

    verified_candidates.sort_by(|a, b| b.0.cmp(&a.0));
    let best = verified_candidates.into_iter().next();

    let result = match best {
        Some((best_score, cand)) => {
            let mut resp = candidate_to_response(&cand);
            if !resp.synced && resp.plain_lyrics.is_some() {
                resp.source = "plain".to_string();
            }
            eprintln!(
                "[LYRICS_DEBUG] rawTitle='{}' rawArtist='{}' bestScore={} outcome={} source={}",
                clean_track,
                clean_artist,
                best_score,
                if resp.instrumental {
                    "instrumental"
                } else if resp.synced {
                    "synced"
                } else {
                    "plain"
                },
                resp.source
            );
            resp
        }
        None => {
            eprintln!(
                "[LYRICS_DEBUG] rawTitle='{}' rawArtist='{}' outcome=not_found (netErr={})",
                clean_track, clean_artist, had_network_error
            );
            LyricsResponse {
                track_name: clean_track.to_string(),
                artist_name: clean_artist.to_string(),
                synced: false,
                instrumental: false,
                lines: Vec::new(),
                plain_lyrics: None,
                source: "none".to_string(),
                lrc_offset_tag_ms: 0,
                duration_sec: None,
            }
        }
    };

    // Never cache network/timeout failures permanently
    let has_content = result.synced || result.plain_lyrics.is_some() || result.instrumental;
    if has_content || !had_network_error {
        let entry = CachedLyricsV2 {
            version: 3,
            saved_at_sec: now_epoch_sec(),
            matched_artist: result.artist_name.clone(),
            matched_title: result.track_name.clone(),
            matched_duration_sec: req_dur_sec,
            response: result.clone(),
        };
        if let Ok(json) = serde_json::to_string(&entry) {
            let _ = fs::write(&v2_path, json);
        }
    }

    Ok(result)
}

pub async fn search_lyrics_candidates(query: &str) -> Result<Vec<LyricsCandidate>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("https://lrclib.net/api/search?q={}", urlencoding::encode(q));
    let resp = crate::free_stream::shared_http_client()
        .get(&url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let arr: Vec<Value> = resp.json().await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for v in arr.into_iter().take(15) {
        if let Some(c) = value_to_candidate(&v, "lrclib") {
            if c.synced_lyrics.is_some() || c.plain_lyrics.is_some() || c.instrumental {
                out.push(c);
            }
        }
    }
    Ok(out)
}

pub fn save_manual_lyrics(artist: &str, track: &str, cand: LyricsCandidate) -> Result<LyricsResponse, String> {
    let mut resp = candidate_to_response(&cand);
    resp.source = "manual".to_string();
    let path = manual_cache_path(artist, track);
    if let Ok(json) = serde_json::to_string(&resp) {
        let _ = fs::write(&path, json);
    }
    Ok(resp)
}

pub fn block_lyrics_and_clear_cache(
    artist: &str,
    track: &str,
    bad_artist: Option<&str>,
    bad_title: Option<&str>,
) -> Result<(), String> {
    let _ = fs::remove_file(manual_cache_path(artist, track));
    let _ = fs::remove_file(cache_v2_path(artist, track));
    if let (Some(ba), Some(bt)) = (bad_artist, bad_title) {
        let b_path = blocked_cache_path(artist, track);
        let mut list = fs::read_to_string(&b_path)
            .ok()
            .and_then(|r| serde_json::from_str::<BlockedLyricsList>(&r).ok())
            .unwrap_or_default();
        list.blocked.push((ba.to_string(), bt.to_string()));
        if let Ok(json) = serde_json::to_string(&list) {
            let _ = fs::write(&b_path, json);
        }
    }
    Ok(())
}

static TRANSLATION_RAM_CACHE: std::sync::OnceLock<dashmap::DashMap<String, Vec<String>>> =
    std::sync::OnceLock::new();

pub async fn translate_lyrics_lines(
    artist: &str,
    track: &str,
    lines: Vec<String>,
    preferred_lang: &str,
) -> Result<Vec<String>, String> {
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    let ram = TRANSLATION_RAM_CACHE.get_or_init(dashmap::DashMap::new);

    let sample = lines
        .iter()
        .take(14)
        .map(|s| s.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let es_hits = [" que ", " para ", " como ", " pero ", " contigo", " quiero", "ñ", " noche"]
        .iter()
        .filter(|m| sample.contains(**m))
        .count();
    let en_hits = [" the ", " you ", " and ", " with ", " don't", " night", " love "]
        .iter()
        .filter(|m| sample.contains(**m))
        .count();
    let target_lang = if preferred_lang.trim().is_empty() || preferred_lang == "auto" {
        if es_hits >= 2 && es_hits > en_hits {
            "en"
        } else {
            "es"
        }
    } else if preferred_lang == "es" && es_hits >= 3 && es_hits > en_hits {
        "en"
    } else {
        preferred_lang.trim()
    };

    let mut hasher = Sha256::new();
    hasher.update(artist.trim().to_lowercase().as_bytes());
    hasher.update(b"::");
    hasher.update(track.trim().to_lowercase().as_bytes());
    hasher.update(b"::");
    hasher.update(target_lang.as_bytes());
    hasher.update(format!("::{}", lines.len()).as_bytes());
    let key = format!("{:x}", hasher.finalize());

    if let Some(hit) = ram.get(&key) {
        return Ok(hit.value().clone());
    }

    let disk_path = config::lyrics_cache_dir().join(format!("tr_{}_{}.json", &key[..20], target_lang));
    if let Ok(raw) = fs::read_to_string(&disk_path) {
        if let Ok(cached) = serde_json::from_str::<Vec<String>>(&raw) {
            if cached.len() == lines.len() {
                ram.insert(key, cached.clone());
                return Ok(cached);
            }
        }
    }

    let joined = lines
        .iter()
        .map(|l| {
            let t = l.trim();
            if t.is_empty() { "♪" } else { t }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let url = format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={}&dt=t&q={}",
        urlencoding::encode(target_lang),
        urlencoding::encode(&joined)
    );

    let resp = crate::free_stream::shared_http_client()
        .get(&url)
        .timeout(std::time::Duration::from_secs(7))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("Servicio de traducción devolvió {}", resp.status()));
    }

    let val: Value = resp.json().await.map_err(|e| e.to_string())?;
    let mut full_translated = String::new();
    if let Some(arr) = val.get(0).and_then(|v| v.as_array()) {
        for seg in arr {
            if let Some(piece) = seg.get(0).and_then(|v| v.as_str()) {
                full_translated.push_str(piece);
            }
        }
    }

    let mut out: Vec<String> = full_translated
        .split('\n')
        .map(|s| {
            let t = s.trim();
            if t == "♪" {
                String::new()
            } else {
                t.to_string()
            }
        })
        .collect();

    out.truncate(lines.len());
    while out.len() < lines.len() {
        let idx = out.len();
        out.push(lines[idx].clone());
    }

    if ram.len() > 120 {
        ram.clear();
    }
    ram.insert(key, out.clone());
    if let Ok(json) = serde_json::to_string(&out) {
        let _ = tokio::fs::write(disk_path, json).await;
    }

    Ok(out)
}
