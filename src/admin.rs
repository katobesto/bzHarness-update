//! Administración privada y publicación directa. El mismo servicio recibe el
//! formulario HTML y la API autenticada, sin intermediarios ni base de datos.
use crate::{esc, find_tag, list_releases, manifest, AppState, Release};
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    extract::{DefaultBodyLimit, Form, Multipart, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{SecondsFormat, Utc};
use rand::{rngs::OsRng, RngCore};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::Read,
    path::Path as FsPath,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const COOKIE: &str = "__Host-bzh_session";
const SESSION_TTL: Duration = Duration::from_secs(8 * 3600);
const MAX_TEXT: usize = 64 * 1024;
type Error = (StatusCode, &'static str);
type Result<T> = std::result::Result<T, Error>;

fn bad(msg: &'static str) -> Error {
    (StatusCode::BAD_REQUEST, msg)
}
fn storage(_: impl std::fmt::Display) -> Error {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Error de almacenamiento; comprueba el volumen y el espacio disponible",
    )
}
fn auth_error() -> Error {
    (StatusCode::UNAUTHORIZED, "No autorizado")
}
fn random_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn equal(a: &str, b: &str) -> bool {
    // Compara hashes de longitud fija, sin filtrar prefijos ni longitud del secreto.
    bool::from(Sha256::digest(a.as_bytes()).ct_eq(&Sha256::digest(b.as_bytes())))
}

struct Session {
    csrf: String,
    expires: Instant,
}

pub struct Admin {
    password_hash: Option<String>,
    publish_token: Option<String>,
    sessions: Mutex<HashMap<String, Session>>,
    attempts: Mutex<(Instant, usize)>,
    pub max_upload: usize,
}

impl Admin {
    pub fn from_env() -> Self {
        let hash = std::env::var("BZH_ADMIN_PASSWORD_HASH").ok().filter(|s| {
            PasswordHash::new(s)
                .map(|p| p.algorithm.as_str() == "argon2id" && p.salt.is_some() && p.hash.is_some())
                .unwrap_or(false)
        });
        let token = std::env::var("BZH_PUBLISH_TOKEN")
            .ok()
            .filter(|s| s.len() >= 32);
        let max_upload = std::env::var("BZH_MAX_UPLOAD_BYTES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n >= 1024 && *n <= 2 * 1024 * 1024 * 1024)
            .unwrap_or(256 * 1024 * 1024);
        if hash.is_none() {
            eprintln!("Panel deshabilitado: configurar BZH_ADMIN_PASSWORD_HASH (Argon2id)");
        }
        if token.is_none() {
            eprintln!("API privada deshabilitada: configurar BZH_PUBLISH_TOKEN (32+ caracteres)");
        }
        Self {
            password_hash: hash,
            publish_token: token,
            sessions: Mutex::new(HashMap::new()),
            attempts: Mutex::new((Instant::now(), 0)),
            max_upload,
        }
    }
    pub fn enabled(&self) -> bool {
        self.password_hash.is_some() || self.publish_token.is_some()
    }

    fn session(&self, headers: &HeaderMap) -> Option<String> {
        let id = cookie(headers)?;
        let sessions = self.sessions.lock().ok()?;
        sessions
            .get(id)
            .filter(|s| s.expires > Instant::now())
            .map(|s| s.csrf.clone())
    }
    fn panel_auth(&self, headers: &HeaderMap) -> Result<()> {
        let csrf = self.session(headers).ok_or_else(auth_error)?;
        let sent = headers
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !same_origin(headers) || !equal(&csrf, sent) {
            return Err((StatusCode::FORBIDDEN, "CSRF inválido"));
        }
        Ok(())
    }
    fn api_auth(&self, headers: &HeaderMap) -> Result<()> {
        let secret = self.publish_token.as_deref().ok_or_else(auth_error)?;
        let given = headers
            .get(header::AUTHORIZATION)
            .and_then(|s| s.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .ok_or_else(auth_error)?;
        if !equal(secret, given) {
            return Err(auth_error());
        }
        Ok(())
    }
}
fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|s| s.trim().strip_prefix(&format!("{COOKIE}=")))
}
fn same_origin(headers: &HeaderMap) -> bool {
    let host = std::env::var("BZH_PUBLIC_BASE")
        .unwrap_or_else(|_| "https://bzharness.javierbenzo.com".into());
    if let Some(origin) = headers.get(header::ORIGIN) {
        return origin.to_str().ok() == Some(host.trim_end_matches('/'));
    }
    headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) != Some("cross-site")
}

pub fn hash_password() {
    let mut password = String::new();
    std::io::stdin()
        .read_to_string(&mut password)
        .expect("leer contraseña por stdin");
    let password = password.trim_end_matches(['\r', '\n']);
    if password.len() < 12 {
        eprintln!("Usa al menos 12 caracteres");
        std::process::exit(1);
    }
    let salt = SaltString::generate(&mut OsRng);
    println!(
        "{}",
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .expect("hash")
            .to_string()
    );
}

