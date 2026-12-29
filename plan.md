# Plan: publicación directa de versiones de bzHarness

## Estado de implementación — 29/12/2026

**Implementado y comprobado localmente:** panel y login, publicación multipart por API y panel, hash SHA-256, validación PE x64, almacenamiento atómico, descargas en streaming, edición de notas, bloqueo de versiones estables inferiores y compatibilidad del manifiesto existente. Las pruebas HTTP cubren publicaciones válidas e inválidas, prereleases, autenticación/CSRF, reintentos, descargas anteriores y persistencia tras reinicio. El publicador actualizado se ha probado con PowerShell 7 contra un servidor local y un EXE real ya distribuido, sin ejecutarlo ni publicar en producción.

**Despliegue pendiente de comprobar:** copia del volumen, configuración de las credenciales privadas de Coolify y prueba de una actualización real en Windows. El mirror legacy permanece disponible mientras no se habiliten las credenciales de publicación directa; se desactiva automáticamente al activarlas. No se retira todavía GitHub Releases ni el fallback de los clientes anteriores. Ver README para los pasos de activación. No se ha ejecutado una instalación real del cliente ni se han publicado binarios en producción durante estas pruebas.

## 1. Objetivo

Simplificar `bzHarness-update` (bzsite). Convertirlo en la fuente principal y autónoma de distribución de bzHarness, sin depender de un repositorio intermedio de releases ni de consultas periódicas a GitHub.

Mantener la página pública actual, sus capturas, el botón de descarga y la API de actualización que ya consumen las instalaciones existentes. Añadir un panel de administración privado y una API de publicación para automatizar las subidas desde el equipo de desarrollo.

Flujo objetivo:

```text
Equipo de desarrollo ── EXE + versión + notas ──► bzHarness-update (Coolify)
                         panel /admin o API           │
                                                       ▼
                                              Volumen /releases
                                                       │
                                    ┌──────────────────┴─────────────────┐
                                    ▼                                    ▼
                             Web pública                         Auto-update del cliente
```

No se necesita compilar en Coolify, desplegar una nueva imagen por cada versión de bzHarness, ni crear un servicio web adicional. GitHub seguirá alojando el código fuente del proyecto; no será necesario para distribuir nuevas versiones.

## 2. Punto de partida

- `src/main.rs`: servidor Rust/Axum, página de producto (HTML/CSS), páginas de release, API y descarga.
- `src/sync.rs`: sincronización periódica con el repositorio público `katobesto/bzHarness-release`. Actualmente admite tags con y sin prefijo `rust-`.
- `Dockerfile`: ejecutable `bzsite` y capturas en `/app/assets`; volumen persistente `/releases`.
- `BZH_SYNC_SECONDS=300` en la imagen por defecto (ajustable en el despliegue; 0 deshabilita la sincronización).
- Cada release se almacena como `/releases/<tag>/release.json` y su ejecutable. El manifiesto incluye tag, nombre, fecha, commit, asset, tamaño, SHA-256, notas y estado prerelease.
- `GET /`, `GET /update/latest.json`, `GET /update/<tag>`, `GET /update/download/<tag>` y `GET /health` ya existen.

La aplicación bzHarness consulta primero el dominio propio y usa GitHub como respaldo cuando este no le da un manifiesto utilizable. Actualmente compara el commit del release con su commit instalado; una diferencia no garantiza que la versión sea más reciente. No modificar ese contrato de forma incompatible.

## 3. Panel de administración

- [ ] Crear `GET /admin`: acceso privado mediante autenticación.
- [ ] Crear un formulario de publicación con:
  - Número de versión (SemVer, p. ej. `0.3.0`).
  - Commit corto de la compilación, para mantener el identificador que entiende el actualizador.
  - Nombre/título de la versión y notas de cambios.
  - Ejecutable Windows x64 portable.
  - Opción prerelease, desactivada por defecto.
  - Previsualización, progreso de subida y confirmación de publicación.
