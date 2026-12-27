# bzsite — web y servicio de actualizaciones de bzHarness

Servicio Rust (axum) que sirve la página del producto y el auto-update:

| Ruta | Qué hace |
|---|---|
| `GET /` | Página con el último release y lista de releases. |
| `GET /update/latest.json` | Manifiesto del release más reciente (caché 60 s). |
| `GET /update/<tag>` | Página del release. |
| `GET /update/download/<tag>` | El `.exe` del release. |
| `GET /health` | `{"ok":true}`. |

## Cómo funciona el auto-update

1. La app de escritorio consulta `https://bzharness.javierbenzo.com/update/latest.json`
   (`BZH_UPDATE_URL` para cambiarlo).
2. Si el tag (`rust-vX.Y.Z-<commit>`) trae un commit distinto al de su propio build, aparece la
   píldora de «Actualización» abajo a la derecha.
3. Al pulsar, descarga el exe desde `/update/download/<tag>`, verifica el SHA-256 del manifiesto
   y lo instala con un helper que renombra el viejo a `.old`, coloca el nuevo y relanza.

Si el dominio no responde, la app cae a GitHub (`katobesto/bzHarness-release`). GitHub solo es
respaldo; la fuente principal es este dominio.

## Formato de un release en disco

```
releases/
  rust-v0.1.0-57c0d6b/
    release.json                  # tag, name, published_at, commit, asset, size, sha256, notes
    bzharness-rust-0.1.0-win-x64.exe
```

UTF-8 **sin BOM** en `release.json`. El servicio solo anuncia releases cuyo asset existe junto
al manifiesto.

## Ejecutar en Coolify

- Build: Docker (ver `web/Dockerfile`), puerto 8080.
- Volumen: monta la carpeta de releases en `BZH_RELEASES_DIR` (default `./releases`).
- El publicador (`scripts/publish-release.ps1 -ReleaseDir <ruta-del-volumen>`) escribe el
  manifiesto y copia el exe; el servicio lo recoge en ≤ 60 s (caché).

Local: `BZH_RELEASES_DIR=web/releases cargo run --manifest-path web/Cargo.toml`.