pub fn routes(max_upload: usize) -> Router<Arc<AppState>> {
    Router::new()
        .route("/admin", get(panel))
        .route(
            "/admin/login",
            post(login).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/admin/logout", post(logout))
        .route(
            "/admin/releases/{tag}/notes",
            post(edit_notes).layer(DefaultBodyLimit::max(MAX_TEXT + 4096)),
        )
        .merge(
            Router::new()
                .route("/admin/releases", post(panel_publish))
                .route("/admin/releases/{tag}/files", post(replace_files))
                .route("/admin/mini", post(mini_upload))
                .route("/api/admin/releases", post(api_publish))
                .layer(DefaultBodyLimit::max(max_upload.saturating_add(256 * 1024))),
        )
}

fn html(body: String) -> Response {
    let page = format!(
        r#"<!doctype html><html lang="es"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Administración · bzHarness</title><style>
    *{{box-sizing:border-box}}body{{background:#07090a;color:#edf3ef;font:16px system-ui;max-width:900px;margin:32px auto;padding:0 20px 96px}}a{{color:#7fd0c2}}input,textarea,button{{font:inherit;padding:10px;border:1px solid #293d39;border-radius:8px;background:#111b1a;color:#edf3ef}}input:not([type=checkbox]),textarea{{width:100%;margin:5px 0 15px}}button{{background:#1d6f62;cursor:pointer}}section{{padding:22px;border:1px solid #293d39;border-radius:16px;margin:18px 0}}small{{color:#9baba7;overflow-wrap:anywhere}}progress{{width:100%}}pre{{white-space:pre-wrap}}label{{display:block}} .row{{display:flex;gap:12px;flex-wrap:wrap}}.row>label{{flex:1;min-width:145px}}h2{{scroll-margin-top:24px}}
    </style><main><a href="/">← Web pública</a><h1>Administración de bzHarness</h1>{body}</main></html>"#
    );
    ([(header::CACHE_CONTROL, "no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'")], Html(page)).into_response()
}

async fn panel(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if st.admin.password_hash.is_none() {
        return (StatusCode::NOT_FOUND, "Panel no habilitado").into_response();
    }
    let Some(csrf) = st.admin.session(&headers) else {
        return html(r#"<section><h2>Iniciar sesión</h2><form action="/admin/login" method="post"><label>Contraseña<input type="password" name="password" required autofocus autocomplete="current-password"></label><button>Entrar</button></form></section>"#.into());
    };
    let releases = list_releases(&st).await;
    let mini = crate::read_mini(&st).await;
    let stable = releases
        .iter()
        .find(|r| !r.prerelease)
        .map(|r| r.tag.as_str());
    let mut list = String::new();
    for r in &releases {
        let status = if Some(r.tag.as_str()) == stable {
            "Última estable"
        } else if r.prerelease {
            "Prerelease"
        } else {
            "Estable"
        };
        list.push_str(&format!(r#"<section><strong>{tag}</strong> · {status}<p><small>{date} · {size} bytes · SHA-256 {hash}</small></p><p><a href="/update/{tag}">Notas y descarga</a></p><details><summary>Editar título y notas</summary><form class="notes" data-tag="{tag}"><label>Título<input name="name" value="{name}" required maxlength="200"></label><label>Notas<textarea name="notes" rows="5" maxlength="65536">{notes}</textarea></label><button>Guardar notas</button></form><details><summary>Cambiar archivos</summary><form class="files" data-tag="{tag}" enctype="multipart/form-data"><label>Ejecutable Windows x64 (.exe, sustituye el actual)<input name="asset" type="file" accept=".exe"></label><div class="row"><label>macOS instalable (.dmg)<input name="asset_mac_dmg" type="file" accept=".dmg"></label><label>macOS actualización (.app.tar.gz)<input name="asset_mac_app" type="file" accept=".gz,.tgz"></label><label>Arquitectura macOS<select name="mac_arch"><option value="">(mantener)</option><option>universal</option><option>arm64</option><option>x64</option></select></label></div><label>Linux (.AppImage, .deb, .tar.gz o binario)<input name="asset_linux" type="file"></label><p><button>Cambiar archivos</button></p></form></details></section>"#,
            tag=esc(&r.tag), status=status, date=esc(&r.published_at), size=r.size, hash=esc(&r.sha256), name=esc(&r.name), notes=esc(&r.notes)));
    }
    let form = r#"<button type="button" id="logout">Cerrar sesión</button>
    <h2>bzHarness · app de escritorio</h2>
    <section><h2>Publicar versión</h2><form id="publish" enctype="multipart/form-data">
    <div class="row"><label>Versión<input name="version" placeholder="0.3.0" required maxlength="70"></label><label>Commit (7 hex)<input name="commit" pattern="[0-9a-fA-F]{7}" required maxlength="7"></label></div>
    <label>Título<input name="name" required maxlength="200" placeholder="bzHarness 0.3.0 Windows x64"></label>
    <label>Notas de cambios<textarea name="notes" rows="6" maxlength="65536" required></textarea></label>
    <label>Ejecutable Windows x64 (vacío = solo adjuntar macOS/Linux a una release ya publicada)<input name="asset" type="file" accept=".exe"></label>
    <div class="row"><label>macOS instalable (.dmg)<input name="asset_mac_dmg" type="file" accept=".dmg"></label><label>macOS actualización (.app.tar.gz)<input name="asset_mac_app" type="file" accept=".gz,.tgz"></label><label>Arquitectura macOS<select name="mac_arch"><option>universal</option><option>arm64</option><option>x64</option></select></label></div>
    <label>Linux (.AppImage, .deb, .tar.gz o binario)<input name="asset_linux" type="file"></label>
    <p><label><input type="checkbox" name="prerelease" value="true"> Prerelease (no se ofrece en auto-update)</label></p>
    <p id="preview"></p><progress id="progress" max="100" value="0" hidden></progress><button id="submit">Publicar versión</button></form><pre id="result" role="status"></pre></section>"#;
    let mini_version = match &mini {
        Some(m) if !m.version.trim().is_empty() => esc(&m.version),
        _ => "—".to_string(),
    };
    let mini_section = format!(r#"<h2 id="mini-section">bzHarness Mini · para terminal</h2>
    <section><p><small>Ficheros alojados en la web (sin auto-update). Versión actual: {ver}.</small></p>
    <form id="mini" enctype="multipart/form-data">
    <label>Versión (opcional)<input name="version" placeholder="0.1.2" maxlength="70"></label>
    <label>Windows (.zip)<input name="asset_windows" type="file" accept=".zip"></label>
    <label>Linux (.tar.gz, .deb o binario)<input name="asset_linux" type="file"></label>
    <label>Instalable de macOS (.dmg, Apple Silicon)<input name="asset_macos" type="file" accept=".dmg"></label>
    <p><button type="submit">Publicar / cambiar Mini</button></p></form><pre id="mini-result" role="status"></pre></section>"#, ver=mini_version);
    let script = format!(
        r#"<script>
    const csrf = "{csrf}";
    const form=document.querySelector('#publish'), result=document.querySelector('#result'), progress=document.querySelector('#progress');
    const preview=()=>{{let f=form.elements.asset.files[0]||form.elements.asset_mac_dmg.files[0]||form.elements.asset_mac_app.files[0]||form.elements.asset_linux.files[0];document.querySelector('#preview').textContent='Tag: v'+form.elements.version.value+'-'+form.elements.commit.value+(f?' · '+f.name+' · '+(f.size/1048576).toFixed(2)+' MiB':'');}};
    form.addEventListener('input',preview);
    form.addEventListener('submit',e=>{{e.preventDefault();preview();if(!confirm('¿Publicar esta versión?'))return;
      const button=document.querySelector('#submit');button.disabled=true;progress.hidden=false;progress.value=0;result.textContent='Subiendo…';
      const x=new XMLHttpRequest();x.open('POST','/admin/releases');x.setRequestHeader('X-CSRF-Token',csrf);
      x.upload.onprogress=e=>{{if(e.lengthComputable)progress.value=e.loaded/e.total*100;}};
      x.onload=()=>{{button.disabled=false;result.textContent=x.responseText;if(x.status>=200&&x.status<300)location.reload();}};
      x.onerror=()=>{{button.disabled=false;result.textContent='Error de red; comprueba si la versión se publicó antes de reintentar.';}};
      x.send(new FormData(form));}});
    document.querySelector('#logout').onclick=async()=>{{await fetch('/admin/logout',{{method:'POST',headers:{{'X-CSRF-Token':csrf}}}});location.reload();}};
    document.querySelectorAll('form.notes').forEach(f=>f.onsubmit=async e=>{{e.preventDefault();let r=await fetch('/admin/releases/'+encodeURIComponent(f.dataset.tag)+'/notes',{{method:'POST',headers:{{'X-CSRF-Token':csrf}},body:new URLSearchParams(new FormData(f))}});if(r.ok)location.reload();else alert(await r.text());}});
    document.querySelectorAll('form.files').forEach(f=>f.onsubmit=async e=>{{e.preventDefault();const fd=new FormData(f);const has=[...fd.entries()].some(([k,v])=>k!=='mac_arch'&&v instanceof File&&v.size>0);if(!has)return alert('Indica al menos un archivo');if(!confirm('¿Sustituir los archivos de esta release?'))return;let r=await fetch('/admin/releases/'+encodeURIComponent(f.dataset.tag)+'/files',{{method:'POST',headers:{{'X-CSRF-Token':csrf}},body:fd}});if(r.ok)location.reload();else alert(await r.text());}});
    document.querySelector('#mini').onsubmit=async e=>{{e.preventDefault();const fd=new FormData(e.target);const has=[...fd.entries()].some(([k,v])=>k!=='version'&&v instanceof File&&v.size>0);if(!has)return alert('Indica al menos un archivo');if(!confirm('¿Publicar / cambiar los ficheros de Mini?'))return;let r=await fetch('/admin/mini',{{method:'POST',headers:{{'X-CSRF-Token':csrf}},body:fd}});if(r.ok)location.reload();else alert(await r.text());}};
    // Enlace directo a la sección Mini (está al final de una página larga).
    const miniLink=document.createElement('a');miniLink.href='#mini-section';miniLink.textContent='Ir a bzHarness Mini ↓';miniLink.style.cssText='display:inline-block;margin:0 0 8px 14px';document.querySelector('#logout').after(miniLink);
    </script>"#
    );
    html(format!("{form}<h2>Versiones publicadas</h2>{list}{mini_section}{script}"))
}

#[derive(Deserialize)]
struct Login {
    password: String,
}
async fn login(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<Login>,
) -> Response {
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "Origen no permitido").into_response();
    }
    let Some(hash) = st.admin.password_hash.clone() else {
        return auth_error().into_response();
    };
    {
        let mut a = st.admin.attempts.lock().unwrap();
        if a.0.elapsed() >= Duration::from_secs(60) {
            *a = (Instant::now(), 0);
        }
        if a.1 >= 8 {
            return (StatusCode::TOO_MANY_REQUESTS, "Espera un minuto").into_response();
        }
        a.1 += 1;
    }
    let valid = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash)
            .ok()
            .map(|ph| {
                Argon2::default()
                    .verify_password(form.password.as_bytes(), &ph)
                    .is_ok()
            })
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false);
    if !valid {
        return (StatusCode::UNAUTHORIZED, "Contraseña incorrecta").into_response();
    }
    let id = random_token();
    let mut sessions = st.admin.sessions.lock().unwrap();
    sessions.retain(|_, v| v.expires > Instant::now());
    if let Some(old) = cookie(&headers) {
        sessions.remove(old);
    }
    if sessions.len() >= 32 {
        sessions.clear();
    }
    sessions.insert(
        id.clone(),
        Session {
            csrf: random_token(),
            expires: Instant::now() + SESSION_TTL,
        },
    );
    (
        [
            (
                header::SET_COOKIE,
                format!("{COOKIE}={id}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=28800"),
            ),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        Redirect::to("/admin"),
    )
        .into_response()
}
async fn logout(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response> {
    st.admin.panel_auth(&headers)?;
    if let Some(id) = cookie(&headers) {
        st.admin.sessions.lock().unwrap().remove(id);
    }
    Ok((
        [(
            header::SET_COOKIE,
            format!("{COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0"),
        )],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}

fn multipart_error(e: axum::extract::multipart::MultipartError) -> Error {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        (StatusCode::PAYLOAD_TOO_LARGE, "Subida demasiado grande")
    } else {
        bad("Multipart inválido o incompleto")
    }
}

async fn api_publish(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Multipart,
) -> Result<Response> {
    st.admin.api_auth(&headers)?;
    publish(st, body, "api").await
}
async fn panel_publish(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Multipart,
) -> Result<Response> {
    st.admin.panel_auth(&headers)?;
    publish(st, body, "panel").await
}
async fn publish(st: Arc<AppState>, body: Multipart, via: &'static str) -> Result<Response> {
    tokio::time::timeout(Duration::from_secs(600), receive(st, body, via))
        .await
        .map_err(|_| (StatusCode::REQUEST_TIMEOUT, "Tiempo de subida agotado"))?
}

fn checked_tag(version: &str, commit: &str) -> Result<String> {
    let v = semver::Version::parse(version).map_err(|_| bad("Versión SemVer inválida"))?;
    if version.len() > 70
        || v.to_string() != version
        || commit.len() != 7
        || !commit.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(bad("Versión o commit inválido"));
    }
    let tag = format!("v{version}-{}", commit.to_ascii_lowercase());
    if !crate::safe_name(&tag) {
        return Err(bad(
            "Versión no admitida; usa formato X.Y.Z o sufijo prerelease",
        ));
    }
    Ok(tag)
}

async fn check_pe(file: &FsPath) -> Result<()> {
    // Comprueba firma DOS, desplazamiento PE, firma PE, máquina AMD64,
    // bandera ejecutable (no DLL) y cabecera opcional PE32+.
    let mut f = tokio::fs::File::open(file).await.map_err(storage)?;
    let len = f.metadata().await.map_err(storage)?.len();
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos)
        .await
        .map_err(|_| bad("El archivo no es un ejecutable PE"))?;
    let off = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as u64;
    if &dos[..2] != b"MZ" || off < 64 || off.checked_add(26).filter(|n| *n <= len).is_none() {
        return Err(bad("Cabecera PE inválida"));
    }
    f.seek(std::io::SeekFrom::Start(off))
        .await
        .map_err(storage)?;
    let mut pe = [0u8; 26];
    f.read_exact(&mut pe)
        .await
        .map_err(|_| bad("Cabecera PE incompleta"))?;
    let characteristics = u16::from_le_bytes([pe[22], pe[23]]);
    if &pe[..4] != b"PE\0\0"
        || pe[4..6] != [0x64, 0x86]
        || pe[24..26] != [0x0b, 0x02]
        || characteristics & 0x0002 == 0
        || characteristics & 0x2000 != 0
    {
        return Err(bad("Se requiere un ejecutable Windows x64 (PE32+)"));
    }
    Ok(())
}

/// dmg: el trailer de 512 bytes del final empieza por «koly».
async fn check_dmg(file: &FsPath) -> Result<()> {
    let mut f = tokio::fs::File::open(file).await.map_err(storage)?;
    let len = f.metadata().await.map_err(storage)?.len();
    if len < 512 { return Err(bad("El archivo no es un .dmg")); }
    f.seek(std::io::SeekFrom::Start(len - 512)).await.map_err(storage)?;
    let mut tail = [0u8; 4];
    f.read_exact(&mut tail).await.map_err(|_| bad("El archivo no es un .dmg"))?;
    if &tail != b"koly" { return Err(bad("El archivo no es un .dmg de macOS")); }
    Ok(())
}

async fn check_gzip(file: &FsPath) -> Result<()> {
    let mut f = tokio::fs::File::open(file).await.map_err(storage)?;
    let mut m = [0u8; 2];
    f.read_exact(&mut m).await.map_err(|_| bad("El archivo no es .tar.gz"))?;
    if m != [0x1f, 0x8b] { return Err(bad("El archivo no es .tar.gz")); }
    Ok(())
}

/// Linux: .deb (ar), .tar.gz (gzip), .AppImage o binario portable (ELF).
async fn check_linux(file: &FsPath, name: &str) -> Result<()> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        return check_gzip(file).await;
    }
    if lower.ends_with(".deb") {
        return check_ar(file).await;
    }
    // .AppImage o binario portable sin extensión: cabecera ELF.
    check_elf(file).await
}