- [ ] Mostrar lista de versiones existentes con fecha, tamaño, hash y estado (estable/prerelease). Identificar claramente la última versión estable y ofrecer enlaces de descarga.
- [ ] Permitir editar solo metadatos de presentación/notas, sin alterar el tag, hash ni binario de una versión publicada. No sobrescribir una versión publicada; si hay una compilación diferente, publicar una nueva.
- [ ] Mantener la web pública con su aspecto actual. El listado y el botón de descarga deben alimentarse de las releases del volumen, sin depender de GitHub.
- [ ] Una vez publicado, la nueva versión estable debe aparecer inmediatamente en la web y API, sin esperar a la caché ni reiniciar el servicio.

## 4. Almacenamiento y publicación segura

Reutilizar el almacenamiento en archivos existente. No introducir una base de datos si no es necesaria.

- [ ] Extraer un servicio común de publicación que utilicen tanto el panel como la API.
- [ ] Validar versión, commit (siete caracteres hexadecimales para los tags actuales), nombre del fichero, tamaño máximo configurable y extensión/formato Windows PE, sin ejecutar el archivo. Generar el tag en el servidor (p. ej. `v0.3.0-abcdef1`); no admitir separadores de ruta, rutas absolutas ni nombres arbitrarios para el directorio.
- [ ] Recibir el archivo en streaming, con límites explícitos de tamaño, tiempo y espacio disponible. Escribir en un directorio temporal dentro del mismo volumen, no en memoria.
- [ ] Calcular tamaño y SHA-256 en el servidor durante la subida, comparando el hash proporcionado por la herramienta de publicación si existe. Generar `release.json` con fecha UTC asignada por el servidor y los metadatos validados.
- [ ] Publicación atómica: solo hacer visible la carpeta definitiva cuando el ejecutable y manifiesto estén completos. Serializar/conflictar publicaciones simultáneas para el mismo tag; rechazar duplicados que no coincidan. Limpiar temporales tras fallo o cancelación. Invalidar la caché únicamente tras publicar correctamente.
- [ ] Mantener compatibilidad con los formatos de tag y manifiestos antiguos; preservar versiones ya sincronizadas.
- [ ] Servir los EXE por streaming real desde disco (actualmente `download` lee el archivo completo en memoria). Conservar Content-Length, Content-Disposition y la URL de descarga existente.
- [ ] Escapar textos y valores al generar HTML. Las notas no deben permitir ejecutar scripts. No exponer temporales, secretos, listados arbitrarios del volumen ni rutas privadas.
- [ ] No implementar borrado masivo ni retrocesos automáticos en esta primera fase. Conservar anteriores para soporte y recuperación manual. Una corrección se distribuye con un nuevo tag; cambiar la última versión a una antigua podría provocar downgrades con clientes existentes.

## 5. Seguridad del panel y API

- [ ] Autenticación de administrador simple, sin sistema multiusuario complejo. Credenciales configuradas como secretos de Coolify; guardar hash de contraseña robusto, nunca la contraseña en el repositorio ni en logs.
- [ ] HTTPS en el dominio público; sesión con cookie Secure, HttpOnly, SameSite y caducidad; protección CSRF en las operaciones del panel; límite de intentos de login. Comprobar autorización en cada ruta administrativa, no solo en la pantalla de login.
- [ ] API de publicación con un token independiente y exclusivo para subir versiones, mediante Authorization: Bearer. Configuración por secreto de entorno, revocable y rotatorio. No reutilizar un PAT de GitHub ni exponer el token al navegador público.
- [ ] Registrar las publicaciones (fecha, vía panel/API, tag, tamaño, hash y resultado), sin registrar credenciales ni el contenido del binario.
- [ ] Mantener las rutas de lectura y descarga públicas y sin autenticación.

Configuración propuesta: `BZH_ADMIN_PASSWORD_HASH`, `BZH_SESSION_SECRET`, `BZH_PUBLISH_TOKEN`, `BZH_MAX_UPLOAD_BYTES`. Si faltan los secretos, deshabilitar la parte administrativa de forma segura; las rutas públicas deben seguir funcionando. Documentar cómo generar y rotar dichos secretos sin incluir sus valores.

## 6. API y publicación desde bzHarness

