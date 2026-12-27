//! bzsite: la web de bzHarness (bzharness.javierbenzo.com) + el servicio de
//! actualizaciones. Lee los releases de un directorio (volumen) y los mantiene
//! sincronizados con el repo público `katobesto/bzHarness-release` (ver sync.rs).
//!
//!   GET /                      → página de producto (descarga del último release)
//!   GET /update/latest.json    → manifiesto del release más reciente (JSON, 60 s caché)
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
use std::{path::{Path as FsPath, PathBuf}, sync::Arc, time::{Duration, Instant}};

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
}

#[derive(Debug)]
struct AppState {
    dir: PathBuf,
    /// Caché del último release leído del disco (60 s): la app lo consulta a
    /// menudo y no queremos reescanear el volumen en cada petición.
    latest: std::sync::Mutex<Option<(Instant, Release)>>,
}

fn releases_dir() -> PathBuf {
    std::env::var("BZH_RELEASES_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("releases"))
}

async fn read_release(path: &FsPath) -> Option<Release> {
    let data = tokio::fs::read_to_string(path).await.ok()?;
    let r: Release = serde_json::from_str(&data).ok()?;
    // Solo sirve si el asset existe en disco: un manifiesto huérfano no debe
    // anunciar una descarga rota.
    if !path.with_file_name(&r.asset).is_file() { return None; }
    Some(r)
}

async fn list_releases(st: &AppState) -> Vec<Release> {
    let mut out = Vec::new();
    let mut entries = match tokio::fs::read_dir(&st.dir).await { Ok(e) => e, Err(_) => return out };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if let Ok(ft) = entry.file_type().await {
            if ft.is_dir() {
                if let Some(r) = read_release(&entry.path().join("release.json")).await { out.push(r); }
            }
        }
    }
    // Más reciente primero (por fecha ISO, luego por nombre).
    out.sort_by(|a, b| b.published_at.cmp(&a.published_at).then(b.tag.cmp(&a.tag)));
    out
}

async fn latest(st: &AppState) -> Option<Release> {
    if let Ok(g) = st.latest.lock() {
        if let Some((t, r)) = g.as_ref() { if t.elapsed() < Duration::from_secs(60) { return Some(r.clone()); } }
    }
    let r = list_releases(st).await.into_iter().find(|r| !r.prerelease)?;
    if let Ok(mut g) = st.latest.lock() { *g = Some((Instant::now(), r.clone())); }
    Some(r)
}

async fn find_tag(st: &AppState, tag: &str) -> Option<Release> {
    let p = st.dir.join(tag);
    if !p.is_dir() { return None; }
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
        Some(r) => Json(manifest(&st, &r)).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "no hay releases publicados"}))).into_response(),
    }
}

/// Manifiesto que consume el auto-update del escritorio: el mismo formato que
/// devolvía `rs/update.rs` desde GitHub, pero con el asset ya servido por este host.
fn manifest(st: &AppState, r: &Release) -> serde_json::Value {
    serde_json::json!({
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
    })
}

fn host(_st: &AppState) -> String {
    // Base pública del servicio. Se puede fijar con BZH_PUBLIC_BASE (sin barra final).
    std::env::var("BZH_PUBLIC_BASE").unwrap_or_else(|_| "https://bzharness.javierbenzo.com".into()).trim_end_matches('/').to_string()
}

mod sync;

mod site;

async fn download(AxumState(st): AxumState<Arc<AppState>>, Path(tag): Path<String>) -> Response {
    let r = match find_tag(&st, &tag).await {
        Some(r) => r,
        None => return (StatusCode::NOT_FOUND, "release no encontrado").into_response(),
    };
    let path = st.dir.join(&tag).join(&r.asset);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "asset no disponible").into_response(),
    };
    let body = Body::from(bytes);
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, r.size.to_string())
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", r.asset))
        .header(header::CACHE_CONTROL, "public, max-age=3600")
        .body(body)
        .unwrap()
}

async fn release_page(AxumState(st): AxumState<Arc<AppState>>, Path(tag): Path<String>) -> impl IntoResponse {
    match find_tag(&st, &tag).await {
        Some(r) => Html(site::release_page(&r)).into_response(),
        None => (StatusCode::NOT_FOUND, Html("<h1>Release no encontrado</h1>")).into_response(),
    }
}

async fn index(AxumState(st): AxumState<Arc<AppState>>) -> impl IntoResponse {
    let all = list_releases(&st).await;
    Html(site::landing(all.first(), &all)).into_response()
}

async fn health() -> impl IntoResponse { Json(serde_json::json!({"ok": true})) }

#[tokio::main]
async fn main() {
    if std::env::var("BZH_SYNC_SECONDS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(300) > 0 {
        tokio::spawn(sync::run_loop());
    }
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let st = Arc::new(AppState { dir: releases_dir(), latest: std::sync::Mutex::new(None) });
    let app = Router::new()
        .route("/", get(index))
        .route("/update/latest.json", get(latest_json))
        .route("/update/{tag}", get(release_page))
        .route("/update/download/{tag}", get(download))
        .route("/health", get(health))
        .with_state(st);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.expect("puerto ocupado");
    println!("bzsite escuchando en http://0.0.0.0:{port} (releases en {})", std::env::var("BZH_RELEASES_DIR").unwrap_or_else(|_| "releases".into()));
    axum::serve(listener, app).await.expect("servidor detenido");
}