async fn check_elf(file: &FsPath) -> Result<()> {
    let mut f = tokio::fs::File::open(file).await.map_err(storage)?;
    let mut m = [0u8; 4];
    f.read_exact(&mut m).await.map_err(|_| bad("El archivo no es un binario de Linux"))?;
    if m != [0x7f, b'E', b'L', b'F'] { return Err(bad("El archivo no es un binario ELF de Linux")); }
    Ok(())
}

async fn check_ar(file: &FsPath) -> Result<()> {
    let mut f = tokio::fs::File::open(file).await.map_err(storage)?;
    let mut m = [0u8; 8];
    f.read_exact(&mut m).await.map_err(|_| bad("El archivo no es un .deb"))?;
    if &m != b"!<arch>\n" { return Err(bad("El archivo no es un .deb")); }
    Ok(())
}

/// zip: cabecera de archivo local «PK\x03\x04» (o el marcador de archivo vacío).
async fn check_zip(file: &FsPath) -> Result<()> {
    let mut f = tokio::fs::File::open(file).await.map_err(storage)?;
    let mut m = [0u8; 4];
    f.read_exact(&mut m).await.map_err(|_| bad("El archivo no es un .zip"))?;
    if &m[..2] != b"PK" || !matches!(&m[..], [b'P', b'K', 0x03, 0x04] | [b'P', b'K', 0x05, 0x06]) {
        return Err(bad("El archivo no es un .zip"));
    }
    Ok(())
}

