//! bzsite: la web de bzHarness (bzharness.javierbenzo.com) + el servicio de
//! actualizaciones. Lee los releases de un directorio (volumen) y los mantiene
//! sincronizados con el repo público `katobesto/bzHarness-release` (ver sync.rs).
//!
//!   GET /                      → página de producto (descarga del último release)
//!   GET /mini                  → página de bzHarness Mini (terminal)
//!   GET /mini/download/<so>    → ejecutable de Mini (windows, linux, macos, macos-arm64, macos-x64)
//!   GET /update/latest.json    → manifiesto del release más reciente (JSON, sin caché tras publicar)
//!   GET /update/<tag>          → página de un release concreto
//!   GET /update/download/<tag> → el .exe del release (streaming desde disco)
//!   GET /health                → {"ok":true}
//!
//! El directorio de releases se fija con `BZH_RELEASES_DIR` (default `./releases`).
//! Cada release es una subcarpeta `releases/<tag>/` con:
//!   - `release.json` (tag, nombre, fecha, commit, tamaño, sha256, notas)
//!   - el `.exe` (el nombre que ponga `release.json` en `asset`)
//! La app de escritorio consulta `latest.json` antes que GitHub, así el dominio
//! propio es la fuente principal y GitHub queda como respaldo.

use axum::{
    body::Body,
    extract::{Path, Query, State as AxumState},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{path::{Path as FsPath, PathBuf}, sync::Arc};

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Release {
    tag: String,
    name: String,
    published_at: String,
    commit: String,
    asset: String,
    size: u64,
    sha256: String,
    notes: String,
    #[serde(default)]
    prerelease: bool,
    /// Compilación de macOS (opcional): se adjunta después de publicar la de Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mac: Option<MacBuild>,
    /// Compilación de Linux (opcional): .AppImage, .deb, .tar.gz o binario portable.
    /// Un solo fichero: en Linux no hay auto-update, solo descarga manual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linux: Option<FileInfo>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct FileInfo { name: String, size: u64, sha256: String }

/// `dmg` = instalable (descarga manual); `app` = `.app.tar.gz` que usa el auto-update.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct MacBuild {
    /// arm64 | x64 | universal
    arch: String,
    #[serde(default)]
    dmg: Option<FileInfo>,
    #[serde(default)]
    app: Option<FileInfo>,
}

impl MacBuild {
    fn file(&self, kind: &str) -> Option<&FileInfo> {
        match kind { "mac-dmg" => self.dmg.as_ref(), "mac-app" => self.app.as_ref(), _ => None }
    }
}

struct AppState {
    dir: PathBuf,
    admin: admin::Admin,
    publish_lock: tokio::sync::Mutex<()>,
}

fn releases_dir() -> PathBuf {
    std::env::var("BZH_RELEASES_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("releases"))
}

/// Carpeta de la página de producto (capturas y estáticos), junto al ejecutable.
fn web_dir() -> PathBuf {
    std::env::var("BZH_WEB_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("web"))
}

fn safe_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 180 && !s.starts_with('.') && !s.contains("..")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

async fn read_release(path: &FsPath) -> Option<Release> {
    let data = tokio::fs::read_to_string(path).await.ok()?;
    let r: Release = serde_json::from_str(&data).ok()?;
    // Solo sirve si el asset existe en disco: un manifiesto huérfano no debe
    // anunciar una descarga rota.
    if !safe_name(&r.tag) || !safe_name(&r.asset) || !r.asset.to_ascii_lowercase().ends_with(".exe")
        || path.parent()?.file_name()?.to_str()? != r.tag { return None; }
    let metadata = tokio::fs::symlink_metadata(path.with_file_name(&r.asset)).await.ok()?;
    if !metadata.is_file() || metadata.len() != r.size { return None; }
    let mut r = r;
    if let Some(mac) = r.mac.as_mut() {
        let dir = path.parent()?;
        for slot in [&mut mac.dmg, &mut mac.app] {
            let ok = match slot.as_ref() {
                Some(f) => safe_name(&f.name) && tokio::fs::symlink_metadata(dir.join(&f.name)).await
                    .map(|m| m.is_file() && m.len() == f.size).unwrap_or(false),
                None => true,
            };
            if !ok { *slot = None; }
        }
        if mac.dmg.is_none() && mac.app.is_none() { r.mac = None; }
    }
    // El asset de Linux, si lo hay, también debe existir en disco con su tamaño.
    let linux_ok = match r.linux.as_ref() {
        Some(l) => {
            let dir = path.parent()?;
            safe_name(&l.name) && tokio::fs::symlink_metadata(dir.join(&l.name)).await
                .map(|m| m.is_file() && m.len() == l.size).unwrap_or(false)
        }
        None => true,
    };
    if !linux_ok { r.linux = None; }
    Some(r)
}

async fn list_releases(st: &AppState) -> Vec<Release> {
    let mut out = Vec::new();
    let mut entries = match tokio::fs::read_dir(&st.dir).await { Ok(e) => e, Err(_) => return out };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if let Ok(ft) = entry.file_type().await {
            if ft.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
                if let Some(r) = read_release(&entry.path().join("release.json")).await { out.push(r); }
            }
        }
    }
    // Más reciente primero (por fecha ISO, luego por nombre).
    out.sort_by(|a, b| {
        let a_date = chrono::DateTime::parse_from_rfc3339(&a.published_at).ok();
        let b_date = chrono::DateTime::parse_from_rfc3339(&b.published_at).ok();
        b_date.cmp(&a_date).then(b.published_at.cmp(&a.published_at)).then(b.tag.cmp(&a.tag))
    });
    out
}

async fn latest(st: &AppState) -> Option<Release> {
    // Un volumen pequeño y publicación atómica: sin caché obsoleta al publicar.
    list_releases(st).await.into_iter().find(|r| !r.prerelease)
}

async fn find_tag(st: &AppState, tag: &str) -> Option<Release> {
    if !safe_name(tag) { return None; }
    let p = st.dir.join(tag);
    if !tokio::fs::symlink_metadata(&p).await.ok()?.is_dir() { return None; }
    let r = read_release(&p.join("release.json")).await?;
    // El asset solo puede ser un fichero junto al manifiesto: sin subrutas ni «..».
    let asset = r.asset.split('/').last().unwrap_or(&r.asset).to_string();
    if asset.is_empty() || asset != r.asset || !p.join(&asset).is_file() { return None; }
    Some(r)
}

#[derive(Deserialize)]
struct ForceQuery { #[allow(dead_code)] force: Option<String> }

async fn latest_json(AxumState(st): AxumState<Arc<AppState>>, _q: Query<ForceQuery>) -> impl IntoResponse {
    match latest(&st).await {
        Some(r) => ([(header::CACHE_CONTROL, "no-store")], Json(manifest(&st, &r))).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "no hay releases publicados"}))).into_response(),
    }
}

