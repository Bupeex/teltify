use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthSession {
    pub user_id: String,
    pub display_name: String,
    pub user_tag: String,
    pub email: String,
    pub avatar_url: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
    pub onboarding_completed: bool,
}

#[derive(Clone, Debug)]
pub struct AuthConfig {
    pub auth_web_url: Option<String>,
    pub auth_token_url: Option<String>,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
}

impl AuthConfig {
    pub fn load() -> Self {
        load_dotenv_file();
        let get = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        Self {
            auth_web_url: get("TELTIFY_AUTH_WEB_URL"),
            auth_token_url: get("TELTIFY_AUTH_TOKEN_URL"),
            google_client_id: get("TELTIFY_GOOGLE_CLIENT_ID"),
            google_client_secret: get("TELTIFY_GOOGLE_CLIENT_SECRET"),
        }
    }
}

fn load_dotenv_file() {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(".env"));
        }
    }
    candidates.push(std::path::PathBuf::from(".env"));
    if let Some(data) = dirs::data_local_dir() {
        candidates.push(data.join("Teltify").join(".env"));
    }
    for p in candidates {
        if let Ok(raw) = std::fs::read_to_string(p) {
            for line in raw.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = t.trim_start_matches('\u{feff}').split_once('=') {
                    let key = k.trim().trim_start_matches('\u{feff}');
                    let val = v.trim().trim_matches('"').trim_matches('\'');
                    if !key.is_empty() && std::env::var(key).is_err() {
                        std::env::set_var(key, val);
                    }
                }
            }
        }
    }
}

fn base64_url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        }
        if i + 2 < input.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        }
        i += 3;
    }
    out
}

pub fn generate_pkce_and_state() -> (String, String, String) {
    let mut v_bytes = [0u8; 32];
    let mut s_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut v_bytes);
    rand::thread_rng().fill_bytes(&mut s_bytes);
    let verifier = base64_url_encode(&v_bytes);
    let state = base64_url_encode(&s_bytes);
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let challenge = base64_url_encode(&hasher.finalize());
    (verifier, challenge, state)
}

fn session_file_path() -> std::path::PathBuf {
    let dir = dirs::data_local_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("Teltify");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("session.json")
}

pub fn save_session_secure(session: &AuthSession) {
    if let Ok(json) = serde_json::to_string_pretty(session) {
        if let Ok(entry) = keyring::Entry::new("Teltify", "session_v1") {
            let _ = entry.set_password(&json);
        }
        let _ = std::fs::write(session_file_path(), &json);
    }
}

