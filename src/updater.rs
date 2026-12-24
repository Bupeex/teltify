use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const GITHUB_REPO: &str = "Nazaretalamo/teltify";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseNotesEntry {
    pub version: String,
    pub title: String,
    pub published_at: String,
    pub body_markdown: String,
}

#[derive(Clone, Debug)]
pub struct AvailableUpdate {
    pub version: String,
    pub title: String,
    pub published_at: String,
    pub body_markdown: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub expected_sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub enum UpdateCheckResult {
    UpToDate(ReleaseNotesEntry),
    Available(AvailableUpdate),
    NotModified,
    Error(String),
}

pub fn normalize_version(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
    let mut parts = core.split('.').filter(|s| !s.is_empty());
    let maj = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let min = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let pat = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    format!("{}.{}.{}", maj, min, pat)
}

pub fn parse_semver(raw: &str) -> (u64, u64, u64) {
    let norm = normalize_version(raw);
    let mut parts = norm.split('.');
    let maj = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let min = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let pat = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    (maj, min, pat)
}

pub fn is_newer_version(remote: &str, current: &str) -> bool {
    parse_semver(remote) > parse_semver(current)
}

pub fn updates_cache_dir() -> PathBuf {
    let dir = dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Teltify")
        .join("updates");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn patch_notes_cache_path_in(base_dir: &Path, version: &str) -> PathBuf {
    let norm = normalize_version(version);
    base_dir.join(format!("patch_notes_cache_v2_{}.json", norm))
}

pub fn save_patch_notes_cache(entry: &ReleaseNotesEntry) {
    save_patch_notes_cache_in(&updates_cache_dir(), entry);
}

fn save_patch_notes_cache_in(base_dir: &Path, entry: &ReleaseNotesEntry) {
    let _ = std::fs::create_dir_all(base_dir);
    let path = patch_notes_cache_path_in(base_dir, &entry.version);
    if let Ok(json) = serde_json::to_string_pretty(entry) {
        let _ = std::fs::write(path, json);
    }
}

pub fn load_patch_notes_cache(version: &str) -> Option<ReleaseNotesEntry> {
    load_patch_notes_cache_in(&updates_cache_dir(), version)
}

fn load_patch_notes_cache_in(base_dir: &Path, version: &str) -> Option<ReleaseNotesEntry> {
    let norm = normalize_version(version);
    let path = patch_notes_cache_path_in(base_dir, &norm);
    let raw = std::fs::read_to_string(path).ok()?;
    let entry: ReleaseNotesEntry = serde_json::from_str(&raw).ok()?;
    if normalize_version(&entry.version) == norm {
        Some(entry)
    } else {
        None
    }
}

fn etag_path() -> PathBuf {
    updates_cache_dir().join("latest_etag.txt")
}

fn github_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent(format!("Teltify/{}", CURRENT_VERSION))
        .build()
        .map_err(|e| e.to_string())
}

fn extract_sha256_from_text(txt: &str) -> Option<String> {
    for token in txt.split(|c: char| !c.is_ascii_hexdigit()) {
        if token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(token.to_ascii_lowercase());
        }
    }
    None
}