/// Manifiesto que consume el auto-update del escritorio: el mismo formato que
/// devolvía `rs/update.rs` desde GitHub, pero con el asset ya servido por este host.
fn manifest(st: &AppState, r: &Release) -> serde_json::Value {
    let mac = r.mac.as_ref().map(|m| {
        let f = |kind: &str| m.file(kind).map(|f| serde_json::json!({
            "name": f.name, "size": f.size, "sha256": f.sha256,
            "url": format!("{}/update/download/{}/{}", host(st), r.tag, kind),
        }));
        serde_json::json!({"arch": m.arch, "dmg": f("mac-dmg"), "app": f("mac-app")})
    });
    let mut out = serde_json::json!({
        "tag": r.tag,
        "name": r.name,
        "notes": r.notes,
        "publishedAt": r.published_at,
        "asset": {
            "name": r.asset,
            "url": format!("{}/update/download/{}", host(st), r.tag),
            "size": r.size,
            "sha256": r.sha256,
        },
        "repo": "bzsite",
        "source": "https://bzharness.javierbenzo.com",
    });
    if let Some(m) = mac { out["mac"] = m; }
    if let Some(l) = r.linux.as_ref() {
        out["linux"] = serde_json::json!({
            "name": l.name, "size": l.size, "sha256": l.sha256,
            "url": format!("{}/update/download/{}/linux", host(st), r.tag),
        });
    }
    out
}

fn host(_st: &AppState) -> String {
    // Base pública del servicio. Se puede fijar con BZH_PUBLIC_BASE (sin barra final).
    std::env::var("BZH_PUBLIC_BASE").unwrap_or_else(|_| "https://bzharness.javierbenzo.com".into()).trim_end_matches('/').to_string()
}

