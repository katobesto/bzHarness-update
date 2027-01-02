//! Proxy de la última release de GitHub (repo público `katobesto/bzHarness-release`).
//!
//! El workflow «Publicar versión» de bzHarness crea allí la release con los binarios y un `manifest.json`
//! (tamaños y SHA-256). Este módulo la lee (caché corta, sin token), la convierte en un `Release` y guarda
//! las URLs de GitHub de cada fichero: `/update/latest.json` las anuncia y `/update/download/...` redirige
//! a ellas. No se copia nada al volumen. Solo cuenta la última estable y, si es posterior, la prerelease.
//! Si GitHub no responde se sigue sirviendo la última lectura buena.

use crate::{FileInfo, MacBuild, Release};
use serde_json::Value;
use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};

/// URLs de descarga (GitHub) de cada fichero de una release remota.
#[derive(Clone, Debug, Default)]
pub struct Urls { pub win: String, pub mac_dmg: Option<String>, pub mac_app: Option<String>, pub linux: Option<String> }

static CACHE: Mutex<Option<(Instant, Vec<Release>)>> = Mutex::new(None);
const TTL: Duration = Duration::from_secs(120);

fn repo() -> String { std::env::var("BZH_RELEASE_REPO").unwrap_or_else(|_| "katobesto/bzHarness-release".into()) }

/// Última estable y prerelease posterior, ya convertidas. Vacío si GitHub nunca ha respondido.
pub async fn remote_releases() -> Vec<Release> {
    if std::env::var("BZH_GITHUB_PROXY").map(|v| v == "0").unwrap_or(false) { return vec![]; }
    let stale = {
        let c = CACHE.lock().unwrap();
        if let Some((at, v)) = c.as_ref() { if at.elapsed() < TTL { return v.clone(); } }
        c.as_ref().map(|(_, v)| v.clone())
    };
    match fetch().await {
        Ok(v) => { *CACHE.lock().unwrap() = Some((Instant::now(), v.clone())); v }
        Err(e) => {
            eprintln!("github: {e}");
            // se reintenta en un rato, sin martillear la API, y mientras tanto se sirve lo último bueno
            let v = stale.unwrap_or_default();
            *CACHE.lock().unwrap() = Some((Instant::now() - TTL + Duration::from_secs(20), v.clone()));
            v
        }
    }
}

async fn fetch() -> Result<Vec<Release>, String> {
    let client = reqwest::Client::builder().user_agent("bzsite").timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
    let url = format!("https://api.github.com/repos/{}/releases?per_page=30", repo());
    let rels: Vec<Value> = client.get(&url).header("accept", "application/vnd.github+json").send().await.map_err(|e| format!("GET {url}: {e}"))?
        .error_for_status().map_err(|e| e.to_string())?.json().await.map_err(|e| format!("respuesta no JSON: {e}"))?;
    Ok(pick(&client, &rels).await)
}

async fn pick(client: &reqwest::Client, rels: &[Value]) -> Vec<Release> {
    let date = |r: &Value| r["published_at"].as_str().and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok());
    let newest = |pre: bool| rels.iter().filter(|r| !r["draft"].as_bool().unwrap_or(false) && r["prerelease"].as_bool().unwrap_or(false) == pre && tagged_rust(r["tag_name"].as_str().unwrap_or("")))
        .max_by_key(|r| date(r));
    let stable = newest(false);
    let mut out = vec![];
    for r in stable.into_iter().chain(newest(true).filter(|p| stable.map_or(true, |s| date(p) > date(s)))) {
        match convert(client, r).await {
            Ok(x) => out.push(x),
            Err(e) => eprintln!("github: {e}"),
        }
    }
    out
}

fn tagged_rust(t: &str) -> bool {
    let c = t.rsplit('-').next().unwrap_or("");
    crate::safe_name(t) && t.len() > 8 && c.len() == 7 && c.chars().all(|x| x.is_ascii_hexdigit()) && (t.starts_with('v') || t.starts_with("rust-v"))
}

fn asset<'a>(rel: &'a Value, name: &str) -> Option<&'a Value> { rel["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(name)) }

/// (nombre, tamaño, sha256) de un fichero del manifest.json.
fn file(v: &Value) -> Option<(String, u64, String)> { Some((v["name"].as_str()?.into(), v["size"].as_u64()?, v["sha256"].as_str()?.to_lowercase())) }

