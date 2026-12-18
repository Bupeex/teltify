use crate::models::{AppSettings, SpotifyTokens};
use std::fs;
use std::path::PathBuf;

const KEYRING_SERVICE: &str = "com.teltify.desktop";
const KEYRING_SPOTIFY_ACCOUNT: &str = "spotify_oauth_pkce";

pub fn app_data_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("Sona");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn settings_path() -> PathBuf {
    app_data_dir().join("settings.json")
}

pub fn tokens_path() -> PathBuf {
    app_data_dir().join("spotify_session.json")
}

pub fn lyrics_cache_dir() -> PathBuf {
    let dir = app_data_dir().join("lyrics_cache");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn load_settings() -> AppSettings {
    let path = settings_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(parsed) = serde_json::from_str::<AppSettings>(&raw) {
            return parsed;
        }
    }
    AppSettings::default()
}

pub fn save_settings(settings: &AppSettings) -> Result<(), String> {
    let path = settings_path();
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| e.to_string())
}

/// Lee tokens OAuth2 + PKCE desde Windows Credential Manager (`keyring`), migrando cualquier sesión antigua en disco.
pub fn load_tokens() -> Option<SpotifyTokens> {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_SPOTIFY_ACCOUNT) {
        if let Ok(secret) = entry.get_password() {
            if let Ok(tok) = serde_json::from_str::<SpotifyTokens>(&secret) {
                return Some(tok);
            }
        }
    }
    let path = tokens_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(tok) = serde_json::from_str::<SpotifyTokens>(&raw) {
            let _ = save_tokens(&tok);
            let _ = fs::remove_file(&path);
            return Some(tok);
        }
    }
    None
}

/// Guarda tokens OAuth2 + PKCE cifrados en Windows Credential Manager (`keyring`).
pub fn save_tokens(tokens: &SpotifyTokens) -> Result<(), String> {
    let json = serde_json::to_string(tokens).map_err(|e| e.to_string())?;
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_SPOTIFY_ACCOUNT) {
        if entry.set_password(&json).is_ok() {
            let legacy = tokens_path();
            if legacy.exists() {
                let _ = fs::remove_file(&legacy);
            }
            return Ok(());
        }
    }
    let path = tokens_path();
    fs::write(&path, json).map_err(|e| e.to_string())
}

pub fn clear_tokens() -> Result<(), String> {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_SPOTIFY_ACCOUNT) {
        let _ = entry.delete_credential();
    }
    let path = tokens_path();
    if path.exists() {
        fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    Ok(())
}