async fn download(AxumState(st): AxumState<Arc<AppState>>, Path(tag): Path<String>) -> Response {
    download_kind(st, tag, "win".into()).await
}

async fn download_kind_route(AxumState(st): AxumState<Arc<AppState>>, Path((tag, kind)): Path<(String, String)>) -> Response {
    download_kind(st, tag, kind).await
}

async fn download_kind(st: Arc<AppState>, tag: String, kind: String) -> Response {
    let r = match find_tag(&st, &tag).await {
        Some(r) => r,
        None => return (StatusCode::NOT_FOUND, "release no encontrado").into_response(),
    };
    let (fname, fsize) = match kind.as_str() {
        "win" => (r.asset.clone(), r.size),
        "linux" => match r.linux.as_ref() {
            Some(f) => (f.name.clone(), f.size),
            None => return (StatusCode::NOT_FOUND, "descarga no disponible para esa plataforma").into_response(),
        },
        k => match r.mac.as_ref().and_then(|m| m.file(k)) {
            Some(f) => (f.name.clone(), f.size),
            None => return (StatusCode::NOT_FOUND, "descarga no disponible para esa plataforma").into_response(),
        },
    };
    let path = st.dir.join(&tag).join(&fname);
    let file = match tokio::fs::File::open(&path).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "asset no disponible").into_response(),
    };
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(file));
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, fsize.to_string())
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", fname))
        .header(header::CACHE_CONTROL, "public, max-age=3600")
        .body(body)
        .unwrap()
}

mod sync;
mod admin;

async fn release_page(AxumState(st): AxumState<Arc<AppState>>, Path(tag): Path<String>) -> impl IntoResponse {
    match find_tag(&st, &tag).await {
        Some(r) => Html(release_html(&r)).into_response(),
        None => (StatusCode::NOT_FOUND, Html("<h1>Release no encontrado</h1>")).into_response(),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\'', "&#39;").replace('"', "&quot;")
}

fn size_label(size: u64) -> String {
    if size < 1024 * 1024 { format!("{} KiB", size / 1024) } else { format!("{:.1} MiB", size as f64 / 1024.0 / 1024.0) }
}
fn version_label(tag: &str) -> &str {
    let tag = tag.strip_prefix("rust-").unwrap_or(tag);
    match tag.rsplit_once('-') {
        Some((version, commit)) if commit.len() == 7 && commit.bytes().all(|b| b.is_ascii_hexdigit()) => version,
        _ => tag,
    }
}
fn date_label(date: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(date)
        .map(|d| d.format("%d/%m/%Y").to_string())
        .unwrap_or_else(|_| date.to_owned())
}
const DOWNLOAD_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" aria-hidden="true"><path d="M12 3v12m-5-5 5 5 5-5M4 16v5h16v-5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;
const SITE_CSS: &str = include_str!("site.css");
const PAGE_HTML: &str = include_str!("landing.html");
const MINI_HTML: &str = include_str!("mini.html");
const BRAND_LOGO: &str = r#"<img class="brand-logo" src="/assets/icon.png?v=1" alt="" width="28" height="28">"#;

/// Botones de descarga por sistema operativo de un release: Windows siempre,
/// macOS si trae .dmg y Linux si trae compilación. Los que no existen no se anuncian.
fn download_buttons(r: &Release) -> String {
    let mut s = format!(r#"<a class="button" href="/update/download/{tag}" download>{icon} Descargar para Windows</a>"#,
        tag = esc(&r.tag), icon = DOWNLOAD_ICON);
    if let Some((m, d)) = r.mac.as_ref().and_then(|m| m.dmg.as_ref().map(|d| (m, d))) {
        s.push_str(&format!(r#"<a class="button" href="/update/download/{tag}/mac-dmg" download>{icon} Descargar para macOS ({arch}, {size})</a>"#,
            tag = esc(&r.tag), icon = DOWNLOAD_ICON, arch = esc(&m.arch), size = size_label(d.size)));
    }
    if let Some(l) = r.linux.as_ref() {
        s.push_str(&format!(r#"<a class="button" href="/update/download/{tag}/linux" download>{icon} Descargar para Linux ({size})</a>"#,
            tag = esc(&r.tag), icon = DOWNLOAD_ICON, size = size_label(l.size)));
    }
    s
}

