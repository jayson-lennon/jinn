# Export an applet as a standalone file

An export is **one HTML file that opens from `file://`**, carrying
every library, font, and data file the page uses. It is how an applet
leaves the machine — sent to someone, kept after jinn is gone, opened
by double-click. The saved applet stays as it is.

Saving, listing, and opening applets is [`applets.md`](applets.md).

## The workflow

The sections below carry the procedure in full, every page shape as a
before and an after. Work the sections the page has.

1. **Read the page** (`~/.local/share/jinn/applets/<id>/index.html`)
   and list what it references: `/vendor/` scripts, `/vendor/`
   stylesheets and their `media`, KaTeX, a three.js import map, sibling
   files, any `fetch(` of a sibling.
2. **Get the library bytes** (§2). Serve any HTML file with the `canvas`
   tool; the first call starts the server and the result names its URL.
   Fetch `/vendor/<path>` from that address. Fonts and images are bytes
   (§3).
3. **Build the file**, section by section for what you found: inline
   scripts (§4), stylesheets with `media` (§5), KaTeX's fonts as data
   URLs (§6), three.js as one classic script (§7), a fetched sibling as
   a constant (§8).
4. **Write it to the current working directory** as `<id>.html`. A
   re-export overwrites.
5. **Prove it** (§10): open the file by `file://` in a browser and
   confirm it renders, made no `http(s)` requests, and logged no errors.
   A page with fonts is checked in Firefox as well as Chromium.
6. **Report the path.** One line: `wrote /home/me/proj/<id>.html`.

# The shapes, before and after

Each section below is one shape a page can have, as the **before** from
the applet or the vendored file and the **after** that stands in the
export. Work the sections the page has, in order, then prove the result.

### 1. Why a saved applet needs jinn

A saved applet is a directory: `index.html` plus its data files, served
by jinn. `index.html` points at libraries by absolute path —
`/vendor/chartjs/chart.umd.js`, `/vendor/katex/katex.min.css` — and
those resolve through the server. Open the same file from disk and the
page is blank, unstyled, or missing its charts.

The export puts each library's text inside the tag that referenced it
and brings every sibling file inside too. The result opens by
double-click, attaches to an email, and outlives jinn.

### 2. Getting the library bytes

The vendored libraries live in the jinn binary. A running jinn serves
them at `/vendor/<path>`.

**Start the server with the `canvas` tool.** Serve any HTML file with
it — the applet's own `index.html` works — and the first call starts the
server. The result names the URL: `Serving … at http://<host>:<port>`.
Use that address exactly as returned. Fetch what the page references:

```
curl -sS -o chart.umd.js http://<host>:<port>/vendor/chartjs/chart.umd.js
```

The server gzips the library files and `curl` inflates them, so each
file you land is the text the browser receives. `canvas.css` comes off
the same route as plain text. One `canvas` call serves the whole export.

An applet's `/vendor/` references resolve on the web UI's origin, so
`http://127.0.0.1:<webui-port>/vendor/<path>` serves the same tree with
the same headers.

**From a jinn source checkout.** The same tree is committed under
`crates/slices/jinn-canvas/resources/vendor/`. `vendor-manifest.toml`
there gives each npm file's `served` path and `encoding`:

```toml
[[assets]]
served = "chartjs/chart.umd.js"
encoding = "gzip"

[[assets]]
served = "katex/fonts/KaTeX_AMS-Regular.woff2"
encoding = "identity"
```

A `gzip` row is compressed on disk; `gunzip -c` gives the text. An
`identity` row is the file as served; copy it. Every `.js` and `.css`
is gzip except `canvas.css` and `canvas-telemetry.js`, which are jinn's
own and sit in the same directory with no manifest row. Fonts and
license files are identity. The vendored data file
`worldatlas/countries-110m.json` is gzip too — it is text. The first
two bytes settle it: `1f 8b` is gzip, `2f 2a` is `/*`, `7b` is `{`.

`jolt/jolt-physics.wasm-compat.js` is the one asset over 2 MB (3.2 MB
raw, 0.9 MB gzipped). It is still one JS text file with the WASM
inlined as base64; nothing about its handling differs from any other
gzip row except size. Serve it with `curl` as above and move on to §11.