struct Upload { key: String, name: String, size: u64, sha256: String, path: std::path::PathBuf }

fn take_upload(uploads: &mut Vec<Upload>, key: &str) -> Option<Upload> {
    uploads.iter().position(|u| u.key == key).map(|i| uploads.remove(i))
}

/// Lee el multipart (campos de texto + archivos ya validados) en un directorio
/// temporal. El `TempDir` devuelto debe vivir tanto como los `Upload`, porque sus
/// ficheros payload se renombrian después a la carpeta final de la release.
async fn read_multipart(
    st: Arc<AppState>,
    mut body: Multipart,
) -> Result<(HashMap<String, String>, Vec<Upload>, tempfile::TempDir)> {
    tokio::fs::create_dir_all(&st.dir).await.map_err(storage)?;
    // TempDir limpia tras desconexión/error; el prefijo oculto no se lista.
    let temp = tempfile::Builder::new()
        .prefix(".upload-")
        .tempdir_in(&st.dir)
        .map_err(storage)?;
    let mut fields = HashMap::<String, String>::new();
    let mut uploads: Vec<Upload> = Vec::new();
    while let Some(mut f) = body.next_field().await.map_err(multipart_error)? {
        let key = f.name().ok_or_else(|| bad("Campo sin nombre"))?.to_owned();
        if matches!(key.as_str(), "asset" | "asset_mac_dmg" | "asset_mac_app" | "asset_linux") {
            if uploads.iter().any(|u| u.key == key) {
                return Err(bad("Un solo archivo por campo"));
            }
            let name = f
                .file_name()
                .ok_or_else(|| bad("Falta nombre de archivo"))?
                .to_owned();
            if name.is_empty() {
                // Input de archivo vacío en el formulario: se ignora.
                while f.chunk().await.map_err(multipart_error)?.is_some() {}
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let ext_ok = match key.as_str() {
                "asset" => lower.ends_with(".exe"),
                "asset_mac_dmg" => lower.ends_with(".dmg"),
                // Linux admite .AppImage, .deb, .tar.gz o binario portable; la validación
                // real es por contenido (check_linux), así que aquí no se restringe la extensión.
                "asset_linux" => true,
                _ => lower.ends_with(".tar.gz") || lower.ends_with(".tgz"),
            };
            if !crate::safe_name(&name) || !ext_ok || name == "release.json" {
                return Err(bad("Nombre de archivo inválido"));
            }
            let payload = temp.path().join(format!("payload-{key}"));
            let mut out = tokio::fs::File::create(&payload).await.map_err(storage)?;
            let mut sha = Sha256::new();
            let mut size = 0usize;
            while let Some(chunk) = f.chunk().await.map_err(multipart_error)? {
                size = size
                    .checked_add(chunk.len())
                    .ok_or((StatusCode::PAYLOAD_TOO_LARGE, "Subida demasiado grande"))?;
                if size > st.admin.max_upload {
                    return Err((StatusCode::PAYLOAD_TOO_LARGE, "Subida demasiado grande"));
                }
                sha.update(&chunk);
                out.write_all(&chunk).await.map_err(storage)?;
            }
            out.sync_all().await.map_err(storage)?;
            drop(out);
            match key.as_str() {
                "asset" => check_pe(&payload).await?,
                "asset_mac_dmg" => check_dmg(&payload).await?,
                "asset_linux" => check_linux(&payload, &name).await?,
                _ => check_gzip(&payload).await?,
            }
            uploads.push(Upload { key, name, size: size as u64, sha256: format!("{:x}", sha.finalize()), path: payload });
        } else {
            if !matches!(
                key.as_str(),
                "version" | "commit" | "name" | "notes" | "prerelease" | "sha256" | "mac_arch"
            ) || fields.contains_key(&key)
            {
                return Err(bad("Campo desconocido o duplicado"));
            }
            let mut content = Vec::new();
            while let Some(chunk) = f.chunk().await.map_err(multipart_error)? {
                if content.len() + chunk.len() > MAX_TEXT {
                    return Err(bad("Campo demasiado largo"));
                }
                content.extend_from_slice(&chunk);
            }
            fields.insert(
                key,
                String::from_utf8(content).map_err(|_| bad("Texto no UTF-8"))?,
            );
        }
    }
    Ok((fields, uploads, temp))
}

async fn receive(st: Arc<AppState>, body: Multipart, via: &'static str) -> Result<Response> {
    let (mut fields, mut uploads, temp) = read_multipart(st.clone(), body).await?;
    let take = take_upload;
    let win = take(&mut uploads, "asset");
    let mac_dmg = take(&mut uploads, "asset_mac_dmg");
    let mac_app = take(&mut uploads, "asset_mac_app");
    let linux = take(&mut uploads, "asset_linux");
    let version = fields
        .remove("version")
        .ok_or_else(|| bad("Falta versión"))?;
    let commit = fields
        .remove("commit")
        .ok_or_else(|| bad("Falta commit"))?
        .to_ascii_lowercase();
    let tag = checked_tag(&version, &commit)?;
    let mac_arch = fields.remove("mac_arch").unwrap_or_else(|| "universal".into());
    if !matches!(mac_arch.as_str(), "arm64" | "x64" | "universal") {
        return Err(bad("mac_arch inválido (arm64, x64 o universal)"));
    }
    let to_file = |u: &Upload| crate::FileInfo { name: u.name.clone(), size: u.size, sha256: u.sha256.clone() };
    let mac_new = if mac_dmg.is_some() || mac_app.is_some() {
        Some(crate::MacBuild { arch: mac_arch, dmg: mac_dmg.as_ref().map(to_file), app: mac_app.as_ref().map(to_file) })
    } else { None };
    let _lock = st.publish_lock.lock().await;
    let dest = st.dir.join(&tag);

    // Modo «adjuntar»: sin ejecutable de Windows y con archivos de macOS y/o Linux,
    // sobre una release ya publicada.
    if win.is_none() {
        if mac_new.is_none() && linux.is_none() {
            return Err(bad("Falta ejecutable"));
        }
        let mut existing = find_tag(&st, &tag).await.ok_or((
            StatusCode::NOT_FOUND,
            "Para adjuntar macOS o Linux, publica antes la release de Windows con la misma versión y commit",
        ))?;
        if let Some(mac_new) = mac_new {
            let slot_taken = |old: &Option<crate::FileInfo>, new: &Option<crate::FileInfo>| match (old, new) {
                (Some(o), Some(n)) => o.sha256 != n.sha256,
                _ => false,
            };
            if let Some(old) = existing.mac.as_ref() {
                if old.arch != mac_new.arch || slot_taken(&old.dmg, &mac_new.dmg) || slot_taken(&old.app, &mac_new.app) {
                    return Err((StatusCode::CONFLICT, "Esa release ya tiene otra compilación de macOS; publica otro commit"));
                }
            }
            let merged = crate::MacBuild {
                arch: mac_new.arch.clone(),
                dmg: mac_new.dmg.clone().or_else(|| existing.mac.as_ref().and_then(|m| m.dmg.clone())),
                app: mac_new.app.clone().or_else(|| existing.mac.as_ref().and_then(|m| m.app.clone())),
            };
            existing.mac = Some(merged);
        }
        if let Some(l) = linux.as_ref() {
            existing.linux = Some(to_file(l));
        }
        for u in [mac_dmg.as_ref(), mac_app.as_ref(), linux.as_ref()].into_iter().flatten() {
            tokio::fs::rename(&u.path, dest.join(&u.name)).await.map_err(storage)?;
        }
        let tmp = tempfile::NamedTempFile::new_in(&dest).map_err(storage)?;
        let mut file = tokio::fs::File::create(tmp.path()).await.map_err(storage)?;
        file.write_all(&serde_json::to_vec_pretty(&existing).map_err(storage)?).await.map_err(storage)?;
        file.sync_all().await.map_err(storage)?;
        drop(file);
        tokio::fs::rename(tmp.path(), dest.join("release.json")).await.map_err(storage)?;
        println!("adjuntado via={via} tag={}", existing.tag);
        return Ok((StatusCode::OK, Json(manifest(&st, &existing))).into_response());
    }

    let win = win.unwrap();
    let (asset, size, sha256) = (win.name.clone(), win.size, win.sha256.clone());
    let name = fields
        .remove("name")
        .filter(|s| !s.trim().is_empty() && s.len() <= 200)
        .ok_or_else(|| bad("Título inválido"))?;
    let notes = fields
        .remove("notes")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| bad("Faltan notas"))?;
    let prerelease = match fields.remove("prerelease").as_deref().unwrap_or("false") {
        "true" | "1" | "on" => true,
        "false" | "0" => false,
        _ => return Err(bad("prerelease inválido")),
    };
    if !semver::Version::parse(&version).unwrap().pre.is_empty() && !prerelease {
        return Err(bad(
            "Una versión SemVer preliminar debe marcarse prerelease",
        ));
    }
    if let Some(expected) = fields.remove("sha256") {
        if expected.len() != 64 || !equal(&expected.to_ascii_lowercase(), &sha256) {
            return Err(bad("SHA-256 no coincide"));
        }
    }
    let mut release = Release {
        tag: tag.clone(),
        name,
        notes,
        commit,
        asset,
        size,
        sha256,
        prerelease,
        mac: mac_new,
        linux: linux.as_ref().map(to_file),
        published_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        urls: None,
    };
    if dest.exists() {
        if let Some(existing) = find_tag(&st, &tag).await {
            if existing.sha256 == release.sha256
                && existing.size == release.size
                && existing.prerelease == prerelease
            {
                return Ok((StatusCode::OK, Json(manifest(&st, &existing))).into_response());
            }
        }
        return Err((
            StatusCode::CONFLICT,
            "Tag ya existente; publica otra compilación",
        ));
    }
    if !prerelease {
        let version = semver::Version::parse(&version).map_err(|_| bad("Versión inválida"))?;
        let higher = list_releases(&st)
            .await
            .into_iter()
            .filter(|r| !r.prerelease)
            .filter_map(|r| {
                let t = r.tag.strip_prefix("rust-").unwrap_or(&r.tag);
                let (v, _) = t.strip_prefix('v')?.rsplit_once('-')?;
                semver::Version::parse(v).ok()
            })
            .any(|existing| existing > version);
        if higher {
            return Err((
                StatusCode::CONFLICT,
                "No se puede publicar una versión estable inferior a las existentes",
            ));
        }
    }
    // La fecha representa la publicación, no el inicio de la subida.
    release.published_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    for u in [Some(&win), mac_dmg.as_ref(), mac_app.as_ref(), linux.as_ref()].into_iter().flatten() {
        tokio::fs::rename(&u.path, temp.path().join(&u.name)).await.map_err(storage)?;
    }
    let bytes = serde_json::to_vec_pretty(&release).map_err(storage)?;
    let mut file = tokio::fs::File::create(temp.path().join("release.json"))
        .await
        .map_err(storage)?;
    file.write_all(&bytes).await.map_err(storage)?;
    file.sync_all().await.map_err(storage)?;
    drop(file);
    // El rename dentro del mismo volumen publica directorio, assets y manifiesto juntos.
    tokio::fs::rename(temp.path(), &dest)
        .await
        .map_err(storage)?;
    println!(
        "release publicado via={via} tag={} size={} sha256={}",
        release.tag, release.size, release.sha256
    );
    Ok((StatusCode::CREATED, Json(manifest(&st, &release))).into_response())
}