pub fn load_session_secure() -> Option<AuthSession> {
    if let Ok(entry) = keyring::Entry::new("Teltify", "session_v1") {
        if let Ok(raw) = entry.get_password() {
            if let Ok(sess) = serde_json::from_str::<AuthSession>(&raw) {
                return Some(sess);
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string(session_file_path()) {
        if let Ok(sess) = serde_json::from_str::<AuthSession>(&raw) {
            return Some(sess);
        }
    }
    None
}

pub fn clear_session_secure() {
    if let Ok(entry) = keyring::Entry::new("Teltify", "session_v1") {
        let _ = entry.delete_credential();
    }
    let _ = std::fs::remove_file(session_file_path());
}

pub fn open_external_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let _ = std::process::Command::new("cmd.exe")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

pub struct PendingWebLogin {
    pub auth_url: String,
    pub cancel: Arc<AtomicBool>,
}

pub fn start_web_login_flow() -> Result<(PendingWebLogin, tokio::sync::oneshot::Receiver<Result<AuthSession, String>>), String> {
    let cfg = AuthConfig::load();
    let (code_verifier, code_challenge, expected_state) = generate_pkce_and_state();
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("No se pudo abrir callback local: {}", e))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect_uri = format!("http://127.0.0.1:{}/auth/callback", port);

    let auth_url = if let Some(ref web) = cfg.auth_web_url {
        let sep = if web.contains('?') { '&' } else { '?' };
        format!(
            "{}{}redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
            web,
            sep,
            urlencoding::encode(&redirect_uri),
            urlencoding::encode(&expected_state),
            urlencoding::encode(&code_challenge),
        )
    } else {
        format!(
            "http://127.0.0.1:{}/auth/login?state={}&code_challenge={}",
            port,
            urlencoding::encode(&expected_state),
            urlencoding::encode(&code_challenge),
        )
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_srv = cancel.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let auth_url_ret = auth_url.clone();

    std::thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut issued_code: Option<(String, String, String, String, bool)> = None; // (code, email, name, tag, is_new)
        let mut tx_opt = Some(tx);

        loop {
            if cancel_srv.load(Ordering::Relaxed) {
                if let Some(tx) = tx_opt.take() {
                    let _ = tx.send(Err("Inicio de sesión cancelado.".to_string()));
                }
                break;
            }
            if Instant::now() >= deadline {
                if let Some(tx) = tx_opt.take() {
                    let _ = tx.send(Err("Tiempo agotado (5 min). Inténtalo de nuevo.".to_string()));
                }
                break;
            }

            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path_q = parts.next().unwrap_or("/");

                    if method == "GET" && path_q.starts_with("/auth/login") {
                        let html = render_login_html(
                            &expected_state,
                            cfg.google_client_id.as_deref(),
                            &redirect_uri,
                            &code_challenge,
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            html.len(),
                            html
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else if method == "POST" && path_q.starts_with("/auth/submit") {
                        let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                        let params: std::collections::HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                                .collect();
                        let st = params.get("state").cloned().unwrap_or_default();
                        let email = params.get("email").cloned().unwrap_or_default().trim().to_string();
                        let mode = params.get("mode").cloned().unwrap_or_else(|| "login".into());
                        let name = params
                            .get("display_name")
                            .cloned()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| {
                                email.split('@').next().unwrap_or("Usuario").to_string()
                            });
                        let raw_tag = params.get("tag").cloned().unwrap_or_default().trim().to_string();
                        let tag = if raw_tag.is_empty() {
                            format!("{}#{}", name.replace(' ', ""), 100 + (rand::random::<u16>() % 899))
                        } else {
                            raw_tag
                        };
                        let mut code_bytes = [0u8; 16];
                        rand::thread_rng().fill_bytes(&mut code_bytes);
                        let code = base64_url_encode(&code_bytes);
                        let is_new = mode == "signup";
                        issued_code = Some((code.clone(), email, name, tag, is_new));
                        let loc = format!(
                            "/auth/callback?code={}&state={}",
                            urlencoding::encode(&code),
                            urlencoding::encode(&st)
                        );
                        let resp = format!(
                            "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            loc
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else if path_q.starts_with("/auth/callback") {
                        let query = path_q.split_once('?').map(|(_, q)| q).unwrap_or("");
                        let params: std::collections::HashMap<String, String> =
                            url::form_urlencoded::parse(query.as_bytes())
                                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                                .collect();
                        let recv_state = params.get("state").cloned().unwrap_or_default();
                        let recv_code = params.get("code").cloned().unwrap_or_default();

                        if recv_state != expected_state || recv_code.is_empty() {
                            let err_html = render_result_html(
                                "Error de seguridad",
                                "El parámetro state no coincide o ha expirado. Cierra esta pestaña e inténtalo desde Teltify.",
                                false,
                            );
                            let resp = format!(
                                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                err_html.len(),
                                err_html
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            if let Some(tx) = tx_opt.take() {
                                let _ = tx.send(Err("Callback rechazado: state inválido o expirado.".to_string()));
                            }
                            break;
                        }

                        let ok_html = render_result_html(
                            "¡Listo! Sesión iniciada",
                            "Ya puedes cerrar esta pestaña y volver a Teltify PC.",
                            true,
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            ok_html.len(),
                            ok_html
                        );
                        let _ = stream.write_all(resp.as_bytes());

                        let session_res = if let Some(ref token_url) = cfg.auth_token_url {
                            exchange_pkce_token(token_url, &recv_code, &code_verifier, &redirect_uri)
                        } else if let Some((c, email, name, tag, is_new)) = issued_code.take() {
                            if c == recv_code {
                                Ok(AuthSession {
                                    user_id: format!("usr_{}", &recv_code[..8.min(recv_code.len())]),
                                    display_name: name,
                                    user_tag: tag,
                                    email,
                                    avatar_url: None,
                                    access_token: format!("local_pkce_{}", recv_code),
                                    refresh_token: format!("local_ref_{}", code_verifier),
                                    onboarding_completed: !is_new,
                                })
                            } else {
                                Err("Código de autorización inválido.".to_string())
                            }
                        } else if let Some(ref cid) = cfg.google_client_id {
                            exchange_google_pkce_token(
                                cid,
                                cfg.google_client_secret.as_deref(),
                                &recv_code,
                                &code_verifier,
                                &redirect_uri,
                            )
                        } else {
                            Err("No se pudo completar el intercambio de sesión.".to_string())
                        };

                        if let Some(tx) = tx_opt.take() {
                            let _ = tx.send(session_res);
                        }
                        break;
                    } else {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(60));
                }
                Err(_) => break,
            }
        }
    });

    open_external_browser(&auth_url);
    Ok((
        PendingWebLogin {
            auth_url: auth_url_ret,
            cancel,
        },
        rx,
    ))
}

fn exchange_google_pkce_token(
    client_id: &str,
    client_secret: Option<&str>,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<AuthSession, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("code_verifier", code_verifier),
            ("redirect_uri", redirect_uri),
        ];
        if let Some(sec) = client_secret {
            form.push(("client_secret", sec));
        }
        let resp = client
            .post("https://oauth2.googleapis.com/token")
            .form(&form)
            .send()
            .await
            .map_err(|e| format!("Error conectando con Google OAuth: {}", e))?;
        if !resp.status().is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            return Err(format!("Google OAuth rechazó el código: {}", err_body));
        }
        let tok: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let access = tok.get("access_token").and_then(|s| s.as_str()).unwrap_or("").to_string();
        let refresh = tok.get("refresh_token").and_then(|s| s.as_str()).unwrap_or("").to_string();

        let ui_resp = client
            .get("https://www.googleapis.com/oauth2/v3/userinfo")
            .bearer_auth(&access)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let ui: serde_json::Value = ui_resp.json().await.unwrap_or(serde_json::json!({}));
        let sub = ui.get("sub").and_then(|s| s.as_str()).unwrap_or("google_user").to_string();
        let name = ui.get("name").and_then(|s| s.as_str()).unwrap_or("Usuario").to_string();
        let email = ui.get("email").and_then(|s| s.as_str()).unwrap_or("").to_string();
        let pic = ui.get("picture").and_then(|s| s.as_str()).map(|s| s.to_string());
        let short_tag = format!("{}#{}", name.split_whitespace().next().unwrap_or("User"), 100 + (rand::random::<u16>() % 899));

        Ok(AuthSession {
            user_id: format!("google_{}", sub),
            display_name: name,
            user_tag: short_tag,
            email,
            avatar_url: pic,
            access_token: access,
            refresh_token: refresh,
            onboarding_completed: false,
        })
    })
}