### 3. Fonts and images are bytes

Read a font or an image with a tool that reads **bytes**. A text read
decodes UTF-8, and every byte that is not valid UTF-8 becomes U+FFFD:

```
$ wc -c KaTeX_AMS-Regular.woff2
28076
$ wc -c <<< "$(cat KaTeX_AMS-Regular.woff2)"      # read as text
50774
```

28,076 bytes went in and 50,774 came out, carrying 11,568 replacement
characters. Chromium's font sanitizer accepts the first few faces of
such a file; Firefox rejects every one:

```
downloadable font: rejected by sanitizer (font-family: "KaTeX_AMS" ...)
```

Base64 the file with a binary tool and the font is intact:

```
$ base64 -w 0 KaTeX_AMS-Regular.woff2
d09GMgABAAAAAG2sAA4AAAAA+ZAAAG1TAAEAAAAA...
```

Every vendored `.js` and `.css` is valid UTF-8, so a text read of any
of them is byte-exact and a shell text pass inlines them safely. A page's own
sibling image is bytes, under the same rule as a font.

### 4. Plain scripts

`calorie-counter`, lines 7–9 of its `index.html`:

```html
  <link rel="stylesheet" href="/vendor/canvas.css">
  <script src="/vendor/vue/vue.global.prod.js"></script>
  <script src="/vendor/chartjs/chart.umd.js"></script>
```

**After** — each `<script src>` is a `<script>` holding the library's
text, at the same position, in the same order. The `<link>` is §5:

```html
  <style>
  /* canvas.css, verbatim — §5 */
  :root { color-scheme: light dark; --jinn-bg: ...; }
  ...
  </style>
  <script>
  var Vue = (function (exports) { ... })(this.Vue = this.Vue || {});
  ...the whole vue.global.prod.js...
  </script>
  <script>
  /*!
   * Chart.js v4.6.1
   * https://www.chartjs.org
   ...
  !*/
  (function (global, factory) { ... })(this, function (exports) { ... });
  ...the whole chart.umd.js...
  </script>
```

The library's text is verbatim. Position is kept because load order is
observable: the page's own `<script>` further down runs after these,
and a library that depends on an earlier one must still find it.

A library is large — Vue 170 KB, Chart.js 210 KB, Mermaid 5.5 MB — too
large for a shell argument (`awk -v`, `sed`, an environment variable):
the call fails with `Argument list too long`. Read the file from inside
the tool that does the replacement: a script's own file read, an
editor's insert-file, a templating step.

A page with only `canvas.css` (`alphabet-party`,
`llm-diffusion-search`) has nothing for this section; §5 is its whole
export.

### 5. Stylesheets, and `media`

A `<link rel="stylesheet" href="/vendor/...">` becomes a `<style>`
holding the stylesheet's text. The `media` attribute moves with it.

The canvas template's highlight.js pair:

```html
  <link rel="stylesheet" href="/vendor/highlightjs/github.min.css" media="(prefers-color-scheme: light)">
  <link rel="stylesheet" href="/vendor/highlightjs/github-dark.min.css" media="(prefers-color-scheme: dark)">
```

**After:**

```html
  <style media="(prefers-color-scheme: light)">
  pre code.hljs{color:#24292e;...}  /* github.min.css, verbatim */
  </style>
  <style media="(prefers-color-scheme: dark)">
  pre code.hljs{color:#c9d1d9;...}  /* github-dark.min.css, verbatim */
  </style>
```

Without `media` both palettes apply at once and a dark-mode user gets
light colours. Every other attribute on the `<link>` — `type`, `title`
— moves the same way. A stylesheet with no `media` becomes a bare
`<style>`, as `canvas.css` does:

```html
  <link rel="stylesheet" href="/vendor/canvas.css">
```

```html
  <style>
  /* canvas.css, verbatim — the web UI's light/dark palettes */
  ...
  </style>
```

A stylesheet whose text contains `</style>` inside a string would end
the block early. None of the vendored ones does; a page's own CSS takes
one grep to check.