#[derive(Deserialize)]
struct Notes {
    name: String,
    notes: String,
}
async fn edit_notes(
    State(st): State<Arc<AppState>>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    Form(form): Form<Notes>,
) -> Result<Response> {
    st.admin.panel_auth(&headers)?;
    if form.name.trim().is_empty() || form.name.len() > 200 || form.notes.len() > MAX_TEXT {
        return Err(bad("Título o notas inválidos"));
    }
    let _lock = st.publish_lock.lock().await;
    let mut r = find_tag(&st, &tag)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Release no encontrado"))?;
    r.name = form.name;
    r.notes = form.notes;
    let dir = st.dir.join(tag);
    let temp = tempfile::NamedTempFile::new_in(&dir).map_err(storage)?;
    let mut file = tokio::fs::File::create(temp.path())
        .await
        .map_err(storage)?;
    file.write_all(&serde_json::to_vec_pretty(&r).map_err(storage)?)
        .await
        .map_err(storage)?;
    file.sync_all().await.map_err(storage)?;
    drop(file);
    tokio::fs::rename(temp.path(), dir.join("release.json"))
        .await
        .map_err(storage)?;
    Ok(Json(manifest(&st, &r)).into_response())
}

/// Sustituye o añade archivos de una release ya publicada (Windows, macOS o
/// Linux). A diferencia del modo «adjuntar», permite reemplazar un slot ya
/// ocupado por otro hash: es la vía para corregir un binario publicado.
async fn replace_files(
    State(st): State<Arc<AppState>>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    body: Multipart,
) -> Result<Response> {
    st.admin.panel_auth(&headers)?;
    let (fields, mut uploads, _temp) = read_multipart(st.clone(), body).await?;
    let mac_arch = fields.get("mac_arch").cloned().unwrap_or_default();
    if !mac_arch.is_empty() && !matches!(mac_arch.as_str(), "arm64" | "x64" | "universal") {
        return Err(bad("mac_arch inválido (arm64, x64 o universal)"));
    }
    let win = take_upload(&mut uploads, "asset");
    let mac_dmg = take_upload(&mut uploads, "asset_mac_dmg");
    let mac_app = take_upload(&mut uploads, "asset_mac_app");
    let linux = take_upload(&mut uploads, "asset_linux");
    if win.is_none() && mac_dmg.is_none() && mac_app.is_none() && linux.is_none() {
        return Err(bad("No se ha indicado ningún archivo"));
    }
    let _lock = st.publish_lock.lock().await;
    let dir = st.dir.join(&tag);
    let mut r = find_tag(&st, &tag)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Release no encontrado"))?;
    // Windows: el asset principal cambia de nombre, tamaño y hash.
    if let Some(u) = &win {
        let old = std::mem::take(&mut r.asset);
        tokio::fs::rename(&u.path, dir.join(&u.name)).await.map_err(storage)?;
        if old != u.name {
            let _ = tokio::fs::remove_file(dir.join(&old)).await;
        }
        r.asset = u.name.clone();
        r.size = u.size;
        r.sha256 = u.sha256.clone();
    }
    // macOS: se reemplazan solo los slots aportados; el resto se conserva.
    if mac_dmg.is_some() || mac_app.is_some() {
        let prev = r.mac.take();
        let old_dmg = prev.as_ref().and_then(|m| m.dmg.as_ref()).map(|f| f.name.clone());
        let old_app = prev.as_ref().and_then(|m| m.app.as_ref()).map(|f| f.name.clone());
        let arch = if mac_arch.is_empty() {
            prev.as_ref().map(|m| m.arch.clone()).unwrap_or_else(|| "universal".into())
        } else {
            mac_arch.clone()
        };
        let mut mac = crate::MacBuild { arch, dmg: None, app: None };
        if let Some(old) = &prev {
            if mac_dmg.is_none() {
                mac.dmg = old.dmg.clone();
            }
            if mac_app.is_none() {
                mac.app = old.app.clone();
            }
        }
        if let Some(u) = &mac_dmg {
            tokio::fs::rename(&u.path, dir.join(&u.name)).await.map_err(storage)?;
            if let Some(o) = old_dmg {
                if o != u.name {
                    let _ = tokio::fs::remove_file(dir.join(&o)).await;
                }
            }
            mac.dmg = Some(crate::FileInfo { name: u.name.clone(), size: u.size, sha256: u.sha256.clone() });
        }
        if let Some(u) = &mac_app {
            tokio::fs::rename(&u.path, dir.join(&u.name)).await.map_err(storage)?;
            if let Some(o) = old_app {
                if o != u.name {
                    let _ = tokio::fs::remove_file(dir.join(&o)).await;
                }
            }
            mac.app = Some(crate::FileInfo { name: u.name.clone(), size: u.size, sha256: u.sha256.clone() });
        }
        r.mac = Some(mac);
    }
    // Linux: un solo fichero, se sustituye el anterior si lo había.
    if let Some(u) = &linux {
        let old = r.linux.as_ref().map(|f| f.name.clone());
        tokio::fs::rename(&u.path, dir.join(&u.name)).await.map_err(storage)?;
        if let Some(o) = old {
            if o != u.name {
                let _ = tokio::fs::remove_file(dir.join(&o)).await;
            }
        }
        r.linux = Some(crate::FileInfo { name: u.name.clone(), size: u.size, sha256: u.sha256.clone() });
    }
    let tmp = tempfile::NamedTempFile::new_in(&dir).map_err(storage)?;
    let mut file = tokio::fs::File::create(tmp.path()).await.map_err(storage)?;
    file.write_all(&serde_json::to_vec_pretty(&r).map_err(storage)?).await.map_err(storage)?;
    file.sync_all().await.map_err(storage)?;
    drop(file);
    tokio::fs::rename(tmp.path(), dir.join("release.json"))
        .await
        .map_err(storage)?;
    println!("archivos reemplazados via=panel tag={}", r.tag);
    Ok(Json(manifest(&st, &r)).into_response())
}

