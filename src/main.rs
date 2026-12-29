//! bzsite: la web de bzHarness (bzharness.javierbenzo.com) + el servicio de
//! actualizaciones. Lee los releases de un directorio (volumen) y los mantiene
//! sincronizados con el repo público `katobesto/bzHarness-release` (ver sync.rs).
//!
//!   GET /                      → página de producto (descarga del último release)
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

async fn download(AxumState(st): AxumState<Arc<AppState>>, Path(tag): Path<String>) -> Response {
    let r = match find_tag(&st, &tag).await {
        Some(r) => r,
        None => return (StatusCode::NOT_FOUND, "release no encontrado").into_response(),
    };
    let path = st.dir.join(&tag).join(&r.asset);
    let file = match tokio::fs::File::open(&path).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "asset no disponible").into_response(),
    };
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(file));
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, r.size.to_string())
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", r.asset))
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

fn release_html(r: &Release) -> String {
    let size = if r.size < 1024 * 1024 { format!("{} KiB", r.size / 1024) } else { format!("{:.1} MiB", r.size as f64 / 1024.0 / 1024.0) };
    format!(r##"<!doctype html><html lang="es"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{name} · bzHarness</title>
<style>
:root{{--bg:#07090a;--panel:#0e1415;--ink:#edf3ef;--ink-soft:#9baba7;--ink-faint:#63736f;--line:#1b2627;--accent:#4fa99b;--accent-soft:rgba(79,169,155,.12);--sans:"Bahnschrift","Avenir Next","Trebuchet MS",system-ui,sans-serif;--mono:ui-monospace,"Cascadia Code",Consolas,monospace}}
*{{box-sizing:border-box}}
body{{margin:0;background:var(--bg);color:var(--ink);font-family:var(--sans);font-size:16px;line-height:1.6}}
.wrap{{max-width:820px;margin:0 auto;padding:0 24px}}
header{{position:sticky;top:0;background:rgba(7,9,10,.82);backdrop-filter:blur(10px);border-bottom:1px solid #131b1c}}
.bar{{display:flex;align-items:center;justify-content:space-between;height:60px}}
.brand{{font-weight:700;font-size:19px}}.brand .bz{{color:var(--accent)}}
a{{color:var(--accent);text-decoration:none}}a:hover{{text-decoration:underline}}
code{{font-family:var(--mono);font-size:.86em;background:#101718;border:1px solid var(--line);border-radius:5px;padding:.08em .38em;color:#cfe3dd}}
h1{{font-size:32px;margin:34px 0 8px}}
.btn{{display:inline-flex;align-items:center;gap:9px;padding:12px 20px;border-radius:11px;font-weight:600;font-size:15px;background:linear-gradient(180deg,#1d6f62,#175a50);color:#eafff9;box-shadow:0 8px 28px rgba(27,98,88,.4)}}
.btn:hover{{filter:brightness(1.08);text-decoration:none}}
pre{{white-space:pre-wrap;overflow-wrap:anywhere;background:var(--panel);border:1px solid var(--line);border-radius:12px;padding:16px}}
footer{{border-top:1px solid #131b1c;padding:26px 0 36px;color:var(--ink-faint);font-size:13.5px;margin-top:40px}}
</style></head><body>
<header><div class="wrap bar"><div class="brand"><span class="bz">bz</span>Harness</div><a href="/">← bzHarness</a></div></header>
<main class="wrap">
<h1>{name}</h1>
<p style="color:var(--ink-soft)"><code>{tag}</code> · {published_at} · commit <code>{commit}</code></p>
<p><a class="btn" href="/update/download/{tag}" download>↓ Descargar {asset}</a></p>
<p style="color:var(--ink-faint);font-size:13.5px">{size} · SHA-256 <code>{sha256}</code></p>
<h2 style="margin-top:30px;font-size:20px">Notas</h2>
<pre>{notes}</pre>
</main>
<footer><div class="wrap"><span>bzHarness · La potencia de lo simple</span></div></footer>
</body></html>"##,
        name = esc(&r.name), tag = esc(&r.tag), published_at = esc(&r.published_at),
        commit = esc(&r.commit), asset = esc(&r.asset), size = size,
        sha256 = esc(&r.sha256), notes = esc(&r.notes))
}

/// Página de producto de bzHarness (la sirve GET /). Constante: no lleva valores
/// interpolados, así el CSS con llaves simples no se confunde con placeholders.
const PAGE_HTML: &str = r##"<!doctype html><html lang="es"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>bzHarness · La potencia de lo simple</title>
<meta name="description" content="bzHarness: harness local de agentes LLM. Un único ejecutable, herramientas justas y un navegador integrado con sesión persistente.">
<style>
:root{
  --bg:#07090a; --panel:#0e1415; --ink:#edf3ef; --ink-soft:#9baba7; --ink-faint:#63736f;
  --line:#1b2627; --line-soft:#131b1c;
  --accent:#4fa99b; --accent-strong:#1b6258; --accent-soft:rgba(79,169,155,.12);
  --sans:"Bahnschrift","Avenir Next","Trebuchet MS",system-ui,sans-serif;
  --mono:ui-monospace,"Cascadia Code",Consolas,monospace;
  --maxw:1120px;
}
*{box-sizing:border-box}
html{scroll-behavior:smooth}
body{margin:0;background:var(--bg);color:var(--ink);font-family:var(--sans);font-size:16px;line-height:1.6;-webkit-font-smoothing:antialiased}
.wrap{max-width:var(--maxw);margin:0 auto;padding:0 24px}
a{color:var(--accent);text-decoration:none}
a:hover{text-decoration:underline}
code{font-family:var(--mono);font-size:.86em;background:#101718;border:1px solid var(--line);border-radius:5px;padding:.08em .38em;color:#cfe3dd}

/* Encabezado */
header{position:sticky;top:0;z-index:20;background:rgba(7,9,10,.82);backdrop-filter:blur(10px);border-bottom:1px solid var(--line-soft)}
.bar{display:flex;align-items:center;justify-content:space-between;height:60px}
.brand{display:flex;align-items:baseline;gap:2px;font-weight:700;font-size:19px;letter-spacing:.01em}
.brand .bz{color:var(--accent)}
.brand .by{margin-left:8px;font-size:11px;font-weight:600;color:var(--ink-faint);letter-spacing:.08em;text-transform:uppercase}
.nav{display:flex;gap:22px;font-size:14px;color:var(--ink-soft)}
.nav a{color:inherit}
.nav a:hover{color:var(--ink);text-decoration:none}

/* Hero */
.hero{padding:72px 0 56px;text-align:center}
.eyebrow{display:inline-block;font-size:12px;font-weight:700;letter-spacing:.14em;text-transform:uppercase;color:var(--accent);background:var(--accent-soft);border:1px solid rgba(79,169,155,.25);border-radius:99px;padding:6px 14px;margin-bottom:22px}
h1{font-size:clamp(34px,5.4vw,58px);line-height:1.06;margin:0 0 18px;font-weight:700;letter-spacing:-.01em}
h1 .grad{background:linear-gradient(120deg,#7fd0c2,#4fa99b 55%,#2c7a6d);-webkit-background-clip:text;background-clip:text;color:transparent}
.lede{max-width:640px;margin:0 auto 30px;font-size:18px;color:var(--ink-soft)}
.cta{display:flex;gap:14px;justify-content:center;flex-wrap:wrap}
.btn{display:inline-flex;align-items:center;gap:9px;padding:13px 22px;border-radius:11px;font-weight:600;font-size:15px;border:1px solid transparent;cursor:pointer}
.btn.primary{background:linear-gradient(180deg,#1d6f62,#175a50);color:#eafff9;box-shadow:0 8px 28px rgba(27,98,88,.4)}
.btn.primary:hover{filter:brightness(1.08);text-decoration:none}
.btn.ghost{border-color:var(--line);color:var(--ink);background:#0d1314}
.btn.ghost:hover{border-color:var(--accent);text-decoration:none}
.meta{margin-top:16px;font-size:13px;color:var(--ink-faint)}

/* Captura principal */
.hero-shot{margin:44px auto 0;max-width:980px}
.hero-shot img{display:block;width:100%;height:auto;border-radius:16px}

/* Secciones */
section{padding:56px 0}
.sec-title{font-size:clamp(24px,3.4vw,34px);font-weight:700;margin:0 0 10px;letter-spacing:-.01em}
.sec-sub{color:var(--ink-soft);max-width:620px;margin:0 0 34px}
.grid{display:grid;grid-template-columns:repeat(3,1fr);gap:18px}
.card{background:linear-gradient(180deg,#0f1617,#0b1112);border:1px solid var(--line);border-radius:14px;padding:22px}
.card h3{margin:0 0 8px;font-size:17px}
.card p{margin:0;color:var(--ink-soft);font-size:14.5px}
.card .ico{width:38px;height:38px;border-radius:10px;display:grid;place-items:center;background:var(--accent-soft);border:1px solid rgba(79,169,155,.25);color:var(--accent);margin-bottom:14px}
.card .ico svg{width:20px;height:20px}

/* Bloque con captura lateral */
.split{display:grid;grid-template-columns:1.05fr .95fr;gap:40px;align-items:center}
.split .shot img{display:block;width:100%;height:auto;border-radius:14px}
.split ul{margin:14px 0 0;padding:0;list-style:none}
.split li{display:flex;gap:10px;align-items:flex-start;margin:10px 0;color:var(--ink-soft);font-size:15px}
.split li svg{flex:0 0 18px;width:18px;height:18px;color:var(--accent);margin-top:3px}

/* Releases */
.releases{border-top:1px solid var(--line-soft)}
.rel{display:flex;align-items:center;justify-content:space-between;gap:16px;padding:16px 0;border-bottom:1px solid var(--line-soft);flex-wrap:wrap}
.rel .tag{font-family:var(--mono);font-size:13px;color:var(--ink)}
.rel .date{color:var(--ink-faint);font-size:13px}
.rel .dl{font-size:14px;font-weight:600}

footer{border-top:1px solid var(--line-soft);padding:34px 0;color:var(--ink-faint);font-size:13.5px}
footer .wrap{display:flex;justify-content:space-between;gap:16px;flex-wrap:wrap}

@media (max-width:860px){
  .grid{grid-template-columns:1fr}
  .split{grid-template-columns:1fr;gap:26px}
  .nav{display:none}
  .hero{padding:48px 0 40px}
}
</style></head><body>
<header><div class="wrap bar">
  <div class="brand"><span class="bz">bz</span>Harness<span class="by">by Benzo</span></div>
  <nav class="nav"><a href="#que-es">Qué es</a><a href="#navegador">Navegador</a><a href="#simple">Simple</a><a href="#releases">Releases</a></nav>
</div></header>

<div class="wrap hero">
  <span class="eyebrow">Harness local de agentes LLM</span>
  <h1>La potencia de <span class="grad">lo simple</span></h1>
  <p class="lede">bzHarness es un único ejecutable —sin Node, sin Electron— con la interfaz justa y las herramientas necesarias para trabajar con un agente LLM. Sin capas de más.</p>
  <div class="cta">
    <a class="btn primary" href="#releases">Descargar para Windows</a>
    <a class="btn ghost" href="#que-es">Ver de qué va</a>
  </div>
  <p class="meta">Portable · auto-actualización · memoria entre sesiones</p>
</div>

<div class="wrap hero-shot">
  <img src="/assets/hero.png?v=3" alt="bzHarness: el chat del agente junto al navegador integrado" loading="eager" width="1292" height="932">
</div>

<section id="que-es"><div class="wrap">
  <h2 class="sec-title">Herramientas justas, no un arsenal</h2>
  <p class="sec-sub">Cada capacidad existe porque resuelve un problema real. El resto se queda fuera: así la interfaz se entiende a la primera y el agente no se pierde entre opciones.</p>
  <div class="grid">
    <div class="card"><div class="ico"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2 3 14h7l-1 8 10-12h-7l1-8z"/></svg></div><h3>Un solo ejecutable</h3><p>Sin Node, sin Electron, sin dependencias que instalar. Descargas, abres y trabajas.</p></div>
    <div class="card"><div class="ico"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="14" rx="2"/><path d="M8 21h8M12 18v3"/></svg></div><h3>Interfaz clara</h3><p>Un chat, un compositor y lo que necesites. El diseño se aparta para que el trabajo mande.</p></div>
    <div class="card"><div class="ico"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12M7 10l5 5 5-5"/><path d="M4 19h16"/></svg></div><h3>Siempre al día</h3><p>Auto-actualización desde este dominio: cuando hay una versión nueva, aparece sola.</p></div>
  </div>
</div></section>

<section id="navegador"><div class="wrap split">
  <div>
    <h2 class="sec-title">Un navegador que la IA ve contigo</h2>
    <p class="sec-sub">El harness incluye un navegador integrado con sesión persistente. Abre tu web, inicia sesión una vez y habla con la IA sobre lo que estás viendo: ella ve la misma página, hace clic, escribe y lee lo que hay en pantalla.</p>
    <ul>
      <li><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>Sesión persistente: los inicios de sesión se conservan entre sesiones.</li>
      <li><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>La IA ve la página: DOM, red y consola, para depurar lo que está en pantalla.</li>
      <li><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>Comparte una captura y el DOM con el mensaje para dar contexto exacto.</li>
    </ul>
  </div>
  <div class="shot"><img src="/assets/side-browser.png?v=3" alt="El chat del agente junto al navegador integrado, con la sesión activa" loading="lazy" width="1482" height="1046"></div>
</div></section>

<section id="simple"><div class="wrap split">
  <div class="shot"><img src="/assets/side-aside.png?v=3" alt="Barra lateral de proyectos y sesiones de bzHarness" loading="lazy" width="930" height="1060"></div>
  <div>
    <h2 class="sec-title">Pensado para durar</h2>
    <p class="sec-sub">Proyectos, sesiones y una memoria que sobrevive a cada conversación. Lo importante queda donde lo dejas, sin carpetas de configuración repartidas por el disco.</p>
    <ul>
      <li><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>Portable: una carpeta, cero instalación.</li>
      <li><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>Memoria entre sesiones: el agente recuerda lo relevante.</li>
      <li><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>Tus datos, en tu disco: sin nube obligatoria.</li>
    </ul>
  </div>
</div></section>

<section id="releases" class="releases"><div class="wrap">
  <h2 class="sec-title">Releases</h2>
  <p class="sec-sub">El ejecutable portable de Windows. El auto-update consulta este dominio y GitHub como respaldo.</p>
  <div id="releaseList"><!--RELEASES--></div>
</div></section>

<footer><div class="wrap">
  <span>bzHarness · La potencia de lo simple</span>
  <span>Auto-actualización vía <code>/update/latest.json</code> · GitHub solo guarda el código</span>
</div></footer>
</body></html>"##;

async fn index(AxumState(st): AxumState<Arc<AppState>>) -> impl IntoResponse {
    let all = list_releases(&st).await;
    let latest = all.iter().find(|r| !r.prerelease);
    let html = String::from(PAGE_HTML);
    let mut list = String::new();
    if all.is_empty() {
        list.push_str("<p style='color:var(--ink-faint)'>Aún no hay releases publicados.</p>");
    }
    if let Some(r) = latest {
        list.push_str(&format!(r#"<p><a class="btn primary" href="/update/download/{tag}">Descargar última versión estable: {tag}</a> <a href="/update/{tag}">Notas</a></p>"#, tag = esc(&r.tag)));
    }
    for r in &all {
        list.push_str(&format!(r#"<div class="rel"><div><span class="tag">{tag}</span> <span class="date">{published_at} {status}</span> <a href="/update/{tag}">Notas</a></div><a class="dl" href="/update/download/{tag}">Descargar {asset}</a></div>"#, tag = esc(&r.tag), published_at = esc(&r.published_at), asset = esc(&r.asset), status = if r.prerelease { "· Pre-release" } else { "" }));
    }
    // Sustituye el marcador del listado por el HTML renderizado en el servidor.
    let html = html.replace("<!--RELEASES-->", &list);
    ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response()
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
        .route("/assets/{file}", get(asset_file))
        .route("/update/latest.json", get(latest_json))
        .route("/update/{tag}", get(release_page))
        .route("/update/download/{tag}", get(download))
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