### 6. KaTeX — fonts inside the stylesheet

KaTeX is `katex.min.js` (a plain script, §4) and `katex.min.css`, whose
`@font-face` rules point at fonts by relative path:

```css
@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2"),url(fonts/KaTeX_AMS-Regular.woff) format("woff"),url(fonts/KaTeX_AMS-Regular.ttf) format("truetype")}
```

Served from `/vendor/katex/katex.min.css`, `fonts/...` resolves to
`/vendor/katex/fonts/...`. Two changes, both inside the stylesheet's
text:

1. **Each `url(...)` becomes a data URL** holding the font's bytes (§3).
   The path is relative to the stylesheet's own directory on the
   server: `fonts/KaTeX_AMS-Regular.woff2` is
   `/vendor/katex/fonts/KaTeX_AMS-Regular.woff2`.
2. **The `.woff` and `.ttf` entries come out.** The vendored set has the
   `.woff2` only, and the browser takes the first format it supports.

**After:**

```css
@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(data:font/woff2;base64,d09GMgABAAAAAG2sAA4AAAAA+ZAAAG1TAAEAAAAA...) format("woff2")}
```

There are twenty faces (`AMS`, `Caligraphic` ×2, `Fraktur` ×2, `Main`
×4, `Math` ×2, `SansSerif` ×4, `Script`, `Size1`–`Size4`, `Typewriter`),
each with one `.woff2`. All twenty go in: about 260 KB of font, about
350 KB of base64, a page of roughly 900 KB.

The rule for any vendored stylesheet: every `url(<relative path>)`
resolves against the stylesheet's directory on the server, and the file
it names goes in as a data URL. Among the vendored set only KaTeX has
such references.

### 7. three.js — ES modules into one classic script

three.js ships as ES modules. The page carries an import map, and its
scene code is a `<script type="module">` that imports from `'three'`
and from addon files that import from `'three'` themselves. An inline
`<script>` has no `import`, and a module cannot import another inline
module.

The export rebuilds the global build three.js shipped until r160 from
the vendored modules, inside the page. Each file's first and last
statement change; its body is verbatim.

#### 7a. The target shape

`scene-camera-lab`, lines 85–90 and 129–131:

```html
  <script type="importmap">
  {
    "imports": { "three": "/vendor/three/three.module.min.js" },
    "scopes": { "/vendor/three/": { "three": "/vendor/three/three.module.min.js" } }
  }
  </script>
```

```html
  <script type="module">
    import * as THREE from 'three';
    import { OrbitControls } from '/vendor/three/addons/controls/OrbitControls.js';
    ...
```

**After** — the import map is gone. In the module script's place stand
two classic scripts, the library bundle and then the page's code:

```html
  <script>
  var THREE = {};
  /* core, main module, each addon the page imports — §7b–7d */
  Object.assign(THREE, (function(THREE){ ...core body...; return {...}; })(THREE));
  Object.assign(THREE, (function(THREE){ ...main module body...; return {...}; })(THREE));
  Object.assign(THREE, (function(THREE){ ...OrbitControls body...; return { OrbitControls }; })(THREE));
  </script>
  <script>
    /* the page's scene code, imports removed — §7e */
    const controls = new OrbitControls(camera, renderer.domElement);
    ...
  </script>
```

Each file becomes a function that receives `THREE`, binds what it
imported as local names, runs its body, and returns its exports, which
merge onto `THREE`. The order is fixed: core, then the main module
(it imports from core), then addons (they import from `THREE`).

#### 7b. Core

`three.core.min.js`: a license comment, the body
(`const t="185",e={LEFT:0,MIDDLE:1,...}`), and one export list at the
end:

```js
export{st as ACESFilmicToneMapping,w as AddEquation,$ as AddOperation,...,li as yieldToMain};
```

Core imports nothing. The `export{` list becomes the function's return
object, each `internal as Public` becoming `Public:internal`:

