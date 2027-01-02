//! Sincronización de releases desde GitHub (repo público, sin token).
//!
//! El publicador (scripts/publish-release.ps1 en bzHarness) sube el exe a
//! `katobesto/bzHarness-release`. Este módulo baja los releases a
//! `BZH_RELEASES_DIR` en un bucle periódico, de forma que el servicio no necesita
//! un volumen que alguien tenga que poblar a mano.
//!
//! Formato de cada release en disco (el que espera `main.rs`):
//!   releases/<tag>/release.json   (tag, name, published_at, commit, asset, size, sha256, notes)
//!   releases/<tag>/<asset .exe>   (descargado de GitHub, verificado por SHA-256 si hay)
//!
//! Seguridad: solo se escriben carpetas con el nombre del tag y ficheros `.exe`;
//! una vez que un release está completo (asset presente + SHA-256 correcto) no se
//! vuelve a descargar. Una descarga que falle a mitad no reemplaza el fichero bueno
//! (se descarga a `.part` y se renombra al final).

use serde_json::Value;
use std::{path::{Path, PathBuf}, time::Duration};
use tokio::fs;

pub async fn run_loop() {
    let dir = std::env::var("BZH_RELEASES_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("releases"));
    let repo = std::env::var("BZH_RELEASE_REPO").unwrap_or_else(|_| "katobesto/bzHarness-release".into());
    let interval: u64 = std::env::var("BZH_SYNC_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    if interval == 0 { return; }
    let client = reqwest::Client::builder()
        .user_agent("bzsite-sync")
        .timeout(Duration::from_secs(30))
        .build();
    let client = match client { Ok(c) => c, Err(e) => { eprintln!("sync: cliente HTTP no disponible: {e}"); return; } };
    loop {
        if let Err(e) = sync_once(&client, &repo, &dir).await { eprintln!("sync: {e}"); }
        tokio::time::sleep(Duration::from_secs(interval)).await;
    }
}

async fn sync_once(client: &reqwest::Client, repo: &str, dir: &Path) -> Result<(), String> {
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=100");
    let releases: Vec<Value> = client.get(&url)
        .header("accept", "application/vnd.github+json")
        .send().await.map_err(|e| format!("GET {url}: {e}"))?
        .error_for_status().map_err(|e| format!("GitHub respondió con error: {e}"))?
        .json().await.map_err(|e| format!("respuesta no JSON: {e}"))?;
    // Solo se mantiene la última release: la estable más reciente y, si hay una prerelease posterior, esa.
    // Las demás no se bajan y se retiran del volumen (ver `prune`).
    let date = |r: &Value| r["published_at"].as_str().and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok());
    let usable = |r: &&Value| !r["draft"].as_bool().unwrap_or(false);
    let newest = |pre: bool| releases.iter().filter(usable).filter(|r| r["prerelease"].as_bool().unwrap_or(false) == pre).max_by_key(|r| date(r));
    let stable = newest(false);
    let wanted: Vec<&Value> = stable.into_iter().chain(newest(true).filter(|p| stable.map_or(true, |s| date(p) > date(s)))).collect();
    let mut ok = !wanted.is_empty();
    // Si el volumen ya tiene una estable más nueva (p. ej. publicada desde el panel), la de GitHub no se baja.
    let vol_stable = volume_releases(dir).await.into_iter().filter(|f| !f.1).filter_map(|f| f.2).max();
    for rel in wanted {
        if !rel["prerelease"].as_bool().unwrap_or(false) && vol_stable.is_some() && date(rel) <= vol_stable
            && !dir.join(rel["tag_name"].as_str().unwrap_or("-")).is_dir() { continue; }
        if let Err(e) = sync_release(client, rel, dir).await {
            eprintln!("sync: release ignorado: {e}");
            ok = false;
        }
    }
    // Solo se limpia si todo lo que toca mantener quedó sincronizado.
    if ok { prune(dir).await; }
    Ok(())
}

type VolRelease = (PathBuf, bool, Option<chrono::DateTime<chrono::FixedOffset>>);

/// Releases del volumen (carpeta con `release.json`): ruta, si es prerelease y fecha de publicación.
async fn volume_releases(dir: &Path) -> Vec<VolRelease> {
    let mut found: Vec<VolRelease> = vec![];
    let Ok(mut rd) = fs::read_dir(dir).await else { return found };
    while let Ok(Some(e)) = rd.next_entry().await {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if name == "mini" || !crate::safe_name(&name) || !path.is_dir() { continue; }
        let Some(m) = read_json(&path.join("release.json")).await else { continue };
        let at = m["published_at"].as_str().and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok());
        found.push((path, m["prerelease"].as_bool().unwrap_or(false), at));
    }
    found
}

