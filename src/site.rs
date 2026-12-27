//! Plantillas de la web pública: la landing (/) y la página de un release.
//! HTML server-side, sin JS ni dependencias: el botón de descarga apunta a
//! `/update/download/<tag>`, servido por el propio host.

use crate::Release;

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Tamaño legible (bytes → MiB/MB con un decimal).
pub fn human_size(size: u64) -> String {
    if size < 1024 * 1024 { format!("{} KiB", size / 1024) }
    else { format!("{:.1} MiB", size as f64 / 1024.0 / 1024.0) }
}

/// CSS compartido por todas las páginas.
const CSS: &str = r##":root{--bg:#0b0d10;--panel:#12161c;--panel2:#171d26;--line:#232c38;--txt:#e8edf3;--mut:#9aa7b8;--acc:#5eead4;--acc2:#38bdf8;--code:#d9e6f2}
*{box-sizing:border-box}html{scroll-behavior:smooth}
body{margin:0;background:var(--bg);color:var(--txt);font:16px/1.6 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif}
a{color:var(--acc2);text-decoration:none}a:hover{text-decoration:underline}
.wrap{max-width:980px;margin:0 auto;padding:0 24px}
header.nav{position:sticky;top:0;z-index:10;background:rgba(11,13,16,.88);backdrop-filter:blur(8px);border-bottom:1px solid var(--line)}
.nav-in{display:flex;align-items:center;gap:28px;height:60px}
.logo{font-weight:700;font-size:18px;color:var(--txt);display:flex;align-items:center;gap:10px}
.logo .dot{width:10px;height:10px;border-radius:3px;background:linear-gradient(135deg,var(--acc),var(--acc2))}
nav.links{display:flex;gap:20px;margin-left:auto}
nav.links a{color:var(--mut)}nav.links a:hover{color:var(--txt)}
.hero{padding:72px 0 40px}
.hero h1{font-size:clamp(34px,5vw,54px);line-height:1.08;margin:0 0 16px;letter-spacing:-.02em}
.hero h1 .grad{background:linear-gradient(90deg,var(--acc),var(--acc2));-webkit-background-clip:text;background-clip:text;color:transparent}
.hero p.lead{font-size:19px;color:var(--mut);max-width:640px;margin:0 0 28px}
.btn{display:inline-flex;align-items:center;gap:10px;background:var(--acc);color:#06231f;font-weight:700;padding:13px 22px;border-radius:10px;font-size:16px;border:none;cursor:pointer}
.btn:hover{text-decoration:none;filter:brightness(1.08)}
.btn.ghost{background:transparent;color:var(--txt);border:1px solid var(--line)}
.btn.ghost:hover{border-color:var(--acc)}
.cta{display:flex;flex-wrap:wrap;gap:12px;align-items:center}
.cta .meta{color:var(--mut);font-size:14px}
.hero .terms{display:flex;flex-wrap:wrap;gap:8px;margin-top:26px}
.chip{border:1px solid var(--line);background:var(--panel);border-radius:999px;padding:4px 12px;font-size:13px;color:var(--mut)}
section{padding:34px 0}
h2{font-size:26px;letter-spacing:-.01em;margin:0 0 8px}
p.sub{color:var(--mut);margin:0 0 22px;max-width:640px}
.grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(270px,1fr));gap:14px}
.card{background:var(--panel);border:1px solid var(--line);border-radius:14px;padding:20px}
.card h3{margin:0 0 6px;font-size:17px}
.card p{margin:0;color:var(--mut);font-size:15px}
.card .tag{display:inline-block;font-size:12px;color:var(--acc);border:1px solid var(--line);border-radius:999px;padding:2px 9px;margin-bottom:10px}
.steps{display:grid;grid-template-columns:repeat(auto-fit,minmax(220px,1fr));gap:14px;counter-reset:step}
.step{background:var(--panel);border:1px solid var(--line);border-radius:14px;padding:20px;position:relative}
.step::before{counter-increment:step;content:counter(step);position:absolute;top:-12px;left:18px;background:var(--acc);color:#06231f;font-weight:800;width:24px;height:24px;border-radius:50%;display:flex;align-items:center;justify-content:center;font-size:13px}
.step h3{margin:8px 0 6px}.step p{margin:0;color:var(--mut);font-size:15px}
code{font-family:ui-monospace,SFMono-Regular,Consolas,"Liberation Mono",monospace;background:var(--panel2);border:1px solid var(--line);border-radius:6px;padding:1px 6px;font-size:.88em;color:var(--code)}
pre{background:var(--panel);border:1px solid var(--line);border-radius:12px;padding:16px;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere}
table{width:100%;border-collapse:collapse;background:var(--panel);border:1px solid var(--line);border-radius:12px;overflow:hidden}
th,td{text-align:left;padding:12px 14px;border-bottom:1px solid var(--line);font-size:15px}
th{color:var(--mut);font-weight:600}
.release{border:1px solid var(--line);border-radius:12px;padding:16px;margin:12px 0;background:var(--panel)}
.release .top{display:flex;justify-content:space-between;gap:12px;flex-wrap:wrap;align-items:baseline}
.release .meta{color:var(--mut);font-size:14px}
footer{border-top:1px solid var(--line);padding:26px 0 40px;color:var(--mut);font-size:14px}
footer .wrap{display:flex;gap:18px;flex-wrap:wrap;justify-content:space-between}
@media(max-width:640px){nav.links{display:none}.hero{padding:48px 0 28px}}"##;

/// Landing: hero con descarga del último release, qué es, funcionalidades,
/// cómo funciona el auto-update y lista de releases.
pub fn landing(latest: Option<&Release>, all: &[Release]) -> String {
    let mut h = String::from(r##"<!doctype html><html lang="es"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>bzHarness — agente LLM local en un único ejecutable</title>
<meta name="description" content="bzHarness: harness local de agentes LLM. Un único ejecutable, sin Node ni Electron, con chat, herramientas, navegador integrado y auto-update.">
<style>"##);
    h.push_str(CSS);
    h.push_str(r##"</style></head><body>
<header class="nav"><div class="wrap nav-in"><a class="logo" href="/"><span class="dot"></span>bzHarness</a>
<nav class="links"><a href="#que-es">Qué es</a><a href="#funcionalidades">Funcionalidades</a><a href="#actualizaciones">Actualizaciones</a><a href="#releases">Releases</a></nav></div></header>
<main class="wrap">
<section class="hero">
<h1>Un agente LLM que trabaja en tu equipo, <span class="grad">en un único ejecutable</span>.</h1>
<p class="lead">Chat local con un modelo a tu elección, herramientas de ficheros, shell y navegador, y auto-actualización. Sin Node, sin Electron, sin instalador.</p>
<div class="cta">"##);
    match latest {
        Some(r) => {
            h.push_str(&format!(r##"<a class="btn" href="/update/download/{tag}" download>↓ Descargar {asset}</a>
<a class="btn ghost" href="/update/{tag}">Ver release</a>
<span class="meta">Última versión: {name} · {published_at} · {size} · SHA-256 <code>{sha256}</code></span>"##,
                tag = esc(&r.tag), asset = esc(&r.asset), name = esc(&r.name),
                published_at = esc(&r.published_at), size = human_size(r.size), sha256 = esc(&r.sha256)));
        }
        None => {
            h.push_str(r##"<span class="meta">Aún no hay releases publicados.</span>"##);
        }
    }
    h.push_str(r##"</div><div class="terms"><span class="chip">Windows x64</span><span class="chip">Ejecutable portable</span><span class="chip">Sin API key: tu suscripción ChatGPT o Copilot</span><span class="chip">Solo 127.0.0.1</span><span class="chip">Auto-update</span></div></section>

<section id="que-es"><h2>Qué es bzHarness</h2>
<p class="sub">Un harness local de agentes: el modelo habla contigo en un chat y, cuando hace falta, ejecuta herramientas reales en la carpeta de trabajo que tú elijas. Las herramientas de fichero nunca salen de esa carpeta; el shell arranca dentro de ella. Todo queda registrado en la sesión.</p>
<div class="grid">
<div class="card"><h3>Chat con el modelo</h3><p>Streaming en vivo, razonamiento visible, métricas de tokens por turno y compactación automática del historial cuando la ventana se llena.</p></div>
<div class="card"><h3>Herramientas</h3><p><code>file_read</code>, <code>file_write</code>, <code>file_edit</code>, <code>shell_exec</code>, <code>glob_files</code>, <code>grep_files</code>, <code>web_search</code>, <code>web_fetch</code>, <code>image_read</code> y servidores MCP.</p></div>
<div class="card"><h3>Modos Plan y Build</h3><p>En Plan el agente solo lee y entrega un plan; en Build ejecuta los cambios y los verifica. El modo se elige por sesión y se recuerda.</p></div>
<div class="card"><h3>Proveedores</h3><p>OpenAI Codex (tu suscripción ChatGPT, sin API key), GitHub Copilot y cualquier servidor compatible con <code>/v1/chat/completions</code>: OpenRouter, Ollama, LM Studio, vLLM…</p></div>
<div class="card"><h3>Navegador integrado</h3><p>Comprueba HTML local en Chrome/Edge headless con DOM real y capturas, o pilota un Chrome visible por CDP. La UI incluye un panel de navegador compartido.</p></div>
<div class="card"><h3>Todo en local</h3><p>El servidor escucha solo en <code>127.0.0.1</code>. Las claves y tokens viven en tu carpeta de configuración; nada sale de tu equipo salvo las llamadas al proveedor que elijas.</p></div>
</div></section>

<section id="funcionalidades"><h2>Funcionalidades</h2><p class="sub">Lo que hace en la práctica:</p>
<div class="grid">
<div class="card"><span class="tag">Sesiones</span><h3>Sesiones por carpeta</h3><p>Cada chat se abre sobre una carpeta de trabajo, con su historial guardado y recuperable. Varias sesiones pueden trabajar a la vez, incluso en carpetas distintas.</p></div>
<div class="card"><span class="tag">Contexto</span><h3>Compactación automática</h3><p>Cuando el historial crece, un resumen generado por el modelo conserva los criterios de cierre y la cola reciente intacta.</p></div>
<div class="card"><span class="tag">Seguridad</span><h3>Aprobación de comandos</h3><p>Puedes exigir aprobación manual de los comandos de shell desde la interfaz, y parar ejecuciones en curso.</p></div>
<div class="card"><span class="tag">Métricas</span><h3>Velocidad real</h3><p>tok/s de generación, tiempo al primer token y uso de la caché KV por turno, además de la cuota de Copilot o del plan Codex.</p></div>
<div class="card"><span class="tag">Memoria</span><h3>Memoria persistente</h3><p>Preferencias y decisiones de proyecto que el agente recuerda entre sesiones, sin guardar secretos.</p></div>
<div class="card"><span class="tag">Agentes</span><h3>Tarjetas de agentes</h3><p>Crea agentes con rol (plan, desarrollo, pruebas…), modelo y dependencias, y consúltalos desde el chat.</p></div>
</div></section>

<section id="actualizaciones"><h2>Actualizaciones</h2>
<p class="sub">La app consulta este dominio antes que GitHub. Si hay una versión nueva, aparece una píldora abajo a la derecha; al pulsarla se descarga, se verifica el SHA-256 y se instala sin reinstalar nada.</p>
<div class="steps">
<div class="step"><h3>Detecta</h3><p>Compara el commit incrustado en tu build con el del último release publicado.</p></div>
<div class="step"><h3>Descarga</h3><p>El ejecutable se baja desde aquí (<code>/update/download/&lt;tag&gt;</code>) y se comprueba su SHA-256.</p></div>
<div class="step"><h3>Instala</h3><p>Un helper renombra el exe en uso a <code>.old</code>, coloca el nuevo y relanza la app.</p></div>
<div class="step"><h3>Respaldo</h3><p>Si este dominio no responde, el cliente cae a GitHub (<code>katobesto/bzHarness-release</code>).</p></div>
</div></section>

<section id="releases"><h2>Releases</h2><p class="sub">Descarga directa desde este dominio. Si prefieres, también están en <a href="https://github.com/katobesto/bzHarness-release">GitHub Releases</a>.</p>"##);
    if all.is_empty() {
        h.push_str("<p class=\"sub\">Aún no hay releases publicados.</p>");
    }
    for r in all {
        h.push_str(&format!(r##"<div class="release"><div class="top"><a href="/update/{tag}"><strong>{name}</strong></a><span class="meta">{published_at} · {size} · commit <code>{commit}</code></span></div>
<p><a href="/update/download/{tag}" download>↓ Descargar {asset}</a> · SHA-256 <code>{sha256}</code></p></div>"##,
            tag = esc(&r.tag), name = esc(&r.name), published_at = esc(&r.published_at),
            size = human_size(r.size), commit = esc(&r.commit), asset = esc(&r.asset), sha256 = esc(&r.sha256)));
    }
    h.push_str(r##"</section></main>
<footer><div class="wrap"><span>bzHarness · <a href="https://github.com/katobesto/bzHarness">código fuente</a> · <a href="https://github.com/katobesto/bzHarness-release">releases</a></span><span>Ejecutables no firmados: Windows puede mostrar SmartScreen la primera vez.</span></div></footer>
</body></html>"##);
    h
}

/// Página de un release concreto: descarga, hash y notas.
pub fn release_page(r: &Release) -> String {
    let mut h = String::from(r##"<!doctype html><html lang="es"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>"##);
    h.push_str(&esc(&r.name));
    h.push_str(r##" · bzHarness</title><style>"##);
    h.push_str(CSS);
    h.push_str(r##"</style></head><body>
<header class="nav"><div class="wrap nav-in"><a class="logo" href="/"><span class="dot"></span>bzHarness</a>
<nav class="links"><a href="/">Inicio</a><a href="/#releases">Releases</a></nav></div></header>
<main class="wrap"><section>
<h1>"##);
    h.push_str(&esc(&r.name));
    h.push_str("</h1>");
    h.push_str(&format!(r##"<p class="sub"><code>{tag}</code> · {published_at} · commit <code>{commit}</code></p>
<div class="cta"><a class="btn" href="/update/download/{tag}" download>↓ Descargar {asset}</a>
<span class="meta">{size} · SHA-256 <code>{sha256}</code></span></div>
<h2 style="margin-top:36px">Notas</h2><pre>{notes}</pre>
<p><a href="/">← Volver a bzHarness</a></p></section></main>
<footer><div class="wrap"><span>bzHarness · <a href="https://github.com/katobesto/bzHarness-release">releases en GitHub</a></span></div></footer>
</body></html>"##,
        tag = esc(&r.tag), published_at = esc(&r.published_at), commit = esc(&r.commit),
        asset = esc(&r.asset), size = human_size(r.size), sha256 = esc(&r.sha256), notes = esc(&r.notes)));
    h
}