```js
Object.assign(THREE, (function(THREE){
  /**
   * @license
   * Copyright 2010-2026 Three.js Authors
   * SPDX-License-Identifier: MIT
   */
  const t="185",e={LEFT:0,MIDDLE:1,RIGHT:2,ROTATE:0,DOLLY:1,PAN:2},...;
  ...the whole core body, verbatim...
  return {ACESFilmicToneMapping:st, AddEquation:w, AddOperation:$, /* ...every name... */ yieldToMain:li};
})(THREE));
```

#### 7c. The main module

`three.module.min.js` has three statements to handle. From the top of
the file: the import, the re-export, 353 KB of body, the plain export
last.

The import:

```js
import{Matrix3 as e,Vector2 as t,Color as n,Vector3 as i,mergeUniforms as r,...,probeAsync as yn}from"./three.core.min.js";
```

Immediately after it, the re-export:

```js
export{st as ACESFilmicToneMapping,w as AddEquation,...}from"./three.core.min.js";
```

The plain export, the file's last statement:

```js
export{AdditiveAnimationBlendMode,AlwaysStencilFunc,AmbientLight,...,W as warnOnce};
```

The re-export names what core already put on `THREE`. Delete it whole,
from `export` to `;` inclusive. Deleting only the `export{...}` part
leaves `from"./three.core.min.js";` standing in a classic script:

```
Uncaught SyntaxError: Unexpected string
```

The import binds 197 names, the re-export lists 245, the plain export
196 — all on one 365 KB line. Split each list on commas and transform
every item: `internal as Public` in the import becomes
`const internal = THREE.Public`; a bare name in an export list is
itself in the return object; `internal as Public` in an export list
becomes `Public:internal`.

The import at the top becomes local bindings, one per name:

```js
Object.assign(THREE, (function(THREE){
  const e = THREE.Matrix3, t = THREE.Vector2, n = THREE.Color, i = THREE.Vector3, r = THREE.mergeUniforms, /* ...every imported name... */ yn = THREE.probeAsync;
  ...the whole main-module body, verbatim...
  return {AdditiveAnimationBlendMode, AlwaysStencilFunc, AmbientLight, /* ...the plain export list... */ warnOnce:W};
})(THREE));
```

#### 7d. Addons

Every addon under `three/addons/` imports from `'three'` by name and
exports the classes it defines. `OrbitControls.js` opens with an import
that spans ten lines:

```js
import {
	Controls,
	MOUSE,
	Quaternion,
	Spherical,
	TOUCH,
	Vector2,
	Vector3,
	Plane,
	Ray,
	MathUtils
} from 'three';
```

and ends:

```js
export { OrbitControls };
```

**After** — one binding per imported name, the body, the export as the
return:

```js
Object.assign(THREE, (function(THREE){
  const Controls = THREE.Controls, MOUSE = THREE.MOUSE, Quaternion = THREE.Quaternion,
        Spherical = THREE.Spherical, TOUCH = THREE.TOUCH, Vector2 = THREE.Vector2,
        Vector3 = THREE.Vector3, Plane = THREE.Plane, Ray = THREE.Ray, MathUtils = THREE.MathUtils;
  ...the whole OrbitControls body, verbatim...
  return { OrbitControls };
})(THREE));
```

The addons are unminified, so their imports span lines. Match from
`import` to the closing `from 'three';` across them.

**An addon that imports another addon.** `GLTFLoader.js`:

```js
import {
  ...
} from 'three';
import { toTrianglesDrawMode } from '../utils/BufferGeometryUtils.js';
import { clone } from '../utils/SkeletonUtils.js';
```

`BufferGeometryUtils.js` and `SkeletonUtils.js` are addons with the same
shape as OrbitControls. Bundle each before the addon that imports it,
and bind its export from `THREE`:

```js
const toTrianglesDrawMode = THREE.toTrianglesDrawMode;
const clone = THREE.clone;
```

Order for a page using `GLTFLoader`: core, main module,
`BufferGeometryUtils`, `SkeletonUtils`, `GLTFLoader`.