fn exchange_pkce_token(
    token_url: &str,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<AuthSession, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .post(token_url)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("code_verifier", code_verifier),
                ("redirect_uri", redirect_uri),
            ])
            .send()
            .await
            .map_err(|e| format!("Error al canjear token: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("Backend auth devolvió HTTP {}", resp.status()));
        }
        let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        Ok(AuthSession {
            user_id: v.get("user_id").and_then(|s| s.as_str()).unwrap_or("usr_web").to_string(),
            display_name: v.get("display_name").and_then(|s| s.as_str()).unwrap_or("Usuario").to_string(),
            user_tag: v.get("user_tag").and_then(|s| s.as_str()).unwrap_or("Teltify#001").to_string(),
            email: v.get("email").and_then(|s| s.as_str()).unwrap_or("").to_string(),
            avatar_url: v.get("avatar_url").and_then(|s| s.as_str()).map(|s| s.to_string()),
            access_token: v.get("access_token").and_then(|s| s.as_str()).unwrap_or("").to_string(),
            refresh_token: v.get("refresh_token").and_then(|s| s.as_str()).unwrap_or("").to_string(),
            onboarding_completed: v.get("onboarding_completed").and_then(|b| b.as_bool()).unwrap_or(false),
        })
    })
}

fn render_login_html(
    state: &str,
    google_client_id: Option<&str>,
    redirect_uri: &str,
    code_challenge: &str,
) -> String {
    let google_btn = if let Some(cid) = google_client_id {
        let g_url = format!(
            "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope=openid%20email%20profile&state={}&code_challenge={}&code_challenge_method=S256",
            urlencoding::encode(cid),
            urlencoding::encode(redirect_uri),
            urlencoding::encode(state),
            urlencoding::encode(code_challenge),
        );
        format!(
            r#"<a class="google-btn" href="{}">Continuar con Google</a>"#,
            g_url
        )
    } else {
        r#"<button type="button" class="google-btn disabled" onclick="alert('Configura TELTIFY_GOOGLE_CLIENT_ID en .env para habilitar Google OAuth real.')">Continuar con Google (requiere TELTIFY_GOOGLE_CLIENT_ID)</button>"#.to_string()
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="es">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width,initial-scale=1"/>
<title>Teltify · Iniciar sesión</title>
<style>
  *{{box-sizing:border-box;font-family:-apple-system,BlinkMacSystemFont,"SF Pro Display","Segoe UI",sans-serif}}
  body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:radial-gradient(circle at 20% 20%,#1b2238,#080a10 70%);color:#fff;padding:20px}}
  .card{{width:100%;max-width:420px;background:rgba(28,32,46,.58);backdrop-filter:blur(28px);border:1px solid rgba(255,255,255,.18);border-radius:24px;padding:30px;box-shadow:0 24px 64px rgba(0,0,0,.55)}}
  .logo{{font-size:28px;font-weight:800;letter-spacing:-.03em;margin-bottom:4px;background:linear-gradient(135deg,#ff5e7e,#a855f7);-webkit-background-clip:text;-webkit-text-fill-color:transparent}}
  .sub{{color:rgba(255,255,255,.68);font-size:13px;margin-bottom:20px}}
  .tabs{{display:flex;gap:6px;background:rgba(0,0,0,.28);padding:4px;border-radius:999px;margin-bottom:18px}}
  .tab{{flex:1;border:0;background:transparent;color:rgba(255,255,255,.65);padding:8px;border-radius:999px;font-weight:600;cursor:pointer}}
  .tab.active{{background:rgba(255,255,255,.18);color:#fff}}
  label{{display:block;font-size:12px;color:rgba(255,255,255,.78);margin-bottom:6px}}
  input{{width:100%;padding:10px 12px;border-radius:12px;border:1px solid rgba(255,255,255,.16);background:rgba(255,255,255,.07);color:#fff;margin-bottom:12px;outline:none}}
  input:focus{{border-color:#a855f7}}
  .btn{{width:100%;padding:11px;border:0;border-radius:12px;background:linear-gradient(135deg,#ff5e7e,#8b5cf6);color:#fff;font-weight:700;cursor:pointer;font-size:14px}}
  .google-btn{{display:block;text-align:center;text-decoration:none;width:100%;padding:10px;border-radius:12px;border:1px solid rgba(255,255,255,.22);background:rgba(255,255,255,.08);color:#fff;font-weight:600;font-size:13px;margin-top:12px;cursor:pointer}}
  .google-btn.disabled{{opacity:.65}}
  .signup-only{{display:none}}
</style>
</head>
<body>
<div class="card">
  <div class="logo">Teltify</div>
  <div class="sub">Inicia sesión para sincronizar tu música, playlists y amigos.</div>
  <div class="tabs">
    <button class="tab active" id="t-login" onclick="setMode('login')">Iniciar sesión</button>
    <button class="tab" id="t-signup" onclick="setMode('signup')">Crear cuenta</button>
  </div>
  <form method="POST" action="/auth/submit">
    <input type="hidden" name="state" value="{state}"/>
    <input type="hidden" name="mode" id="mode" value="login"/>
    <div class="signup-only" id="s1">
      <label>Nombre visible</label>
      <input name="display_name" placeholder="Ej. Nazaret"/>
      <label>Tag único (para amigos)</label>
      <input name="tag" placeholder="Ej. Nazaret#813"/>
    </div>
    <label>Correo electrónico</label>
    <input type="email" name="email" required placeholder="tu@correo.com"/>
    <label>Contraseña</label>
    <input type="password" name="password" id="pwd" required minlength="6" placeholder="••••••••"/>
    <button class="btn" type="submit" id="submit-btn">Entrar a Teltify</button>
  </form>
  {google_btn}
</div>
<script>
function setMode(m){{
  document.getElementById('mode').value=m;
  document.getElementById('s1').style.display=m==='signup'?'block':'none';
  document.getElementById('t-login').classList.toggle('active',m==='login');
  document.getElementById('t-signup').classList.toggle('active',m==='signup');
  document.getElementById('submit-btn').textContent=m==='signup'?'Crear cuenta y continuar':'Entrar a Teltify';
}}
</script>
</body>
</html>"#,
        state = state,
        google_btn = google_btn
    )
}

fn render_result_html(title: &str, body: &str, ok: bool) -> String {
    let accent = if ok { "#4ade80" } else { "#f87171" };
    format!(
        r#"<!DOCTYPE html><html lang="es"><head><meta charset="utf-8"/><title>{}</title>
<style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#080a10;color:#fff;font-family:-apple-system,Segoe UI,sans-serif}}
.box{{background:rgba(28,32,46,.65);border:1px solid rgba(255,255,255,.18);border-radius:20px;padding:32px;max-width:400px;text-align:center}}
h2{{color:{};margin-top:0}}</style></head>
<body><div class="box"><h2>{}</h2><p>{}</p></div></body></html>"#,
        title, accent, title, body
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_and_state_are_unique_and_nonempty() {
        let (v1, c1, s1) = generate_pkce_and_state();
        let (v2, _c2, s2) = generate_pkce_and_state();
        assert!(v1.len() >= 40);
        assert!(c1.len() >= 40);
        assert!(s1.len() >= 40);
        assert_ne!(v1, v2);
        assert_ne!(s1, s2);
    }
}