/// Sistemas operativos para los que este release tiene descarga, p. ej. «Windows x64 · macOS · Linux».
fn platform_summary(r: &Release) -> String {
    let mut parts = vec!["Windows x64".to_string()];
    if r.mac.is_some() { parts.push("macOS".to_string()); }
    if r.linux.is_some() { parts.push("Linux".to_string()); }
    parts.join(" · ")
}

fn release_html(r: &Release) -> String {
    let status = if r.prerelease { "VERSIÓN PRELIMINAR" } else { "VERSIÓN ESTABLE" };
    let hash = if r.sha256.is_empty() { "No disponible".to_string() } else { esc(&r.sha256) };
    format!(r##"<!doctype html><html lang="es"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="theme-color" content="#0b1011"><link rel="icon" type="image/png" href="/assets/icon.png?v=1"><title>{name} · bzHarness</title><style>{css}</style></head>
<body><header class="site-header"><div class="shell nav"><a class="brand footer-brand" href="/" aria-label="bzHarness, inicio">{logo}bz<span class="brand-harness">Harness</span></a><a class="nav-action" href="/">← Inicio</a></div></header>
<main class="shell release-layout"><p class="eyebrow"><span>RELEASE</span> / {status}</p><h1>{name}</h1><p class="release-meta">{date} · commit <code>{commit}</code></p>
<section class="latest-release"><div class="release-top"><span class="status"><span class="signal"></span> {status}</span><span>{platforms}</span></div><h3>{tag}</h3><p class="release-meta">{asset} · {size}</p><div class="release-actions">{buttons}</div><p class="hash">SHA-256: <code>{hash}</code></p></section>
<h2>Notas de la versión</h2><pre>{notes}</pre></main><footer class="shell footer"><div><a class="brand footer-brand" href="/" aria-label="bzHarness, inicio">{logo}bz<span class="brand-harness">Harness</span></a><p>Ligero, local y directo.</p></div><p>Un proyecto de Benzo</p></footer></body></html>"##,
        css=SITE_CSS, logo=BRAND_LOGO, name=esc(&r.name), tag=esc(&r.tag), date=esc(&date_label(&r.published_at)), status=status,
        commit=esc(&r.commit), asset=esc(&r.asset), size=size_label(r.size), hash=hash, notes=esc(&r.notes), buttons=download_buttons(r), platforms=esc(&platform_summary(r)))
}

async fn index(AxumState(st): AxumState<Arc<AppState>>) -> impl IntoResponse {
    // La descarga pública solo anuncia la última versión estable; el historial
    // completo queda en el panel de administración como referencia.
    let latest = list_releases(&st).await.into_iter().find(|r| !r.prerelease);
    let (primary, meta, current) = match latest {
        Some(r) => (
            download_buttons(&r),
            format!("{} · {} · {}", esc(version_label(&r.tag)), platform_summary(&r), size_label(r.size)),
            format!(r#"<section class="latest-release" aria-label="Última versión estable"><div class="release-top"><span class="status"><span class="signal"></span> ÚLTIMA ESTABLE</span><span>{date}</span></div><h3>{version}</h3><p class="release-meta">{tag} · {platforms} · {size}</p><div class="release-actions">{buttons}<a class="text-link" href="/update/{tag}">Notas de versión <span aria-hidden="true">→</span></a></div></section>"#,
                date = esc(&date_label(&r.published_at)), version = esc(version_label(&r.tag)), tag = esc(&r.tag),
                platforms = esc(&platform_summary(&r)), size = size_label(r.size), buttons = download_buttons(&r))
        ),
        None => (
            r##"<a class="button" href="#releases">Ver versiones disponibles</a>"##.to_string(),
            "Windows x64 · Portable".to_string(),
            r#"<section class="latest-release"><div class="release-top">DESCARGAS</div><h3>Sin versión estable todavía.</h3><p class="release-meta">Todavía no hay versiones publicadas.</p></section>"#.to_string()
        ),
    };
    let html = PAGE_HTML.replace("/* SITE_CSS */", SITE_CSS)
        .replace("<!--PRIMARY_ACTION-->", &primary)
        .replace("<!--BUILD_META-->", &meta)
        .replace("<!--LATEST_RELEASE-->", &current);
    ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response()
}