async fn convert(client: &reqwest::Client, rel: &Value) -> Result<Release, String> {
    let tag = rel["tag_name"].as_str().ok_or("sin tag")?;
    let manifest: Option<Value> = match asset(rel, "manifest.json").and_then(|a| a["browser_download_url"].as_str()) {
        Some(u) => match client.get(u).send().await { Ok(r) => r.json::<Value>().await.ok(), Err(_) => None },
        None => None,
    };
    let assets = rel["assets"].as_array().ok_or("sin assets")?;
    let win = assets.iter().find(|a| a["name"].as_str().map_or(false, |n| n.to_lowercase().ends_with(".exe"))).ok_or(format!("{tag} sin .exe"))?;
    let (win_name, win_url, size) = (win["name"].as_str().ok_or("asset sin nombre")?, win["browser_download_url"].as_str().ok_or("asset sin URL")?, win["size"].as_u64().unwrap_or(0));
    if !crate::safe_name(win_name) { return Err(format!("nombre de asset inválido: {win_name}")); }
    let sha = manifest.as_ref().and_then(|m| file(&m["windows"])).filter(|f| f.0 == win_name).map(|f| f.2)
        .or_else(|| {
            let re = regex::Regex::new(r"(?i)sha-?256[:\s]*([0-9a-f]{64})").ok()?;
            re.captures(rel["body"].as_str().unwrap_or(""))?.get(1).map(|m| m.as_str().to_lowercase())
        }).unwrap_or_default();
    let url_of = |name: &str| asset(rel, name).and_then(|a| a["browser_download_url"].as_str()).map(String::from);
    let mut urls = Urls { win: win_url.into(), ..Default::default() };
    let mut mac = None;
    let mut linux = None;
    if let Some(m) = &manifest {
        if let Some(arch) = m["mac"]["arch"].as_str().filter(|a| ["arm64", "x64", "universal"].contains(a)) {
            let (dmg, app) = (file(&m["mac"]["dmg"]), file(&m["mac"]["app"]));
            urls.mac_dmg = dmg.as_ref().and_then(|f| url_of(&f.0));
            urls.mac_app = app.as_ref().and_then(|f| url_of(&f.0));
            let fi = |f: Option<(String, u64, String)>, u: &Option<String>| f.filter(|_| u.is_some() ).map(|(name, size, sha256)| FileInfo { name, size, sha256 });
            let b = MacBuild { arch: arch.into(), dmg: fi(dmg, &urls.mac_dmg), app: fi(app, &urls.mac_app) };
            if b.dmg.is_some() || b.app.is_some() { mac = Some(b); }
        }
        if let Some((name, size, sha256)) = file(&m["linux"]) {
            urls.linux = url_of(&name);
            if urls.linux.is_some() { linux = Some(FileInfo { name, size, sha256 }); }
        }
    }
    Ok(Release {
        tag: tag.into(), name: rel["name"].as_str().unwrap_or(tag).into(), published_at: rel["published_at"].as_str().unwrap_or("").into(),
        commit: tag.rsplit('-').next().unwrap_or("").into(), asset: win_name.into(), size, sha256: sha,
        notes: rel["body"].as_str().unwrap_or("").into(), prerelease: rel["prerelease"].as_bool().unwrap_or(false), mac, linux,
        urls: Some(Arc::new(urls)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};

    fn hex(b: &[u8]) -> String { format!("{:x}", Sha256::digest(b)) }

    fn serve(body: Vec<u8>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || for s in l.incoming() {
            let mut s = s.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(&body);
        });
        format!("http://127.0.0.1:{port}/manifest.json")
    }

    fn a(n: &str, u: &str, size: usize) -> Value { serde_json::json!({"name": n, "browser_download_url": u, "size": size}) }

    #[tokio::test]
    async fn la_release_con_manifest_anuncia_las_urls_de_github() {
        let m = serde_json::json!({"windows": {"name": "w.exe", "size": 5, "sha256": hex(b"w")},
            "mac": {"arch": "universal", "dmg": {"name": "m.dmg", "size": 7, "sha256": hex(b"d")}, "app": {"name": "m.app.tar.gz", "size": 8, "sha256": hex(b"a")}},
            "linux": {"name": "l.AppImage", "size": 9, "sha256": hex(b"l")}}).to_string().into_bytes();
        let murl = serve(m);
        let rel = serde_json::json!({"tag_name": "v0.3.0-abc1234", "name": "v", "published_at": "2027-01-01T00:00:00Z", "body": "n", "prerelease": false,
            "assets": [a("w.exe", "https://gh/w.exe", 5), a("m.dmg", "https://gh/m.dmg", 7), a("m.app.tar.gz", "https://gh/m.tgz", 8), a("l.AppImage", "https://gh/l", 9), a("manifest.json", &murl, 1)]});
        let r = convert(&reqwest::Client::new(), &rel).await.unwrap();
        let u = r.urls.as_ref().unwrap();
        assert_eq!((u.win.as_str(), u.mac_app.as_deref(), u.linux.as_deref()), ("https://gh/w.exe", Some("https://gh/m.tgz"), Some("https://gh/l")));
        assert_eq!(r.sha256, hex(b"w"));
        assert_eq!(r.mac.as_ref().unwrap().arch, "universal");
        assert_eq!(r.commit, "abc1234");
    }

    #[tokio::test]
    async fn solo_la_ultima_estable_y_la_prerelease_posterior() {
        let rels: Vec<Value> = [("v0.2.3-aaaaaaa", "2026-12-30T00:00:00Z", false), ("v0.2.4-bbbbbbb", "2026-12-31T00:00:00Z", false),
            ("v0.2.5-ccccccc", "2026-12-31T12:00:00Z", true), ("v0.2.6-ddddddd", "2027-01-02T00:00:00Z", true)]
            .iter().map(|(t, d, p)| serde_json::json!({"tag_name": t, "name": t, "published_at": d, "body": "", "prerelease": p, "assets": [a("x.exe", "https://gh/x.exe", 1)]})).collect();
        let got: Vec<String> = pick(&reqwest::Client::new(), &rels).await.into_iter().map(|r| r.tag).collect();
        assert_eq!(got, vec!["v0.2.4-bbbbbbb", "v0.2.6-ddddddd"]);
    }
}