/// Grupo «bzHarness Mini»: publica o sustituye los ficheros alojados en la web
/// (Windows .zip, Linux, macOS .dmg). No hay auto-update; sólo descarga manual.
/// A diferencia de la app de escritorio, no hay selector de arquitectura ni .app.
async fn mini_upload(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    mut body: Multipart,
) -> Result<Response> {
    st.admin.panel_auth(&headers)?;
    tokio::fs::create_dir_all(&st.dir).await.map_err(storage)?;
    let temp = tempfile::Builder::new()
        .prefix(".upload-")
        .tempdir_in(&st.dir)
        .map_err(storage)?;
    let mut version = String::new();
    let mut files: Vec<Upload> = Vec::new();
    while let Some(mut f) = body.next_field().await.map_err(multipart_error)? {
        let key = f.name().ok_or_else(|| bad("Campo sin nombre"))?.to_owned();
        if matches!(key.as_str(), "asset_windows" | "asset_linux" | "asset_macos") {
            if files.iter().any(|u| u.key == key) {
                return Err(bad("Un solo archivo por campo"));
            }
            let name = f.file_name().ok_or_else(|| bad("Falta nombre de archivo"))?.to_owned();
            if name.is_empty() {
                while f.chunk().await.map_err(multipart_error)?.is_some() {}
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if !crate::safe_name(&name) || name == "mini.json" {
                return Err(bad("Nombre de archivo inválido"));
            }
            let payload = temp.path().join(format!("payload-{key}"));
            let mut out = tokio::fs::File::create(&payload).await.map_err(storage)?;
            let mut sha = Sha256::new();
            let mut size = 0usize;
            while let Some(chunk) = f.chunk().await.map_err(multipart_error)? {
                size = size.checked_add(chunk.len()).ok_or((StatusCode::PAYLOAD_TOO_LARGE, "Subida demasiado grande"))?;
                if size > st.admin.max_upload {
                    return Err((StatusCode::PAYLOAD_TOO_LARGE, "Subida demasiado grande"));
                }
                sha.update(&chunk);
                out.write_all(&chunk).await.map_err(storage)?;
            }
            out.sync_all().await.map_err(storage)?;
            drop(out);
            match key.as_str() {
                "asset_windows" => {
                    if !lower.ends_with(".zip") { return Err(bad("El archivo de Windows debe ser .zip")); }
                    check_zip(&payload).await?;
                }
                "asset_linux" => check_linux(&payload, &name).await?,
                _ => {
                    if !lower.ends_with(".dmg") { return Err(bad("El archivo de macOS debe ser .dmg")); }
                    check_dmg(&payload).await?;
                }
            }
            files.push(Upload { key, name, size: size as u64, sha256: format!("{:x}", sha.finalize()), path: payload });
        } else if key == "version" {
            let mut content = Vec::new();
            while let Some(chunk) = f.chunk().await.map_err(multipart_error)? {
                if content.len() + chunk.len() > MAX_TEXT { return Err(bad("Campo demasiado largo")); }
                content.extend_from_slice(&chunk);
            }
            version = String::from_utf8(content).map_err(|_| bad("Texto no UTF-8"))?;
        } else {
            return Err(bad("Campo desconocido o duplicado"));
        }
    }
    if files.is_empty() {
        return Err(bad("No se ha indicado ningún archivo"));
    }
    if version.len() > 70 {
        return Err(bad("Versión demasiado larga"));
    }
    let _lock = st.publish_lock.lock().await;
    let dir = crate::mini_dir(&st);
    tokio::fs::create_dir_all(&dir).await.map_err(storage)?;
    // Conserva los slots que no se estén sustituyendo en esta subida.
    let mut r = crate::read_mini(&st).await.unwrap_or_default();
    for u in &files {
        let old = match u.key.as_str() {
            "asset_windows" => r.windows.as_ref().map(|f| f.name.clone()),
            "asset_linux" => r.linux.as_ref().map(|f| f.name.clone()),
            _ => r.macos.as_ref().map(|f| f.name.clone()),
        };
        tokio::fs::rename(&u.path, dir.join(&u.name)).await.map_err(storage)?;
        if let Some(o) = old {
            if o != u.name {
                let _ = tokio::fs::remove_file(dir.join(&o)).await;
            }
        }
        let fi = crate::FileInfo { name: u.name.clone(), size: u.size, sha256: u.sha256.clone() };
        match u.key.as_str() {
            "asset_windows" => r.windows = Some(fi),
            "asset_linux" => r.linux = Some(fi),
            _ => r.macos = Some(fi),
        }
    }
    if !version.trim().is_empty() {
        r.version = version.trim().to_string();
    }
    r.published_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let tmp = tempfile::NamedTempFile::new_in(&dir).map_err(storage)?;
    let mut file = tokio::fs::File::create(tmp.path()).await.map_err(storage)?;
    file.write_all(&serde_json::to_vec_pretty(&r).map_err(storage)?).await.map_err(storage)?;
    file.sync_all().await.map_err(storage)?;
    drop(file);
    tokio::fs::rename(tmp.path(), dir.join("mini.json"))
        .await
        .map_err(storage)?;
    println!("mini actualizado via=panel version={}", r.version);
    Ok(Json(serde_json::json!({ "ok": true, "version": r.version })).into_response())
}