The post-processing addons import each other the same way, so a page
using bloom bundles in this order: core, main module, `Pass.js`,
`CopyShader.js`, `LuminosityHighPassShader.js`, `ShaderPass.js`,
`MaskPass.js`, `EffectComposer.js`, `RenderPass.js`, `UnrealBloomPass.js`.
Each one's named imports from `three` and from the addons before it
become `const` bindings at the top of its function, exactly as
`OrbitControls` above; each returns what the next one imports
(`ShaderPass.js` returns `{ ShaderPass }`, `CopyShader.js` returns
`{ CopyShader }`, and so on). `SVGLoader.js` imports only from `three`
and bundles like `OrbitControls`.

#### 7e. The page's module script

The page's `<script type="module">` becomes a classic `<script>` after
the bundle, with its import lines rewritten and the rest unchanged:

```js
import * as THREE from 'three';
import { OrbitControls } from '/vendor/three/addons/controls/OrbitControls.js';
const controls = new OrbitControls(camera, renderer.domElement);
```

**After:**

```js
const OrbitControls = THREE.OrbitControls;
const controls = new OrbitControls(camera, renderer.domElement);
```

`import * as THREE from 'three'` becomes nothing: the bundle already
declared `var THREE = {}`. Rewriting it to `const THREE = THREE;`
collides with that declaration:

```
Uncaught SyntaxError: Identifier 'THREE' has already been declared
```

A namespace bound under another name does become a binding — `import *
as T from 'three'` is `const T = THREE;` — and a named import from
`'three'` becomes a binding the same way an addon's does: `const
Vector3 = THREE.Vector3;`.

#### 7f. Why it works

Each file's internals are minified to short unique names (`e`, `t`,
`Matrix3`), and only the export list touches the outside world. A
function around the file changes nothing it refers to: its own names
stay in scope and the names it imported arrive as locals at the top.
That is the `window.THREE` namespace the addons attached themselves to
until r160, rebuilt from the modules it was split into.

### 8. A page that `fetch()`es a sibling file

A page that loads its data at runtime:

```html
  <div id="out"></div>
  <script>
    fetch('data.json')
      .then(function (r) { return r.json(); })
      .then(function (d) { document.getElementById('out').textContent = 'rows=' + d.rows.length; });
  </script>
```

Every browser refuses `fetch()` of a `file://` URL, with a CORS error
in the console. The data enters the page as a constant instead.

**After** — `data.json`'s text is a `<script>` ahead of the page's own,
on `window`, and the `fetch(...).then(...)` line becomes a resolved
promise over it:

```html
  <div id="out"></div>
  <script>
    window.DATA = {"rows":[[1,2],[3,4]]};
  </script>
  <script>
    Promise.resolve(window.DATA)
      .then(function (d) { document.getElementById('out').textContent = 'rows=' + d.rows.length; });
  </script>
```

Every later `.then` keeps working, because a resolved promise drives
them the way a response would. Rewriting the callbacks to read
`window.DATA` directly is equally correct. The result: no `fetch(`
remains and the data is in the file.

The same holds for `XMLHttpRequest`, `$.getJSON`, `d3.json`, and any
other runtime load of a sibling. A sibling loaded through a tag — `<img
src="pic.png">`, `<script src="data.js">` — is §4, §5, or §3.

A map page fetches the vendored topology,
`fetch('/vendor/worldatlas/countries-110m.json')`. That is not a
sibling, but it is a `fetch()`, and the rewrite is the same: the file
comes off the server with `curl` (§2, a gzip row — `curl` inflates it),
and its text becomes the `window` constant in place of `DATA` above.
It is 108 KB of JSON; it goes in the page, not next to it.

### 9. Where the result goes

The export is written to the session's **current working directory**,
named after the applet:

```
<cwd>/<id>.html
```

`id` is the applet's directory name — `scene-camera-lab.html`,
`calorie-counter.html`. A re-export lands on the same path and
overwrites.

Report the path, in one line: `wrote /home/me/proj/scene-camera-lab.html`.
The user opens it.

### 10. Prove it before you report

Open the exported file by `file://` in a browser and confirm:

1. **No `http(s)` requests.** The page loaded everything from itself.
2. **No console errors from the page.** A page error carries the
   page's `file://` URL and a stack frame.

Firefox's log stream also carries `error`-level entries with no URL
and no frame. Those come from the browser or the harness, and an empty
`file://` page loaded the same way reproduces them. A page may log
**warnings** — three.js's `Clock` deprecation — that appear identically
when the page is served as an applet.

