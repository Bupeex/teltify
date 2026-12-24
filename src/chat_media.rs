use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GifItem {
    pub id: String,
    pub title: String,
    pub preview_url: String,
    pub full_url: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

#[derive(Clone, Debug)]
pub struct StagedAttachment {
    pub kind: String, // "image" | "gif" | "file"
    pub filename: String,
    pub mime: String,
    pub size_bytes: u64,
    pub local_path: PathBuf,
}

pub fn chat_media_dir() -> PathBuf {
    let dir = dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Teltify")
        .join("chat_media");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}

pub fn detect_mime_from_bytes(bytes: &[u8], ext: &str) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        if ext == "m4a" { "audio/mp4" } else { "video/mp4" }
    } else if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        "video/webm"
    } else if bytes.starts_with(b"ID3") || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0) {
        "audio/mpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        "audio/wav"
    } else if bytes.starts_with(b"OggS") {
        "audio/ogg"
    } else if ext == "txt" || ext == "md" || ext == "csv" || ext == "json" {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}

pub fn validate_and_stage_attachment(src_path: &Path) -> Result<StagedAttachment, String> {
    let filename = src_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("archivo")
        .to_string();
    let ext = src_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    const BLOCKED_EXTS: &[&str] = &["exe", "bat", "cmd", "ps1", "scr", "vbs", "js", "msi", "com", "hta"];
    if BLOCKED_EXTS.contains(&ext.as_str()) {
        return Err(format!("Por seguridad, no se permiten archivos .{}.", ext));
    }

    let meta = std::fs::metadata(src_path).map_err(|e| format!("No se pudo leer el archivo: {}", e))?;
    let size_bytes = meta.len();
    let bytes = std::fs::read(src_path).map_err(|e| format!("Error leyendo archivo: {}", e))?;
    let mime = detect_mime_from_bytes(&bytes, &ext).to_string();

    let kind = if mime == "image/gif" {
        if size_bytes > 25 * 1024 * 1024 {
            return Err("El GIF supera el límite de 25 MB.".to_string());
        }
        "gif".to_string()
    } else if mime.starts_with("image/") {
        if size_bytes > 10 * 1024 * 1024 {
            return Err("La imagen supera el límite de 10 MB.".to_string());
        }
        "image".to_string()
    } else {
        if size_bytes > 25 * 1024 * 1024 {
            return Err("El archivo supera el límite de 25 MB.".to_string());
        }
        "file".to_string()
    };

    let safe_name: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dst = chat_media_dir().join(format!("{}_{}", ts, safe_name));
    std::fs::write(&dst, &bytes).map_err(|e| format!("Error guardando adjunto: {}", e))?;

    Ok(StagedAttachment {
        kind,
        filename,
        mime,
        size_bytes,
        local_path: dst,
    })
}

fn load_gif_env(key: &str) -> Option<String> {
    if let Ok(v) = std::env::var(key) {
        let t = v.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(".env"));
        }
    }
    candidates.push(PathBuf::from(".env"));
    if let Some(data) = dirs::data_local_dir() {
        candidates.push(data.join("Teltify").join(".env"));
    }
    for p in candidates {
        if let Ok(raw) = std::fs::read_to_string(p) {
            for line in raw.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = l.split_once('=') {
                    if k.trim() == key {
                        let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                        if !val.is_empty() {
                            return Some(val);
                        }
                    }
                }
            }
        }
    }
    None
}