async fn resolve_asset_sha256(
    client: &reqwest::Client,
    assets: &[serde_json::Value],
    asset_name: &str,
    body_md: &str,
) -> Option<String> {
    let sha_name = format!("{}.sha256", asset_name);
    if let Some(sha_url) = assets.iter().find_map(|a| {
        let n = a.get("name").and_then(|v| v.as_str())?;
        if n.eq_ignore_ascii_case(&sha_name) || n.to_ascii_lowercase().ends_with(".sha256") {
            a.get("browser_download_url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        } else {
            None
        }
    }) {
        if let Ok(r) = client.get(&sha_url).send().await {
            if r.status().is_success() {
                if let Ok(txt) = r.text().await {
                    if let Some(h) = extract_sha256_from_text(&txt) {
                        return Some(h);
                    }
                }
            }
        }
    }
    extract_sha256_from_text(body_md)
}

fn pick_windows_asset(assets: &[serde_json::Value]) -> Option<(String, String, u64)> {
    let mut best: Option<(i32, String, String, u64)> = None;
    for a in assets {
        let Some(name) = a.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(url) = a.get("browser_download_url").and_then(|v| v.as_str()) else {
            continue;
        };
        let size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let low = name.to_ascii_lowercase();
        if low.ends_with(".sha256") || low.ends_with(".sig") || low.ends_with(".json") {
            continue;
        }
        let score = if low == "teltify-rust.exe" {
            100
        } else if low.ends_with(".exe") {
            80
        } else if low.ends_with(".msi") {
            70
        } else if low.ends_with(".zip") && (low.contains("win") || low.contains("teltify")) {
            50
        } else {
            0
        };
        if score > 0 && best.as_ref().map(|b| score > b.0).unwrap_or(true) {
            best = Some((score, name.to_string(), url.to_string(), size));
        }
    }
    best.map(|(_, n, u, s)| (n, u, s))
}

pub async fn check_latest_release(current_version: &str, use_etag: bool) -> UpdateCheckResult {
    let client = match github_client() {
        Ok(c) => c,
        Err(e) => return UpdateCheckResult::Error(format!("Error HTTP: {}", e)),
    };
    let url = format!("https://api.github.com/repos/{}/releases/latest", GITHUB_REPO);
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    let mut etag_sent = String::new();
    if use_etag {
        if let Ok(raw_etag) = std::fs::read_to_string(etag_path()) {
            if let Some((ver, tag_val)) = raw_etag.trim().split_once('|') {
                if normalize_version(ver) == normalize_version(current_version) && !tag_val.is_empty() {
                    etag_sent = tag_val.to_string();
                    req = req.header("If-None-Match", tag_val);
                }
            }
        }
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            crate::native_audio::log_audio(&format!(
                "[UPDATER_DEBUG] repo_configured={} current_version={} api_url={} etag_sent='{}' http_status=ERR response_err='{}'",
                GITHUB_REPO, current_version, url, etag_sent, e
            ));
            return UpdateCheckResult::Error(format!("Sin conexión al comprobar actualizaciones: {}", e));
        }
    };

    let status_code = resp.status().as_u16();
    let rate_rem = resp
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();

    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        crate::native_audio::log_audio(&format!(
            "[UPDATER_DEBUG] repo_configured={} current_version={} api_url={} etag_sent='{}' http_status=304 rate_limit_remaining={}",
            GITHUB_REPO, current_version, url, etag_sent, rate_rem
        ));
        return UpdateCheckResult::NotModified;
    }
    if resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        crate::native_audio::log_audio(&format!(
            "[UPDATER_DEBUG] repo_configured={} current_version={} api_url={} etag_sent='{}' http_status={} rate_limit_remaining={} response_err='rate_limited_fallback_web'",
            GITHUB_REPO, current_version, url, etag_sent, status_code, rate_rem
        ));
        if let Some(web_res) = check_latest_via_web_redirect(&client, current_version).await {
            return web_res;
        }
        return UpdateCheckResult::Error(
            "Límite temporal de GitHub alcanzado; reintenta más tarde".to_string(),
        );
    }
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        crate::native_audio::log_audio(&format!(
            "[UPDATER_DEBUG] repo_configured={} current_version={} api_url={} etag_sent='{}' http_status=404 rate_limit_remaining={} response_err='not_found_or_private'",
            GITHUB_REPO, current_version, url, etag_sent, rate_rem
        ));
        return UpdateCheckResult::Error(format!(
            "No se encontró ninguna Release publicada en {} (o el repo es privado)",
            GITHUB_REPO
        ));
    }
    if !resp.status().is_success() {
        crate::native_audio::log_audio(&format!(
            "[UPDATER_DEBUG] repo_configured={} current_version={} api_url={} etag_sent='{}' http_status={} rate_limit_remaining={}",
            GITHUB_REPO, current_version, url, etag_sent, status_code, rate_rem
        ));
        return UpdateCheckResult::Error(format!("GitHub devolvió HTTP {}", resp.status()));
    }

    if let Some(etag) = resp.headers().get("etag").and_then(|v| v.to_str().ok()) {
        let _ = std::fs::write(
            etag_path(),
            format!("{}|{}", normalize_version(current_version), etag),
        );
    }

    let json: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => return UpdateCheckResult::Error(format!("Respuesta inválida de GitHub: {}", e)),
    };

    let tag = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or(current_version);
    let norm_ver = normalize_version(tag);
    let title = json
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(tag)
        .to_string();
    let published_at = json
        .get("published_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let body_markdown = json
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let notes_entry = ReleaseNotesEntry {
        version: norm_ver.clone(),
        title: title.clone(),
        published_at: published_at.clone(),
        body_markdown: body_markdown.clone(),
    };
    save_patch_notes_cache(&notes_entry);

    let is_draft = json.get("draft").and_then(|v| v.as_bool()).unwrap_or(false);
    let is_prerelease = json.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false);
    let assets_arr = json
        .get("assets")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let assets_names: Vec<&str> = assets_arr
        .iter()
        .filter_map(|a| a.get("name").and_then(|v| v.as_str()))
        .collect();
    let matched_win = pick_windows_asset(assets_arr);
    let is_newer = is_newer_version(&norm_ver, current_version);
    crate::native_audio::log_audio(&format!(
        "[UPDATER_DEBUG] repo_configured={} current_version={} api_url={} etag_sent='{}' http_status={} rate_limit_remaining={} raw_tag_name='{}' is_draft={} is_prerelease={} assets_names={:?} matched_windows_asset='{}' remote_version_norm={} compare_result={}",
        GITHUB_REPO,
        current_version,
        url,
        etag_sent,
        status_code,
        rate_rem,
        tag,
        is_draft,
        is_prerelease,
        assets_names,
        matched_win.as_ref().map(|m| m.0.as_str()).unwrap_or("none"),
        norm_ver,
        if is_newer { "newer_available" } else { "up_to_date" }
    ));

    if is_newer {
        let Some((asset_name, asset_url, asset_size)) = matched_win else {
            return UpdateCheckResult::Error(format!(
                "Nueva versión v{} disponible, pero no contiene instalador/binario para Windows.",
                norm_ver
            ));
        };
        let expected_sha256 =
            resolve_asset_sha256(&client, assets_arr, &asset_name, &body_markdown).await;
        UpdateCheckResult::Available(AvailableUpdate {
            version: norm_ver,
            title,
            published_at,
            body_markdown,
            asset_name,
            asset_url,
            asset_size,
            expected_sha256,
        })
    } else {
        UpdateCheckResult::UpToDate(notes_entry)
    }
}