- [ ] Implementar `POST /api/admin/releases` (multipart/form-data con campos version, commit, name, notes, prerelease, asset y sha256 opcional). Responder con tag, URL, tamaño y SHA-256 en caso de éxito. Errores claros: 400 metadatos inválidos, 401/403 autenticación, 409 tag existente, 413 exceso de tamaño y errores controlados de almacenamiento.
- [ ] Reutilizar exactamente la misma validación y publicación atómica que el panel. Permitir reintentos idempotentes cuando tag y hash coincidan; rechazar si difieren.
- [ ] En el repositorio privado `bzHarness`, adaptar `scripts/publish-release.ps1`: conservar compilación local con Cargo y los parámetros de versión/notas; calcular hash, obtener commit y subir directamente a la API mediante HTTPS.
- [ ] Leer el token de una variable de entorno local (p. ej. `BZH_PUBLISH_TOKEN`), sin ponerlo en argumentos visibles ni en el repositorio. Mantener `-DryRun` sin publicación. Verificar la respuesta y consultar el manifiesto público después de la subida.
- [ ] El script no debe necesitar `gh release create`, un PAT de GitHub ni minutos de GitHub Actions para publicar una versión.
- [ ] Mantener inicialmente las rutas y JSON de auto-update actuales. Para clientes nuevos, revisar en una fase separada una comparación monotónica de versiones/builds que impida downgrades, y eliminar el fallback a GitHub cuando el dominio sea la única fuente de distribución. Los clientes existentes pueden conservarlo durante la transición.

## 7. Migración y despliegue

1. Hacer copia del volumen persistente de releases y confirmar que las versiones existentes se sirven antes del cambio.
2. Implementar panel, publicación común y API en una rama de desarrollo. Probar localmente con un volumen desechable y binarios de prueba.
3. Desplegar la imagen nueva en Coolify con los secretos, volumen existente y límites de subida acordes al tamaño del ejecutable. Comprobar página pública, assets, descarga y manifiesto antes de publicar.
4. Deshabilitar la sincronización automática configurando `BZH_SYNC_SECONDS=0` antes de activar la publicación directa, y verificar que no hay un ciclo de sincronización activo. Evitar que el mirror y el publicador escriban a la vez.
5. Publicar una release de prueba (prerelease) por panel y otra por API. Comprobar que no reemplazan la última estable.
6. Publicar la siguiente release estable real por el nuevo sistema. Verificar que la misma tag/hash aparecen en la web, el manifiesto y la descarga, y que una instalación de prueba del cliente actual detecta y aplica la actualización.
7. Tras verificar el flujo y mantener una copia de seguridad, retirar `sync.rs` y la configuración de GitHub del servidor. Actualizar README, Dockerfile y script de publicación. No borrar `bzHarness-release` ni sus assets durante la migración: conservarlo como respaldo histórico para clientes anteriores hasta decidir su retirada.
8. Documentar recuperación: volver temporalmente a la imagen anterior o restaurar el volumen desde copia; evitar anunciar una versión antigua como nueva.

## 8. Criterios de aceptación

- [ ] Web pública y capturas intactas; el botón de descarga y el listado reflejan el volumen local.
- [ ] Un administrador puede subir EXE + versión + notas, ver el resultado y descargarlo.
- [ ] Un script local puede hacer lo mismo con token, sin depender de GitHub Releases.
- [ ] Sin autenticación o con token incorrecto no se puede publicar ni modificar releases.
- [ ] Rechazo de rutas manipuladas, archivos no válidos, versiones duplicadas conflictivas, hash incorrecto y subidas excesivas; cancelación o falta de espacio no deja releases visibles a medias.
- [ ] Prerelease no se anuncia como última estable. La caché se invalida al publicar. Reiniciar/recrear el contenedor conserva todas las releases.
- [ ] El hash y tamaño descargados coinciden con el manifiesto. El cliente Windows actual detecta e instala una nueva build en un perfil de prueba.
- [ ] Con la sincronización desactivada no se realizan consultas periódicas a GitHub y publicar no requiere un despliegue.
- [ ] Pruebas automáticas de validación, autorización, publicación atómica, compatibilidad del manifiesto y descargas; prueba manual del formulario y del script en Windows.

## 9. Orden de ejecución recomendado

Primero el servidor y la publicación local; después el panel; luego la API y el script PowerShell; por último la transición de los clientes y la retirada del mirror. Priorizar una arquitectura pequeña: un contenedor, un volumen, una API y una web. No introducir microservicios ni dependencias externas sin necesidad.

Este documento es un plan de implementación: no implica cambios del código ni del despliegue hasta ejecutar las fases anteriores.
