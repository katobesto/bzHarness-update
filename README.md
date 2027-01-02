# bzsite — web y distribución de bzHarness

Servidor Rust (Axum). La web pública y el auto-update utilizan el mismo volumen de releases. Desde el panel privado o la API se publica directamente un ejecutable con versión, commit, notas y hash.

| Ruta | Función |
|---|---|
| `GET /` | Página del producto, descarga estable y listado de releases. |
| `GET /mini` | Página de bzHarness Mini (terminal). |
| `GET /mini/download/windows`, `/linux`, `/macos`, `/macos-arm64` | Ejecutables de Mini, servidos desde el volumen (`releases/mini/`) y gestionados desde el panel; independientes del auto-update. |
| `GET /update/latest.json` | Manifiesto de la última release estable; no se anuncia una prerelease. |
| `GET /update/<tag>` | Página con notas, hash y descarga. |
| `GET /update/download/<tag>` | Descarga en streaming desde disco. |
| `GET /health` | Salud del proceso. |
| `GET /admin` | Login y panel privado de publicaciones. |
| `POST /api/admin/releases` | Publicación automatizada con token Bearer. |

Las rutas de lectura y el formato JSON no cambian. Las versiones anteriores siguen disponibles. El cliente compara el commit del tag con el propio, descarga el EXE, verifica SHA-256 y usa su helper habitual de actualización. Las instalaciones anteriores conservan el fallback a GitHub si falla el dominio.

## Activación en Coolify

1. Mantén el volumen existente montado en `/releases` (`BZH_RELEASES_DIR`). Haz una copia de seguridad antes de migrar; no borres los releases anteriores.
2. Despliega este Dockerfile (raíz del repositorio), puerto 8080. Mientras no hayas configurado credenciales de publicación directa, se conserva el mirror legacy con intervalo `BZH_SYNC_SECONDS` (por defecto 300, 0 para apagarlo). Así no se interrumpe el flujo anterior durante la transición.
3. Genera un hash Argon2id y un token independientes. Por ejemplo, en una shell de confianza donde esté el ejecutable del servidor:

   ```bash
   read -rs -p 'Contraseña admin (12+ caracteres): ' password; echo
   printf '%s' "$password" | /app/bzsite --hash-password
   unset password
   openssl rand -hex 32
   ```

   Guarda cada salida en los secretos correspondientes de Coolify:
   - `BZH_ADMIN_PASSWORD_HASH`: cadena Argon2id literal, con todos sus signos `$`. No la contraseña en claro; evita interpolación de variables.
   - `BZH_PUBLISH_TOKEN`: token aleatorio (mínimo 32 caracteres). Solo lo necesita el script local.
   - `BZH_PUBLIC_BASE=https://bzharness.javierbenzo.com`: origen HTTPS público, sin barra final.
   - `BZH_MAX_UPLOAD_BYTES`: opcional, 268435456 por defecto (256 MiB); ajustar también los límites de subida del proxy de Coolify/Cloudflare si procede.
   - `BZH_SYNC_SECONDS=0`: recomendado al activar el modo directo.

   Configurar **cualquiera** de las dos credenciales válidas desactiva el mirror automáticamente. El panel y la API se habilitan de forma independiente; si falta una credencial se deshabilita su acceso. Las sesiones son tokens aleatorios opacos en memoria, caducan a las 8 horas y se invalidan al reiniciar. No hace falta un secreto adicional de sesión. El panel requiere HTTPS (cookie Secure). No se registran secretos.

4. Redepliega y comprueba la web pública, el manifiesto y una descarga anterior. Entra por `/admin`. Publica primero una prerelease, comprueba que la estable no cambió, y después publica una nueva versión estable. Confirma la actualización en un cliente Windows de prueba. No hace falta redesplegar por cada EXE.
5. Conserva el repositorio de releases antiguo como respaldo histórico durante la migración. No hay que publicar en él para el flujo directo. No elimines sus assets sin revisar los clientes existentes. Cuando se confirme el flujo nuevo, se podrá retirar el código legacy y el fallback del cliente.

## Publicación

El formulario de `/admin` admite versión, commit, título, notas, EXE y prerelease. Permite consultar versiones anteriores y editar título/notas sin modificar el binario ni el hash. Además, cada release publicada tiene un formulario «Cambiar archivos» (`POST /admin/releases/<tag>/files`) que sustituye o añade el EXE de Windows, el `.dmg`/`.app` de macOS o el fichero de Linux, recalculando SHA-256 y tamaño y borrando el fichero anterior si cambia de nombre; es la vía para corregir un binario ya publicado. No puede borrar versiones ni el tag. El servidor calcula SHA-256 y tamaño, verifica cabecera PE Windows x64, guarda de forma temporal y publica de forma atómica en el mismo volumen. Nunca ejecuta los archivos.

La API recibe multipart/form-data con campos `version` (X.Y.Z), `commit` (7 hex), `name`, `notes`, `asset` (EXE Windows x64), `prerelease` (opcional, false por defecto) y `sha256` (opcional, se comprueba si se aporta). Los campos opcionales `asset_mac_dmg`, `asset_mac_app` y `asset_linux` permiten adjuntar macOS y Linux (ver secciones propias). El token va en Authorization: Bearer. El éxito devuelve el manifiesto público (201, o 200 para reintento con mismo tag/hash/estado). Tags conflictivos dan 409. No se repiten ni se sustituyen releases. Se rechazan versiones estables inferiores a las ya publicadas; se permiten builds distintos de la misma versión. Usa un commit nuevo para que los clientes existentes detecten la actualización. Las notas no son código HTML ejecutable.