async fn check_latest_via_web_redirect(
    client: &reqwest::Client,
    current_version: &str,
) -> Option<UpdateCheckResult> {
    let web_url = format!("https://github.com/{}/releases/latest", GITHUB_REPO);
    let resp = client.get(&web_url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let final_path = resp.url().path().to_string();
    let raw_tag = final_path.rsplit('/').next()?.trim().to_string();
    if raw_tag.is_empty() || raw_tag.eq_ignore_ascii_case("latest") || raw_tag.eq_ignore_ascii_case("releases") {
        return None;
    }
    let norm_ver = normalize_version(&raw_tag);
    let is_newer = is_newer_version(&norm_ver, current_version);
    crate::native_audio::log_audio(&format!(
        "[UPDATER_DEBUG] web_fallback_ok raw_tag='{}' remote_version_norm={} current_version={} compare_result={}",
        raw_tag, norm_ver, current_version, is_newer
    ));
    let notes_entry = ReleaseNotesEntry {
        version: norm_ver.clone(),
        title: format!("Teltify v{}", norm_ver),
        published_at: String::new(),
        body_markdown: format!("Nueva versión v{} disponible en GitHub Releases.", norm_ver),
    };
    save_patch_notes_cache(&notes_entry);
    if is_newer {
        let dl_url = format!(
            "https://github.com/{}/releases/download/{}/Teltify-Rust.exe",
            GITHUB_REPO, raw_tag
        );
        let sha_url = format!("{}.sha256", dl_url);
        let mut expected_sha256 = None;
        if let Ok(sr) = client.get(&sha_url).send().await {
            if sr.status().is_success() {
                if let Ok(txt) = sr.text().await {
                    if let Some(h) = txt.split_whitespace().next().map(|s| s.trim().to_ascii_lowercase()) {
                        if h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()) {
                            expected_sha256 = Some(h);
                        }
                    }
                }
            }
        }
        Some(UpdateCheckResult::Available(AvailableUpdate {
            version: norm_ver,
            title: notes_entry.title,
            body_markdown: notes_entry.body_markdown,
            published_at: notes_entry.published_at,
            asset_name: "Teltify-Rust.exe".to_string(),
            asset_url: dl_url,
            asset_size: 0,
            expected_sha256,
        }))
    } else {
        Some(UpdateCheckResult::UpToDate(notes_entry))
    }
}

