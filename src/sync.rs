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
    for rel in &releases {
        if let Err(e) = sync_release(client, rel, dir).await {
            eprintln!("sync: release ignorado: {e}");
        }
    }
    Ok(())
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
    let asset = rel["assets"].as_array().ok_or("sin assets")?
        .iter().find(|a| a["name"].as_str().map(|n| n.to_lowercase().ends_with(".exe")).unwrap_or(false))
        .ok_or(format!("{tag} sin asset .exe"))?;
    let asset_name = asset["name"].as_str().ok_or("asset sin nombre")?;
    if !crate::safe_name(asset_name) { return Err("nombre de asset inválido".into()); }
    let url = asset["browser_download_url"].as_str().ok_or("asset sin URL")?;
    let size = asset["size"].as_u64().unwrap_or(0);
    let sha256 = notes_sha256(rel);
    let commit = tag.rsplit('-').next().filter(|s| s.len() == 7 && s.chars().all(|c| c.is_ascii_hexdigit())).map(str::to_string);
    let dest = dir.join(tag);
    // Ya está completo y verificado: no se toca. El hash guardado en el
    // manifiesto es el criterio (si GitHub no lo trae, "" == "": el fichero en
    // disco se acepta si existe y tiene el tamaño del asset).
    if dest.join(asset_name).is_file()
        && dest.join(asset_name).metadata().map(|m| m.len()).unwrap_or(0) == size
        && read_json(&dest.join("release.json")).await
            .map(|e| e["sha256"].as_str().unwrap_or("") == sha256.as_deref().unwrap_or(""))
            .unwrap_or(false) { return Ok(()); }
    fs::create_dir_all(&dest).await.map_err(|e| format!("crear {}: {e}", dest.display()))?;
    if !dest.join(asset_name).is_file() || dest.join(asset_name).metadata().map(|m| m.len()).unwrap_or(0) != size {
        let mut resp = client.get(url).send().await.map_err(|e| format!("GET {url}: {e}"))?
            .error_for_status().map_err(|e| format!("descarga {url}: {e}"))?;
        let part = dest.join(format!(".{asset_name}.part"));
        let mut f = fs::File::create(&part).await.map_err(|e| format!("crear {}: {e}", part.display()))?;
        use tokio::io::AsyncWriteExt;
        while let Some(chunk) = resp.chunk().await.map_err(|e| format!("leyendo {url}: {e}"))? {
            f.write_all(&chunk).await.map_err(|e| format!("escribiendo {}: {e}", part.display()))?;
        }
        f.flush().await.map_err(|e| format!("flush {}: {e}", part.display()))?;
        drop(f);
        if let Some(expected) = &sha256 {
            let got = sha256_file(&part).await.map_err(|e| format!("hash de {}: {e}", part.display()))?;
            if &got != expected { let _ = fs::remove_file(&part).await; return Err(format!("{tag}: SHA-256 no coincide ({got} != {expected})")); }
        }
        fs::rename(&part, dest.join(asset_name)).await.map_err(|e| format!("renombrar a {}: {e}", dest.join(asset_name).display()))?;
    }
    let manifest = serde_json::json!({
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
    let text = serde_json::to_string_pretty(&manifest).map_err(|e| format!("serializar release.json: {e}"))?;
    fs::write(dest.join("release.json"), text).await.map_err(|e| format!("escribir release.json de {tag}: {e}"))?;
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