/// Página de bzHarness Mini (la versión de terminal). No lee el volumen ni
/// interviene en el auto-update de la app de escritorio.
async fn mini_page() -> impl IntoResponse {
    Html(MINI_HTML.replace("/* SITE_CSS */", SITE_CSS))
}

/// Ejecutables de Mini. Van dentro de la imagen (carpeta `mini/` del repo), no en
/// el volumen: así `/update/latest.json` nunca puede anunciarlos.
///
/// Clave = plataforma de la URL; valor = fichero servido. macOS trae dos
/// arquitecturas porque un binario de pkg no se puede fusionar en universal
/// (`lipo` le rompe el payload embebido y deja de arrancar): `macos` es el alias
/// de Apple Silicon, el caso habitual, y `macos-x64` es para Mac con Intel.
const MINI_FILES: &[(&str, &str)] = &[
    ("windows", "bzharness-mini-0.1.1-windows-x64.zip"),
    ("linux", "bzharness-mini-0.1.1-linux-x64.tar.gz"),
    ("macos", "bzharness-mini-0.1.0-macos-arm64.dmg"),
    ("macos-arm64", "bzharness-mini-0.1.0-macos-arm64.dmg"),
    ("macos-x64", "bzharness-mini-0.1.0-macos-x64.dmg"),
];

fn mini_file(platform: &str) -> Option<&'static str> {
    let wanted = platform.trim().to_ascii_lowercase();
    MINI_FILES.iter().find(|(p, _)| *p == wanted).map(|(_, file)| *file)
}

async fn mini_download(Path(platform): Path<String>) -> Response {
    let Some(name) = mini_file(&platform) else {
        return (StatusCode::NOT_FOUND, "descarga no disponible para esa plataforma").into_response();
    };
    let Ok(file) = tokio::fs::File::open(web_dir().join("mini").join(name)).await else {
        return (StatusCode::NOT_FOUND, "descarga no disponible").into_response();
    };
    let Ok(metadata) = file.metadata().await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "descarga no disponible").into_response();
    };
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, metadata.len())
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(tokio_util::io::ReaderStream::new(file)))
        .unwrap()
}

async fn health() -> impl IntoResponse { Json(serde_json::json!({"ok": true})) }

/// Sirve un archivo estático de la carpeta `web/` (capturas de la página de producto).
/// Solo permite nombres simples (sin `/` ni `..`) para no escapar del directorio.
async fn asset_file(Path(name): Path<String>) -> impl IntoResponse {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") || !name.ends_with(".png") {
        return (StatusCode::NOT_FOUND, "no encontrado").into_response();
    }
    let path = web_dir().join("assets").join(name);
    match std::fs::read(&path) {
        Ok(bytes) => Response::builder()
            .header(header::CONTENT_TYPE, "image/png")
            .header(header::CACHE_CONTROL, "public, max-age=86400")
            .body(Body::from(bytes))
            .unwrap()
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "no encontrado").into_response(),
    }
}

fn app(st: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/mini", get(mini_page))
        .route("/mini/download/{platform}", get(mini_download))
        .route("/assets/{file}", get(asset_file))
        .route("/update/latest.json", get(latest_json))
        .route("/update/{tag}", get(release_page))
        .route("/update/download/{tag}", get(download))
        .route("/update/download/{tag}/{kind}", get(download_kind_route))
        .route("/health", get(health))
        .merge(admin::routes(st.admin.max_upload))
        .with_state(st)
}

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("--hash-password") {
        admin::hash_password();
        return;
    }
    let admin = admin::Admin::from_env();
    // Activar publicación directa excluye la escritura del mirror legacy.
    let sync_seconds = std::env::var("BZH_SYNC_SECONDS").ok()
        .and_then(|v| v.parse::<u64>().ok()).unwrap_or(300);
    if !admin.enabled() && sync_seconds > 0 {
        println!("Modo legacy: sincronización con GitHub cada {sync_seconds}s");
        tokio::spawn(sync::run_loop());
    } else {
        println!("Sin sincronización periódica con GitHub");
    }
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let st = Arc::new(AppState { dir: releases_dir(), admin, publish_lock: tokio::sync::Mutex::new(()) });
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.expect("puerto ocupado");
    println!("bzsite escuchando en http://0.0.0.0:{port}");
    axum::serve(listener, app(st)).await.expect("servidor detenido");
}