pub async fn fetch_release_notes_for_version(version: &str) -> Result<ReleaseNotesEntry, String> {
    let norm = normalize_version(version);
    let client = github_client()?;
    let tag_url = format!(
        "https://api.github.com/repos/{}/releases/tags/v{}",
        GITHUB_REPO, norm
    );
    if let Ok(resp) = client
        .get(&tag_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                let entry = ReleaseNotesEntry {
                    version: norm.clone(),
                    title: v
                        .get("name")
                        .and_then(|s| s.as_str())
                        .unwrap_or(&norm)
                        .to_string(),
                    published_at: v
                        .get("published_at")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string(),
                    body_markdown: v
                        .get("body")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                };
                save_patch_notes_cache(&entry);
                return Ok(entry);
            }
        }
    }

    if let Some(cached) = load_patch_notes_cache(&norm) {
        return Ok(cached);
    }
    Err(format!("No hay notas disponibles para la versión {}", norm))
}

pub async fn fetch_previous_releases() -> Result<Vec<ReleaseNotesEntry>, String> {
    let client = github_client()?;
    let url = format!(
        "https://api.github.com/repos/{}/releases?per_page=10",
        GITHUB_REPO
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Sin conexión: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub devolvió HTTP {}", resp.status()));
    }
    let arr: Vec<serde_json::Value> = resp.json().await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for v in arr {
        let tag = v.get("tag_name").and_then(|s| s.as_str()).unwrap_or("");
        let norm = normalize_version(tag);
        let entry = ReleaseNotesEntry {
            version: norm,
            title: v
                .get("name")
                .and_then(|s| s.as_str())
                .unwrap_or(tag)
                .to_string(),
            published_at: v
                .get("published_at")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            body_markdown: v
                .get("body")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
        };
        save_patch_notes_cache(&entry);
        out.push(entry);
    }
    Ok(out)
}

pub async fn download_and_verify_update(
    update: AvailableUpdate,
    progress: Arc<(AtomicU64, AtomicU64)>,
) -> Result<PathBuf, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(180))
        .user_agent(format!("Teltify/{}", CURRENT_VERSION))
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .get(&update.asset_url)
        .send()
        .await
        .map_err(|e| format!("Error al descargar: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("Error HTTP {} al descargar", resp.status()));
    }
    let total = resp.content_length().unwrap_or(update.asset_size);
    progress.0.store(0, Ordering::Relaxed);
    progress.1.store(total, Ordering::Relaxed);

    let dest = updates_cache_dir().join(&update.asset_name);
    let tmp = updates_cache_dir().join(format!("{}.part", update.asset_name));
    let mut file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;

    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let b = chunk.map_err(|e| format!("Descarga interrumpida: {}", e))?;
        use std::io::Write;
        file.write_all(&b).map_err(|e| e.to_string())?;
        hasher.update(&b);
        downloaded += b.len() as u64;
        progress.0.store(downloaded, Ordering::Relaxed);
    }
    drop(file);

    if let Some(ref expected) = update.expected_sha256 {
        let actual = format!("{:x}", hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = std::fs::remove_file(&tmp);
            return Err("Error de integridad SHA-256: el archivo descargado no coincide.".to_string());
        }
    }

    let _ = std::fs::remove_file(&dest);
    std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    crate::native_audio::log_audio(&format!(
        "[UPDATER_DEBUG] download_progress_or_err=ok downloaded_bytes={} dest='{}'",
        downloaded,
        dest.display()
    ));
    Ok(dest)
}