pub async fn fetch_gifs(query: &str) -> Result<Vec<GifItem>, String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    static GIF_CACHE: OnceLock<Mutex<HashMap<String, (Vec<GifItem>, Instant)>>> = OnceLock::new();
    let cache = GIF_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let q = query.trim();
    let cache_key = q.to_lowercase();
    if let Ok(guard) = cache.lock() {
        if let Some((items, ts)) = guard.get(&cache_key) {
            if ts.elapsed() < Duration::from_secs(900) && !items.is_empty() {
                return Ok(items.clone());
            }
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(7))
        .build()
        .map_err(|e| e.to_string())?;

    // 1. Proxy opcional en backend/Edge Function (/gifs/trending y /gifs/search?q=...)
    let proxy_base = load_gif_env("TELTIFY_GIF_PROXY_URL")
        .or_else(|| option_env!("TELTIFY_GIF_PROXY_URL").map(|s| s.to_string()))
        .filter(|s| !s.trim().is_empty());
    if let Some(base) = proxy_base {
        let base = base.trim_end_matches('/');
        let url = if q.is_empty() {
            format!("{}/gifs/trending", base)
        } else {
            format!("{}/gifs/search?q={}", base, urlencoding::encode(q))
        };
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(items) = resp.json::<Vec<GifItem>>().await {
                    if let Ok(mut guard) = cache.lock() {
                        guard.insert(cache_key, (items.clone(), Instant::now()));
                    }
                    return Ok(items);
                }
            }
        }
    }

    // 2. Fallback directo con .env o clave de compilación (GIPHY o Klipy; nunca Tenor)
    let api_key = load_gif_env("GIF_API_KEY")
        .or_else(|| option_env!("GIF_API_KEY").map(|s| s.to_string()))
        .filter(|s| !s.trim().is_empty());
    let provider = load_gif_env("GIF_PROVIDER")
        .or_else(|| option_env!("GIF_PROVIDER").map(|s| s.to_string()))
        .unwrap_or_else(|| "giphy".to_string())
        .trim()
        .to_ascii_lowercase();

    let Some(key) = api_key else {
        return Err("Sin clave de GIFs configurada (usa URL .gif o Subir .gif local).".to_string());
    };

    if provider == "klipy" {
        let url = if q.is_empty() {
            format!("https://api.klipy.com/api/v1/{}/gifs/trending?per_page=18", urlencoding::encode(&key))
        } else {
            format!(
                "https://api.klipy.com/api/v1/{}/gifs/search?q={}&per_page=18",
                urlencoding::encode(&key),
                urlencoding::encode(q)
            )
        };
        let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Klipy devolvió HTTP {}", resp.status()));
        }
        let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let arr = body
            .pointer("/data/data")
            .or_else(|| body.get("data"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let out: Vec<GifItem> = arr
            .into_iter()
            .filter_map(|g| {
                let id = g.get("id").map(|v| v.to_string()).unwrap_or_default();
                let title = g.get("title").and_then(|v| v.as_str()).unwrap_or("GIF").to_string();
                let preview = g.pointer("/file/sm/gif/url")
                    .or_else(|| g.pointer("/file/md/gif/url"))
                    .and_then(|v| v.as_str())?
                    .to_string();
                let full = g.pointer("/file/hd/gif/url")
                    .or_else(|| g.pointer("/file/md/gif/url"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&preview)
                    .to_string();
                Some(GifItem { id, title, preview_url: preview, full_url: full, width: 0, height: 0 })
            })
            .collect();
        if let Ok(mut guard) = cache.lock() {
            guard.insert(cache_key, (out.clone(), Instant::now()));
        }
        return Ok(out);
    }

    // Default: GIPHY API (never Tenor)
    let url = if q.is_empty() {
        format!("https://api.giphy.com/v1/gifs/trending?api_key={}&limit=18&rating=pg-13", urlencoding::encode(&key))
    } else {
        format!(
            "https://api.giphy.com/v1/gifs/search?api_key={}&q={}&limit=18&rating=pg-13",
            urlencoding::encode(&key),
            urlencoding::encode(q)
        )
    };
    let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("GIPHY devolvió HTTP {}", resp.status()));
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let arr = body
        .get("data")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let out: Vec<GifItem> = arr
        .into_iter()
        .filter_map(|g| {
            let id = g.get("id").and_then(|v| v.as_str())?.to_string();
            let title = g.get("title").and_then(|v| v.as_str()).unwrap_or("GIF").to_string();
            let preview = g.pointer("/images/fixed_width_small/url")
                .or_else(|| g.pointer("/images/fixed_width/url"))
                .and_then(|v| v.as_str())?
                .to_string();
            let full = g.pointer("/images/original/url")
                .and_then(|v| v.as_str())
                .unwrap_or(&preview)
                .to_string();
            let width = g.pointer("/images/fixed_width_small/width")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let height = g.pointer("/images/fixed_width_small/height")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            Some(GifItem { id, title, preview_url: preview, full_url: full, width, height })
        })
        .collect();
    if let Ok(mut guard) = cache.lock() {
        guard.insert(cache_key, (out.clone(), Instant::now()));
    }
    Ok(out)
}

pub async fn pick_local_gif() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let out = tokio::process::Command::new("powershell")
            .creation_flags(0x08000000)
            .args([
                "-NoProfile",
                "-Command",
                "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'GIF animado|*.gif'; if ($d.ShowDialog() -eq 'OK') { $d.FileName }",
            ])
            .output()
            .await
            .ok()?;
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if p.is_empty() { None } else { Some(PathBuf::from(p)) }
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

pub async fn pick_chat_attachment() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let out = tokio::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'Todos los archivos|*.*|Imagenes y GIF|*.png;*.jpg;*.jpeg;*.webp;*.gif'; if ($d.ShowDialog() -eq 'OK') { $d.FileName }",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .await
            .ok()?;
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if p.is_empty() { None } else { Some(PathBuf::from(p)) }
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

pub async fn paste_clipboard_image() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let dst = chat_media_dir().join(format!("clip_{}.png", ts));
        let esc = dst.to_string_lossy().replace('\'', "''");
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; if ([System.Windows.Forms.Clipboard]::ContainsImage()) {{ $img = [System.Windows.Forms.Clipboard]::GetImage(); $img.Save('{}', [System.Drawing.Imaging.ImageFormat]::Png); Write-Output 'OK' }}",
            esc
        );
        let out = tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .await
            .ok()?;
        if String::from_utf8_lossy(&out.stdout).contains("OK") && dst.exists() {
            Some(dst)
        } else {
            None
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

pub async fn save_media_as(src_url_or_path: String, suggested_name: String) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let esc_name = suggested_name.replace('\'', "''");
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; $d.FileName = '{}'; if ($d.ShowDialog() -eq 'OK') {{ $d.FileName }}",
            esc_name
        );
        let out = tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .await
            .map_err(|e| e.to_string())?;
        let dst = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if dst.is_empty() {
            return Err("Guardado cancelado.".to_string());
        }
        if let Some(local) = src_url_or_path.strip_prefix("local://") {
            std::fs::copy(local, &dst).map_err(|e| e.to_string())?;
        } else if src_url_or_path.starts_with("http://") || src_url_or_path.starts_with("https://") {
            let bytes = reqwest::get(&src_url_or_path)
                .await
                .map_err(|e| e.to_string())?
                .bytes()
                .await
                .map_err(|e| e.to_string())?;
            std::fs::write(&dst, &bytes).map_err(|e| e.to_string())?;
        } else {
            std::fs::copy(&src_url_or_path, &dst).map_err(|e| e.to_string())?;
        }
        Ok(format!("Guardado en {}", dst))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (src_url_or_path, suggested_name);
        Err("Solo disponible en Windows.".to_string())
    }
}