Check a page with fonts in **Firefox as well as Chromium**: Chromium's
sanitizer accepts a corrupted font that Firefox rejects (§3). Headless
Chromium and headless Firefox are enough. Drive either through its
remote protocol and read the network and console streams, or load the
page and read the console by hand. The appendix covers the two
protocols.

What a failure looks like:

| Symptom | Cause | Fix |
|---|---|---|
| `SyntaxError: Unexpected string` | the three.js re-export left a dangling `from"..."` | §7c |
| `Identifier 'THREE' has already been declared` | `import * as THREE` rewritten to `const THREE = THREE` | §7e |
| `import` is a syntax error in a classic script | an addon's multi-line import survived | §7d |
| `downloadable font: rejected by sanitizer` (Firefox) | a font read as text | §3 |
| `fetch` fails with a CORS error | the page still fetches a sibling | §8 |
| an `http(s)` request appears in the log | a `/vendor/` or sibling reference survived | find the URL in the file and inline it |

`grep /vendor/` on an export finds one hit that is correct: the
`canvas.css` header comment, `Served at /vendor/canvas.css`. It is
prose. The request log is the measure.

A page that renders, made no network requests, and logged no errors is
a finished export.

### 11. Jolt — a WASM-inlined module into one classic script

`/vendor/jolt/jolt-physics.wasm-compat.js` is an ES module with one
default export and the WASM inlined as base64 — no sibling `.wasm`, no
worker, no `locateFile`. It is the one vendored module whose export is
a **function** (`Jolt`), called once to initialise the engine, and it
contains two `import.meta.url` uses on a Node-only branch that a
classic script refuses to parse. Three edits turn it into a classic
script; everything else is verbatim.

**Before** — the page's module script:

```html
  <script type="module">
    import jolt from '/vendor/jolt/jolt-physics.wasm-compat.js';
    const Jolt = await jolt();
    const settings = new Jolt.JoltSettings();
    ...
```

**After** — the library first, the page's code after it:

```html
  <script>
  var JoltModule = (function(){
    /* the whole jolt-physics.wasm-compat.js body, with:
       — every `import.meta.url` replaced by `(typeof document!=="undefined"?document.baseURI:"")`
       — the final `export default Jolt;` replaced by `return Jolt;` */
  })();
  </script>
  <script type="module">
    const Jolt = await JoltModule();
    const settings = new Jolt.JoltSettings();
    ...
```

The `import.meta.url` sites are inside `if (ENVIRONMENT_IS_NODE) { … }`;
the replacement expression is never evaluated in a browser, and its
value would be unused if it were. Keep the page's own script a module:
top-level `await` is what makes `JoltModule()` return before the scene
builds, and a classic script would need an async IIFE for the same
effect. The bundle is 3 MB in the file; that is the price of an
inlined engine, and the reason the standalone is one file.

### Appendix — the two headless browsers

Both start with `--headless --no-remote --remote-debugging-port <port>`.

**Chromium** speaks the Chrome DevTools Protocol. `GET
http://127.0.0.1:<port>/json` lists the pages and their WebSocket URLs.
Send `Network.enable` and `Runtime.enable` before navigating; then
`Network.requestWillBeSent` is the request stream and
`Runtime.exceptionThrown` the uncaught-exception stream. For a WebGL
page add `--use-gl=swiftshader --enable-unsafe-swiftshader`.

**Firefox** speaks WebDriver BiDi, a WebSocket.

- The URL is announced on stderr: `WebDriver BiDi listening on
  ws://127.0.0.1:<port>`.
- Write stderr to a file. A headless Firefox fills a pipe and the
  launch hangs.
- The handshake upgrades on the `/session` path.
- `--profile` names an existing directory.
- A fresh Firefox has one `about:blank` context; `browsingContext.getTree`
  gives its id, and that is the one to navigate.
- `browsingContext.navigate` takes `context`; `script.evaluate` takes
  `target.context`. A result's value is at `result.result.value`.
- `session.subscribe` with `log.entryAdded` gives the console stream.