pub fn launch_windows_self_replace(downloaded_path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let cur_exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let low = downloaded_path.to_string_lossy().to_ascii_lowercase();
        if low.ends_with(".exe") {
            let installed = dirs::data_local_dir()
                .map(|d| d.join("Teltify").join("Teltify.exe"))
                .unwrap_or_else(|| cur_exe.clone());
            let bat_path = updates_cache_dir().join("apply_update.cmd");
            let script = format!(
                "@echo off\r\n\
                 ping 127.0.0.1 -n 3 >nul\r\n\
                 for /L %%i in (1,1,10) do (\r\n\
                   copy /Y \"{src}\" \"{cur}\" >nul 2>&1 && goto :copied_cur\r\n\
                   ping 127.0.0.1 -n 2 >nul\r\n\
                 )\r\n\
                 :copied_cur\r\n\
                 if /I not \"{cur}\"==\"{inst}\" copy /Y \"{src}\" \"{inst}\" >nul 2>&1\r\n\
                 del /Q \"{src}\" >nul 2>&1\r\n\
                 start \"\" \"{cur}\"\r\n\
                 del /Q \"%~f0\" >nul 2>&1\r\n",
                src = downloaded_path.display(),
                cur = cur_exe.display(),
                inst = installed.display(),
            );
            std::fs::write(&bat_path, script).map_err(|e| e.to_string())?;
            let spawn_res = std::process::Command::new("cmd.exe")
                .args(["/C", &bat_path.to_string_lossy()])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            crate::native_audio::log_audio(&format!(
                "[UPDATER_DEBUG] install_strategy=cmd_self_replace install_launched_ok={}",
                spawn_res.is_ok()
            ));
            spawn_res.map_err(|e| e.to_string())?;
            return Ok(());
        } else {
            std::process::Command::new("explorer.exe")
                .arg(downloaded_path)
                .spawn()
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = downloaded_path;
        Err("Auto-reemplazo solo disponible en Windows.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_and_normalization() {
        assert_eq!(normalize_version("v1.2.0"), "1.2.0");
        assert_eq!(normalize_version("1.2.0"), "1.2.0");
        assert!(is_newer_version("v0.10.0", "v0.9.9"));
        assert!(!is_newer_version("v1.2.0", "1.2.0"));
        assert!(!is_newer_version("v1.0.0", "1.0.1"));
        assert!(is_newer_version("v1.0.1", "1.0.0"));
        assert!(is_newer_version("v1.0.10", "v1.0.1"));
        assert!(!is_newer_version("v1.0.1", "v1.0.10"));
        assert!(is_newer_version("1.0.3", "1.0.2"));
        assert!(is_newer_version("v1.0.10", "1.0.3"));
        assert!(!is_newer_version("1.0.2", "1.0.3"));
    }

    #[test]
    fn patch_notes_cache_strict_version_isolation() {
        let dir = std::env::temp_dir().join("teltify_patch_notes_test");
        let _ = std::fs::remove_dir_all(&dir);
        let e1 = ReleaseNotesEntry {
            version: "1.0.0".to_string(),
            title: "Teltify 1.0.0".to_string(),
            published_at: "2026-12-20T00:00:00Z".to_string(),
            body_markdown: "## Novedades\n- Motor WASAPI".to_string(),
        };
        save_patch_notes_cache_in(&dir, &e1);
        assert_eq!(load_patch_notes_cache_in(&dir, "v1.0.0"), Some(e1));
        assert_eq!(load_patch_notes_cache_in(&dir, "2.0.0"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