Preferible utilizar el script `scripts/publish-release.ps1` del repositorio principal en modo directo, con `BZH_PUBLISH_TOKEN` en la sesión local. Mantener el modo GitHub del script solo durante la transición. No incrustar el token en el código.

## macOS

Cada release lleva primero el `.exe` de Windows. Después se **adjunta** la compilación de macOS a la misma release (mismo `version` y `commit`, sin `asset`): campos `asset_mac_dmg` (instalable `.dmg`, lo que descarga el usuario), `asset_mac_app` (`.app.tar.gz` con `bzHarness.app` en la raíz; lo usa el auto-update) y `mac_arch` (`arm64`, `x64` o `universal`, por defecto `universal`). Se valida el trailer `koly` del dmg y la cabecera gzip. Un slot ya ocupado con otro hash da 409. El manifiesto añade `mac: {arch, dmg, app}` (cada uno con `name`, `url`, `size`, `sha256`) solo si existe; `asset` sigue siendo Windows, sin cambios para clientes antiguos. Descargas: `/update/download/<tag>/mac-dmg` y `/mac-app`.

## Linux

Igual que macOS, se **adjunta** a la release de Windows (mismo `version` y `commit`, sin `asset`) con el campo `asset_linux`. Admite `.AppImage`, `.deb`, `.tar.gz` o un binario portable; la validación es por contenido (cabecera ELF, ar `!<arch>`, o gzip). Un solo fichero por release: en Linux no hay auto-update, solo descarga manual. El manifiesto añade `linux: {name, url, size, sha256}` solo si existe. Descarga: `/update/download/<tag>/linux`.

## Descarga pública

La portada (`/`) y la página de cada release muestran **solo la última versión estable**, con un botón por sistema operativo que existe (Windows siempre; macOS si la release trae `.dmg`; Linux si trae compilación). El historial de versiones ya no se publica: queda en el panel de administración (`/admin`) como referencia. Las versiones preliminares no se anuncian en la portada.

## bzHarness Mini

Los ficheros de Mini ya no van incrustados en la imagen: viven en el volumen (`releases/mini/`) y se gestionan desde el panel de administración (`/admin`, grupo «bzHarness Mini»). En el primer arranque tras el despliegue se siembran automáticamente en el volumen los ficheros que viajan en la imagen (carpeta `mini/`), para que la web no quede vacía.

El grupo Mini tiene solo tres ficheros (no hay auto-update; el cliente Mini no comprueba versiones):

- **Windows**: `.zip`.
- **Linux**: `.tar.gz`, `.deb` o binario.
- **macOS**: instalable `.dmg` (solo Apple Silicon; sin selector de arquitectura y sin `.app.tar.gz`).

Para publicar una versión nueva:

1. Compila en el repo de Mini con `node scripts/build-win.js`, `node scripts/build-linux.js --target x64` y `node scripts/build-mac.js --no-token --target arm64` (siempre sin token).
2. Crea el `.dmg` de macOS a partir de `dist/bz-harness-macos-arm64`: copia el binario como `bzharness-mini` (con `chmod 755` y firma ad-hoc con `codesign --force --sign -`), añade un `LEEME.txt` con las instrucciones de instalación y créalo con `hdiutil create -volname "bzHarness Mini" -srcfolder <carpeta> -ov -format UDZO <salida>.dmg`. Verifica con `hdiutil verify`.
3. En el panel `/admin`, usa el formulario «Publicar / cambiar Mini» para subir los tres ficheros (y la versión). El servidor calcula SHA-256 y tamaño, valida el contenido y publica de forma atómica.

Las rutas de descarga son `/mini/download/windows`, `/mini/download/linux` y `/mini/download/macos` (`/macos-arm64` es un alias de `macos`).

## Almacenamiento y recuperación

```text
/releases/
  rust-v0.1.0-57c0d6b/     # los tags históricos siguen admitidos
    release.json
    bzharness-rust-0.1.0-win-x64.exe
  v0.3.0-abcdef1/
    release.json           # tag, name, published_at, commit, asset, size, sha256, notes, prerelease
    bzharness-rust-0.3.0-win-x64.exe
```

El manifiesto es UTF-8 sin BOM; no se listan releases incompletos/temporales ni se anuncia un asset ausente. Mantén copias del volumen y restaura la imagen anterior si es necesario. Evita anunciar como nueva una release antigua: los clientes existentes todavía comparan commits, no un número de build creciente.

## Desarrollo y pruebas

```bash
cargo build --locked
python3 tests/http_smoke.py target/debug/bzsite
```

Las pruebas arrancan el servidor con volúmenes desechables, credenciales temporales y un fixture PE sintético que nunca se ejecuta. No contactan GitHub ni escriben en el volumen real. La verificación de una instalación Windows real y el despliegue en Coolify son comprobaciones separadas.

## Publicación desde GitHub Actions (flujo normal de bzHarness)

bzHarness se publica con el workflow «Publicar versión» del repo principal (`herramientas/publicar.bat`). Crea una release en `katobesto/bzHarness-release` con el `.exe` de Windows, el `.dmg` y `.app.tar.gz` de macOS, el `.AppImage` de Linux y un `manifest.json` con tamaños y SHA-256. `sync.rs` la descarga al volumen (cada `BZH_SYNC_SECONDS`, 300 por defecto; déjalo activo) y desde ahí la web y `/update/latest.json` la sirven igual que antes: los clientes actuales no cambian. Las releases antiguas sin `manifest.json` siguen sincronizándose como hasta ahora (solo el `.exe`). El panel `/admin` queda para bzHarness Mini.

La sincronización solo mantiene en el volumen la **última release estable** (y la prerelease más reciente si es posterior): baja esas y retira las demás carpetas de release (nunca `mini`). Si el volumen ya tiene una estable más nueva que la de GitHub, no baja la de GitHub.