/// Deja en el volumen únicamente la última release estable y la prerelease posterior a ella (si existe).
/// Solo toca carpetas con `release.json` y nombre de tag válido (nunca `mini` ni ficheros sueltos). Sin ninguna
/// estable no borra nada.
async fn prune(dir: &Path) {
    let found = volume_releases(dir).await;
    let Some(stable) = found.iter().filter(|f| !f.1).max_by_key(|f| f.2).map(|f| f.0.clone()) else { return };
    let stable_at = found.iter().find(|f| f.0 == stable).and_then(|f| f.2);
    let pre = found.iter().filter(|f| f.1 && f.2 > stable_at).max_by_key(|f| f.2).map(|f| f.0.clone());
    for (path, _, _) in &found {
        if *path == stable || Some(path) == pre.as_ref() { continue; }
        match fs::remove_dir_all(path).await {
            Ok(()) => println!("sync: retirada la release antigua {}", path.file_name().unwrap_or_default().to_string_lossy()),
            Err(e) => eprintln!("sync: no se pudo retirar {}: {e}", path.display()),
        }
    }
}

/// Descarga `url` a `dest/name` (a `.part` y renombrando al final) salvo que ya esté con ese tamaño;
/// verifica el SHA-256 si se conoce.
async fn ensure_file(client: &reqwest::Client, url: &str, dest: &Path, name: &str, size: u64, sha256: Option<&str>) -> Result<(), String> {
    if !crate::safe_name(name) { return Err(format!("nombre de asset inválido: {name}")); }
    let target = dest.join(name);
    if target.is_file() && target.metadata().map(|m| m.len()).unwrap_or(0) == size { return Ok(()); }
    let mut resp = client.get(url).send().await.map_err(|e| format!("GET {url}: {e}"))?
        .error_for_status().map_err(|e| format!("descarga {url}: {e}"))?;
    let part = dest.join(format!(".{name}.part"));
    let mut f = fs::File::create(&part).await.map_err(|e| format!("crear {}: {e}", part.display()))?;
    use tokio::io::AsyncWriteExt;
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("leyendo {url}: {e}"))? {
        f.write_all(&chunk).await.map_err(|e| format!("escribiendo {}: {e}", part.display()))?;
    }
    f.flush().await.map_err(|e| format!("flush {}: {e}", part.display()))?;
    drop(f);
    if let Some(expected) = sha256 {
        let got = sha256_file(&part).await.map_err(|e| format!("hash de {}: {e}", part.display()))?;
        if got != expected { let _ = fs::remove_file(&part).await; return Err(format!("{name}: SHA-256 no coincide ({got} != {expected})")); }
    }
    fs::rename(&part, &target).await.map_err(|e| format!("renombrar a {}: {e}", target.display()))
}

fn asset_url<'a>(rel: &'a Value, name: &str) -> Option<&'a str> {
    rel["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(name))?["browser_download_url"].as_str()
}

/// Datos de un fichero del manifest.json de la release: (nombre, tamaño, sha256).
fn manifest_file(v: &Value) -> Option<(String, u64, String)> {
    Some((v["name"].as_str()?.to_string(), v["size"].as_u64()?, v["sha256"].as_str()?.to_lowercase()))
}

async fn sync_release(client: &reqwest::Client, rel: &Value, dir: &Path) -> Result<(), String> {
    let tag = rel["tag_name"].as_str().ok_or("sin tag_name")?;
    // Solo tags de la versión Rust: «vX.Y.Z-<commit>» (formato actual) y «rust-vX.Y.Z-<commit>»
    // (los publicados antes del cambio de branding). El resto (p. ej. v0.2.x de Electron,
    // que solo trae la versión) no son servibles por este host: sin commit en el tag el
    // cliente no podría compararlos con su build.
    let tagged = |t: &str| t.len() > 8 && t.rsplit('-').next().map(|s| s.len() == 7 && s.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or(false);
    if !crate::safe_name(tag) || !(tagged(tag) && (tag.starts_with('v') || tag.starts_with("rust-v"))) {
        return Err(format!("tag {tag} no es un release de la versión Rust (se esperaba v<versión>-<commit>)"));
    }
    // manifest.json (lo adjunta el workflow «Publicar versión»): tamaños y SHA-256 de cada binario y el
    // macOS/Linux de la release. Sin él (releases antiguas) solo se sirve el .exe, verificado con las notas.
    let manifest: Option<Value> = match asset_url(rel, "manifest.json") {
        Some(u) => match client.get(u).send().await { Ok(r) => r.json::<Value>().await.ok(), Err(_) => None },
        None => None,
    };
    let assets = rel["assets"].as_array().ok_or("sin assets")?;
    let win_asset = assets.iter().find(|a| a["name"].as_str().map(|n| n.to_lowercase().ends_with(".exe")).unwrap_or(false))
        .ok_or(format!("{tag} sin asset .exe"))?;
    let asset_name = win_asset["name"].as_str().ok_or("asset sin nombre")?;
    let win_url = win_asset["browser_download_url"].as_str().ok_or("asset sin URL")?;
    let size = win_asset["size"].as_u64().unwrap_or(0);
    let sha256 = manifest.as_ref().and_then(|m| manifest_file(&m["windows"])).filter(|(n, _, _)| n == asset_name).map(|(_, _, h)| h).or_else(|| notes_sha256(rel));
    let commit = tag.rsplit('-').next().filter(|s| s.len() == 7 && s.chars().all(|c| c.is_ascii_hexdigit())).map(str::to_string);
    let dest = dir.join(tag);
    fs::create_dir_all(&dest).await.map_err(|e| format!("crear {}: {e}", dest.display()))?;
    ensure_file(client, win_url, &dest, asset_name, size, sha256.as_deref()).await?;

    let mut out = serde_json::json!({
        "tag": tag,
        "name": rel["name"].as_str().unwrap_or(tag),
        "published_at": rel["published_at"].as_str().unwrap_or(""),
        "commit": commit.unwrap_or_default(),
        "asset": asset_name,
        "size": size,
        "sha256": sha256.unwrap_or_default(),
        "notes": rel["body"].as_str().unwrap_or(""),
        "prerelease": rel["prerelease"].as_bool().unwrap_or(false),
    });
    if let Some(m) = &manifest {
        // macOS: .dmg (descarga manual) y .app.tar.gz (auto-update). Un fallo aquí no tumba la release de Windows.
        if let Some(arch) = m["mac"]["arch"].as_str().filter(|a| ["arm64", "x64", "universal"].contains(a)) {
            let mut mac = serde_json::json!({"arch": arch});
            for (key, json_key) in [("dmg", "dmg"), ("app", "app")] {
                let Some((name, sz, sha)) = manifest_file(&m["mac"][json_key]) else { continue };
                let Some(url) = asset_url(rel, &name) else { continue };
                match ensure_file(client, url, &dest, &name, sz, Some(&sha)).await {
                    Ok(()) => { mac[key] = serde_json::json!({"name": name, "size": sz, "sha256": sha}); }
                    Err(e) => eprintln!("sync: {tag} macOS {key}: {e}"),
                }
            }
            if mac.get("dmg").is_some() || mac.get("app").is_some() { out["mac"] = mac; }
        }
        if let Some((name, sz, sha)) = manifest_file(&m["linux"]) {
            if let Some(url) = asset_url(rel, &name) {
                match ensure_file(client, url, &dest, &name, sz, Some(&sha)).await {
                    Ok(()) => { out["linux"] = serde_json::json!({"name": name, "size": sz, "sha256": sha}); }
                    Err(e) => eprintln!("sync: {tag} linux: {e}"),
                }
            }
        }
    }
    let text = serde_json::to_string_pretty(&out).map_err(|e| format!("serializar release.json: {e}"))?;
    let path = dest.join("release.json");
    if fs::read_to_string(&path).await.map(|old| old == text).unwrap_or(false) { return Ok(()); }
    fs::write(&path, text).await.map_err(|e| format!("escribir release.json de {tag}: {e}"))?;
    println!("sync: {tag} listo ({asset_name}, {size} bytes)");
    Ok(())
}

async fn read_json(path: &Path) -> Option<Value> {
    let data = fs::read_to_string(path).await.ok()?;
    serde_json::from_str(&data).ok()
}

fn notes_sha256(rel: &Value) -> Option<String> {
    let body = rel["body"].as_str().unwrap_or("");
    let re = regex::Regex::new(r"(?i)sha-?256[:\s]*([0-9a-f]{64})").ok()?;
    re.captures(body)?.get(1).map(|m| m.as_str().to_lowercase())
}

async fn sha256_file(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut f = fs::File::open(path).await?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    use tokio::io::AsyncReadExt;
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 { break; }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};

    fn hex(b: &[u8]) -> String { format!("{:x}", Sha256::digest(b)) }

    /// Servidor mínimo de ficheros para simular las descargas de la release de GitHub.
    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || for s in l.incoming() {
            let mut s = s.unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
            match files.iter().find(|(n, _)| *n == path) {
                Some((_, body)) => { let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()); let _ = s.write_all(body); }
                None => { let _ = write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"); }
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn sincroniza_windows_mac_y_linux_con_el_manifest() {
        let (exe, dmg, app, lin) = (b"MZexe".to_vec(), b"dmg!".to_vec(), b"tgz".to_vec(), b"appimage".to_vec());
        let manifest = serde_json::json!({
            "version": "0.3.0",
            "windows": {"name": "bzharness-0.3.0-windows-x64.exe", "size": exe.len(), "sha256": hex(&exe)},
            "mac": {"arch": "universal",
                "dmg": {"name": "bzHarness-0.3.0-macos-universal.dmg", "size": dmg.len(), "sha256": hex(&dmg)},
                "app": {"name": "bzHarness-0.3.0-macos-universal.app.tar.gz", "size": app.len(), "sha256": hex(&app)}},
            "linux": {"name": "bzHarness-0.3.0-linux-x64.AppImage", "size": lin.len(), "sha256": hex(&lin)},
        }).to_string().into_bytes();
        let base = serve(vec![("w.exe", exe.clone()), ("d.dmg", dmg.clone()), ("a.tgz", app.clone()), ("l.img", lin.clone()), ("manifest.json", manifest)]);
        let a = |n: &str, f: &str, len: usize| serde_json::json!({"name": n, "browser_download_url": format!("{base}/{f}"), "size": len});
        let rel = serde_json::json!({"tag_name": "v0.3.0-abc1234", "name": "bzHarness v0.3.0", "published_at": "2027-01-02T00:00:00Z", "body": "Notas", "prerelease": false,
            "assets": [a("bzharness-0.3.0-windows-x64.exe", "w.exe", exe.len()), a("bzHarness-0.3.0-macos-universal.dmg", "d.dmg", dmg.len()),
                       a("bzHarness-0.3.0-macos-universal.app.tar.gz", "a.tgz", app.len()), a("bzHarness-0.3.0-linux-x64.AppImage", "l.img", lin.len()), a("manifest.json", "manifest.json", 0)]});
        let dir = tempfile::tempdir().unwrap();
        let client = reqwest::Client::new();
        sync_release(&client, &rel, dir.path()).await.unwrap();
        let r: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("v0.3.0-abc1234/release.json")).unwrap()).unwrap();
        assert_eq!(r["sha256"], hex(&exe));
        assert_eq!(r["mac"]["arch"], "universal");
        assert_eq!(r["mac"]["app"]["name"], "bzHarness-0.3.0-macos-universal.app.tar.gz");
        assert_eq!(r["linux"]["name"], "bzHarness-0.3.0-linux-x64.AppImage");
        assert!(dir.path().join("v0.3.0-abc1234/bzHarness-0.3.0-macos-universal.dmg").is_file());
        // idempotente
        sync_release(&client, &rel, dir.path()).await.unwrap();
    }

    #[tokio::test]
    async fn una_release_antigua_sin_manifest_sigue_sirviendo_el_exe() {
        let exe = b"MZold".to_vec();
        let base = serve(vec![("w.exe", exe.clone())]);
        let rel = serde_json::json!({"tag_name": "v0.2.5-abc1234", "name": "x", "published_at": "", "body": format!("SHA-256: {}", hex(&exe)), "prerelease": false,
            "assets": [{"name": "bzharness.exe", "browser_download_url": format!("{base}/w.exe"), "size": exe.len()}]});
        let dir = tempfile::tempdir().unwrap();
        sync_release(&reqwest::Client::new(), &rel, dir.path()).await.unwrap();
        let r: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("v0.2.5-abc1234/release.json")).unwrap()).unwrap();
        assert!(r.get("mac").is_none() && r["sha256"] == hex(&exe).as_str());
    }

    #[tokio::test]
    async fn prune_deja_la_ultima_estable_y_la_prerelease_posterior() {
        let dir = tempfile::tempdir().unwrap();
        let mk = |tag: &str, at: &str, pre: bool| {
            let d = dir.path().join(tag);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("release.json"), serde_json::json!({"tag": tag, "published_at": at, "prerelease": pre}).to_string()).unwrap();
            std::fs::write(d.join("x.exe"), b"x").unwrap();
        };
        mk("v0.2.3-aaaaaaa", "2026-12-30T00:00:00Z", false);
        mk("v0.2.6-bbbbbbb", "2027-01-01T00:00:00Z", false);
        mk("v0.2.5-ccccccc", "2026-12-31T00:00:00Z", true); // prerelease anterior a la estable: fuera
        mk("v0.2.7-ddddddd", "2027-01-02T00:00:00Z", true); // prerelease posterior: se queda
        std::fs::create_dir_all(dir.path().join("mini")).unwrap();
        std::fs::write(dir.path().join("mini/mini.json"), b"{}").unwrap();
        prune(dir.path()).await;
        let mut left: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, vec!["mini", "v0.2.6-bbbbbbb", "v0.2.7-ddddddd"]);
    }

    #[tokio::test]
    async fn prune_sin_estable_no_borra_nada() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("v0.2.7-ddddddd");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("release.json"), br#"{"published_at":"2027-01-02T00:00:00Z","prerelease":true}"#).unwrap();
        prune(dir.path()).await;
        assert!(d.exists());
    }
}
