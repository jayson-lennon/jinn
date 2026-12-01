# Standalone export

Turning a saved applet into **one HTML file that opens from `file://`
with nothing else running**. No server, no `/vendor/` tree, no sibling
files — the page you send to someone, or keep after jinn is gone.

You carry this out yourself with whatever tools the host has. No script
is shipped for it. This file shows every shape a page can use, each one
as the **before** (what is in the applet or the vendored file) and the
**after** (what stands in the exported file). Work through the sections
for the shapes the page actually has, then prove the result before you
report it (the last section).

An applet that uses only `canvas.css` has nothing to inline but that one
stylesheet; a page with three.js has the most work. Every one ends as a
single file.

## 1. What an export is

A saved applet is a directory: `index.html` plus any data files, served
by jinn's applets server. Its `index.html` points at libraries with
absolute paths — `/vendor/chartjs/chart.umd.js`,
`/vendor/katex/katex.min.css` — and those paths resolve only while the
server is up. Open the same file straight from disk and every one of them
is a dead link: the page is blank, or missing its charts, or unstyled.

The export removes both reasons the page needs a server:

- **Absolute `/vendor/` paths.** Every referenced library's text is
  placed inline, in the tag that referenced it, so there is no path left
  to resolve.
- **Sibling files.** Anything the page loads from beside `index.html`
  is brought inside too (a stylesheet, an image, a data file — see
  §8 for the one case that needs a code change).

What is left is the page's own HTML with every dependency inside it.
It opens by double-click, attaches to an email, and survives jinn being
uninstalled. The saved applet itself is untouched: the export is a new
file, never an edit.

## 2. Getting the library bytes

The libraries are jinn's vendored set, **embedded in the jinn binary**.
They are not on disk beside the skills, and an installed jinn ships no
copy of them. A running jinn serves them at `/vendor/<path>`, and that
is where you get them.

**Start the server with the `canvas` tool.** The `canvas` tool serves
one HTML file and, on its first call, starts the server; the result text
names the URL. Point it at any HTML file — the applet's own
`index.html` is a fine choice — and read the address out of the result
(`Serving … at http://<host>:<port>`). The host is whatever `[canvas]
bind` names, usually loopback, so use the URL exactly as returned. Then
fetch what the page references:

```
curl -sS -o chart.umd.js http://<host>:<port>/vendor/chartjs/chart.umd.js
```

The server sends `Content-Encoding: gzip` for the library files and
`curl` inflates it on the way in, so the file you land is the text the
browser would have received — never a gzipped byte. `canvas.css` comes
off the same route as plain text. The server stays up once started; one
`canvas` call serves the whole export.

The applets server — the one behind the `<leader>sa` picker — serves
the **same** `/vendor/` tree with the same headers. If the user already
has it up, its address works identically; there is no reason to prefer
one over the other, so use whichever you have.

**Which files are gzipped matters only if you read them from disk**
(below): every `.js` and `.css` in the vendor tree except `canvas.css`
and `canvas-telemetry.js` is gzip; the fonts and license files are not.
Fetched over HTTP, the encoding is handled for you.

**From a jinn source checkout — only if you are in one.** The same tree
is committed under:

```
crates/slices/jinn-canvas/resources/vendor/
```

and `vendor-manifest.toml` in that directory lists every npm file with
its `served` path and `encoding`:

```toml
[[assets]]
served = "chartjs/chart.umd.js"
encoding = "gzip"

[[assets]]
served = "katex/fonts/KaTeX_AMS-Regular.woff2"
encoding = "identity"
```

- A **`gzip`** row's file is compressed on disk. Decompress it to get the
  text the browser would have received:

  ```
  gunzip -c crates/slices/jinn-canvas/resources/vendor/chartjs/chart.umd.js
  ```

- An **`identity`** row's file is stored exactly as served. Copy it as
  it stands. Every `katex/fonts/*.woff2` and the license files are
  identity.

Two files are served but are **not in the manifest**: `canvas.css` and
`canvas-telemetry.js`. They are jinn's own, not npm packages, so the
manifest has no row for them. Both are stored identity — copy them as
they stand. `canvas.css` is the one every applet references, so this is
the file you reach for first.

When in doubt, the file itself answers: a gzip file begins with the two
bytes `1f 8b`; identity text begins with `/*`, `/**`, or a printable
character.

```
$ head -c 2 canvas.css | od -An -tx1
 2f 2a            # "/*" — identity
$ head -c 2 katex/katex.min.js | od -An -tx1
 1f 8b            # gzip
```

The decompressed bytes are identical to what the server sends; nothing
inside a library is edited by hand.

## 3. Binary assets — the one hard rule

Fonts and images are binary. **Read them with a tool that reads bytes,
never as text.** A text read decodes UTF-8, and every byte that is not
valid UTF-8 becomes the replacement character U+FFFD. The file comes
back the wrong length and the wrong bytes.

It looks like this:

```
$ wc -c katex/fonts/KaTeX_AMS-Regular.woff2
28076
$ wc -c <<< "$(cat katex/fonts/KaTeX_AMS-Regular.woff2)"   # a text read
50774
```

28,076 bytes went in; 50,774 came out, carrying 11,568 replacement
characters. The font is ruined. Chromium's font sanitizer may still
accept the first few faces; **Firefox rejects every one** and logs:

```
downloadable font: rejected by sanitizer (font-family: "KaTeX_AMS" ...)
```

So a font-bearing export that "works" in Chromium can be broken in
Firefox. See §10 for the check that catches it.

The fix is to base64 the file with a real binary tool and emit a data
URL. `base64` reads bytes and writes ASCII:

```
$ base64 -w 0 katex/fonts/KaTeX_AMS-Regular.woff2
d09GMgABAAAAAG2sAA4AAAAA+ZAAAG1TAAEAAAAA...
```

and the data URL is:

```
data:font/woff2;base64,d09GMgABAAAAAG2sAA4AAAAA+ZAAAG1TAAEAAAAA...
```

**Where the boundary is.** Every vendored `.js` and `.css` file is valid
UTF-8, so a text read of any of them is byte-exact — inlining a library
through a text tool is safe (verified for all ten: `chart.umd.js`,
`katex.min.js`, `katex.min.css`, `canvas.css`, `three.module.min.js`,
`three.core.min.js`, `mermaid.min.js`, `d3.min.js`, `vue.global.prod.js`,
`github.min.css`). Only **fonts and images** are binary. If a page ships
its own sibling image, that is binary too — same rule.

## 4. Plain scripts

The common case. A real saved applet, `calorie-counter`, lines 7–9 of
its `index.html`:

```html
  <link rel="stylesheet" href="/vendor/canvas.css">
  <script src="/vendor/vue/vue.global.prod.js"></script>
  <script src="/vendor/chartjs/chart.umd.js"></script>
```

**After** — each `<script src>` becomes a `<script>` with the
decompressed library text inside it, at the same position, in the same
order:

```html
  <style>
  /* canvas.css, verbatim — see §5 */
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

Nothing inside either library is changed. The order is kept because
load order is observable: the page's own inline `<script>` further down
runs after these, and a library that depends on an earlier one (Chart.js
plugins, a Vue component registered after Vue loads) must still find it.

A library is large — Vue is 170 KB, Chart.js 210 KB, Mermaid 5.5 MB —
so it cannot travel through a shell argument (`awk -v`, `sed`, an
environment variable): the kernel caps an argument list and the call
fails with `Argument list too long`. Read the file from inside whatever
tool does the replacement (a script's own file read, an editor's
insert-file, a templating step), never as a value on a command line.

The `<link>` line is §5. For a page with only `canvas.css`
(`alphabet-party`, `llm-diffusion-search`), §4 has nothing to do and
§5 is the whole export.

## 5. Stylesheets, and `media`

A `<link rel="stylesheet" href="/vendor/...">` becomes a `<style>` with
the stylesheet's text inside. The attribute that must survive the move
is `media`.

The canvas template's highlight.js pair:

```html
  <link rel="stylesheet" href="/vendor/highlightjs/github.min.css" media="(prefers-color-scheme: light)">
  <link rel="stylesheet" href="/vendor/highlightjs/github-dark.min.css" media="(prefers-color-scheme: dark)">
```

**After** — `media` moves from the `<link>` to the `<style>`:

```html
  <style media="(prefers-color-scheme: light)">
  pre code.hljs{color:#24292e;...}  /* github.min.css, verbatim */
  </style>
  <style media="(prefers-color-scheme: dark)">
  pre code.hljs{color:#c9d1d9;...}  /* github-dark.min.css, verbatim */
  </style>
```

Drop the attribute and both palettes apply at once — the light one last,
because it is a tied rule that wins by order — so a dark-mode user gets
light colours. Any other attribute on the `<link>` (`type`, `title`)
moves with it the same way.

A stylesheet with no `media` becomes a bare `<style>`. `canvas.css`:

```html
  <link rel="stylesheet" href="/vendor/canvas.css">
```

**After:**

```html
  <style>
  /* canvas.css, verbatim — the web UI's light/dark palettes */
  ...
  </style>
```

A stylesheet whose text contains `</style>` inside a string would end
the block early; none of the vendored ones do. A page's own CSS can be
checked with a grep before it is inlined.

## 6. KaTeX — fonts inside the stylesheet

KaTeX is two pieces: `katex.min.js` (a plain script, §4) and
`katex.min.css`, whose `@font-face` rules point at font files **by
relative path**:

```css
@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2"),url(fonts/KaTeX_AMS-Regular.woff) format("woff"),url(fonts/KaTeX_AMS-Regular.ttf) format("truetype")}
```

The page loads the stylesheet from `/vendor/katex/katex.min.css`, so
`fonts/...` resolves to `/vendor/katex/fonts/...` while the server is
up. In an export there is no such directory.

Two things to do, both inside the stylesheet's text:

1. **Each `url(...)` becomes a data URL** with the font's bytes (§3 —
   base64 via a binary tool, never a text read). The path is relative to
   the stylesheet's own directory under the vendor tree:
   `fonts/KaTeX_AMS-Regular.woff2` is
   `crates/slices/jinn-canvas/resources/vendor/katex/fonts/KaTeX_AMS-Regular.woff2`.
2. **The `.woff` and `.ttf` entries are removed.** Only the `.woff2` is
   vendored; the other two files do not exist in the tree, and the
   browser takes the first format it supports, which is `woff2`.

**After:**

```css
@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(data:font/woff2;base64,d09GMgABAAAAAG2sAA4AAAAA+ZAAAG1TAAEAAAAA...) format("woff2")}
```

There are twenty faces (`AMS`, `Caligraphic` ×2, `Fraktur` ×2, `Main` ×4,
`Math` ×2, `SansSerif` ×4, `Script`, `Size1`–`Size4`, `Typewriter`),
each with one `.woff2`. All twenty are inlined: about 260 KB of font
becomes about 350 KB of base64, and the page's HTML grows to roughly
900 KB. That is the price of a self-contained KaTeX page.

The general rule for **any** vendored stylesheet: every `url(<relative
path>)` is resolved against the directory the stylesheet lives in under
the vendor tree, and the referenced file is inlined as a data URL. Among
the vendored set only KaTeX has such references; `canvas.css`,
`uPlot.min.css`, and the highlight.js stylesheets have none.

## 7. three.js — ES modules into one classic script

three.js is the one library that cannot be pasted in as it stands. It
ships as ES modules: the page carries an import map, and its scene code
is a `<script type="module">` that imports from `'three'` and from
addon files that import from `'three'` themselves. An inline `<script>`
cannot `import`, and a module cannot import another inline module, so
pasting the files in does nothing.

The fix is to **rebuild the global build three.js used to ship** (it was
deprecated in r150 and removed in r161; jinn vendors 0.185) from the
vendored modules, inside the page. It is a mechanical rewrite of each
file's first and last statement; the body is untouched. This section
walks it with the real files.

### 7a. The target shape

A real saved applet, `scene-camera-lab`, lines 85–90 and 129–131:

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

**After** — the import map is **deleted**. In the module script's place
stand two classic scripts: the library bundle, then the page's code:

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

Each file becomes a function that receives `THREE`, binds whatever it
imported as local names, runs its body, and returns its exports — which
are merged onto `THREE`. The order is fixed: core first, then the main
module (it imports from core), then addons (they import from `THREE`).

### 7b. Core

`three.core.min.js` decompressed: a license comment, then the body
(`const t="185",e={LEFT:0,MIDDLE:1,...}`), then one export list at the
very end:

```js
export{st as ACESFilmicToneMapping,w as AddEquation,$ as AddOperation,...,li as yieldToMain};
```

Core imports nothing. Its rewrite: the `export{` list becomes the
function's return object, each `internal as Public` becoming
`Public:internal`; the body is pasted between:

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

### 7c. The main module — and the re-export trap

`three.module.min.js` decompressed has **three** statements to handle,
in this order from the top of the file: the import, the re-export, then
353 KB of body, then the plain export at the very end.

The import comes first (minified with no spaces):

```js
import{Matrix3 as e,Vector2 as t,Color as n,Vector3 as i,mergeUniforms as r,...,probeAsync as yn}from"./three.core.min.js";
```

**Immediately after it** — at the top, not at the bottom — is the
re-export:

```js
export{st as ACESFilmicToneMapping,w as AddEquation,...}from"./three.core.min.js";
```

and the plain export is the file's **last** statement:

```js
export{AdditiveAnimationBlendMode,AlwaysStencilFunc,AmbientLight,...,W as warnOnce};
```

The re-export says "these names come from core". In the bundle they are
already on `THREE` — core ran first — so it is **deleted whole** and its
names contribute **nothing** to the return object. Delete only the
`export{...}` part and the trailing `from"./three.core.min.js";` is left
dangling in the middle of a classic script:

```
Uncaught SyntaxError: Unexpected string
```

and the whole bundle fails, so nothing on the page runs. Remove the
re-export statement from `export` to `;`, inclusive.

The plain export at the end becomes the return object.

**These lists are long, and the work is mechanical.** The import binds
197 names; the re-export lists 245; the plain export lists 196 — all on
one 365 KB line. Split each list on commas and transform every item by
the two rules below (an `internal as Public` pair, or a bare name); do
not hand-edit any of them.

The import at the top becomes local bindings: each `Public as internal`
in the import list is a name core exports, and the body refers to it by
the internal alias. Bind each one from `THREE`:

```js
Object.assign(THREE, (function(THREE){
  const e = THREE.Matrix3, t = THREE.Vector2, n = THREE.Color, i = THREE.Vector3, r = THREE.mergeUniforms, /* ...every imported name... */ yn = THREE.probeAsync;
  ...the whole main-module body, verbatim...
  return {AdditiveAnimationBlendMode, AlwaysStencilFunc, AmbientLight, /* ...the second export list... */ warnOnce:W};
})(THREE));
```

A name exported under its own name (`AdditiveAnimationBlendMode`) is
shorthand in the return object; one exported under another
(`W as warnOnce`) is written `warnOnce:W`.

### 7d. Addons

Every addon under `three/addons/` imports from `'three'` by name and
exports the classes it defines. `OrbitControls.js` begins with an import
that spans **ten lines**:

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

**After** — the import becomes one binding per name, the body is
pasted, the export becomes the return:

```js
Object.assign(THREE, (function(THREE){
  const Controls = THREE.Controls, MOUSE = THREE.MOUSE, Quaternion = THREE.Quaternion,
        Spherical = THREE.Spherical, TOUCH = THREE.TOUCH, Vector2 = THREE.Vector2,
        Vector3 = THREE.Vector3, Plane = THREE.Plane, Ray = THREE.Ray, MathUtils = THREE.MathUtils;
  ...the whole OrbitControls body, verbatim...
  return { OrbitControls };
})(THREE));
```

The import is multi-line because the addons are not minified; a match
that assumes one line misses it and the `import` keyword survives inside
a classic script, which is a syntax error. Match from `import` to the
closing `from 'three';` across lines.

**An addon that imports another addon.** `GLTFLoader.js` imports two
siblings by relative path:

```js
import {
  ...
} from 'three';
import { toTrianglesDrawMode } from '../utils/BufferGeometryUtils.js';
import { clone } from '../utils/SkeletonUtils.js';
```

`BufferGeometryUtils.js` and `SkeletonUtils.js` are addons too, with the
same shape as OrbitControls. They are bundled **before** the addon that
imports them, and the relative import becomes a binding from `THREE`:

```js
const toTrianglesDrawMode = THREE.toTrianglesDrawMode;
const clone = THREE.clone;
```

Bundle order for a page using `GLTFLoader` is therefore: core, main
module, `BufferGeometryUtils`, `SkeletonUtils`, `GLTFLoader`.

### 7e. The page's module script

The page's own `<script type="module">` becomes a classic `<script>`
placed **after** the bundle, with its two import lines rewritten and
nothing else changed:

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

`import * as THREE from 'three'` becomes **nothing**. `THREE` is
already the global the bundle declared (`var THREE = {}`). Rewriting it
to `const THREE = THREE;` collides with that declaration:

```
Uncaught SyntaxError: Identifier 'THREE' has already been declared
```

and the page script does not run. If the page bound the namespace under
another name — `import * as T from 'three'` — that one *does* become a
binding: `const T = THREE;`. A named import from `'three'` itself
(`import { Vector3 } from 'three'`) becomes `const Vector3 = THREE.Vector3;`,
the same as an addon import.

The import map is gone, so nothing else in the page may reference it.

### 7f. Why this works

Each file's internals are minified to short unique names (`e`, `t`,
`Matrix3`), and only the export list touches the outside world. Wrapping
a file in a function therefore changes nothing the file refers to: its
own names stay in scope, and the names it imported are supplied as
parameters-sized locals at the top. This is exactly the global build
three.js shipped until r160 — a `window.THREE` namespace the addons
attached themselves to — rebuilt from the modules it was split into.

## 8. A page that `fetch()`es a sibling file

A page that loads its data at runtime rather than embedding it:

```html
  <div id="out"></div>
  <script>
    fetch('data.json')
      .then(function (r) { return r.json(); })
      .then(function (d) { document.getElementById('out').textContent = 'rows=' + d.rows.length; });
  </script>
```

with `data.json` beside `index.html`. **Every browser refuses `fetch()`
of a `file://` URL** — the request fails before it leaves the page, with
a CORS error in the console. Inlining `data.json` as a data URL does not
help, because the `fetch` itself is what is refused. The data has to
enter the page as a constant.

**After** — `data.json`'s text is a `<script>` ahead of the page's own,
on `window`, and the one `fetch(...).then(...)` line becomes an already-
resolved promise over it. The rest of the page code is unchanged:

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

This is the shape that leaves the page's downstream code alone: every
`.then` after the first keeps working because a resolved promise drives
them the same way a response would. Rewriting the callbacks to read
`window.DATA` directly is equally correct if it reads better for the
page at hand. What matters is that **no `fetch(` remains** and the data
is in the file.

The same applies to `XMLHttpRequest`, `$.getJSON`, and `d3.json` — any
runtime load of a sibling. A sibling loaded through a tag (`<img
src="pic.png">`, `<script src="data.js">`) is not a `fetch`; it is
§4/§5 (inline the text, or base64 the image per §3).

## 9. Where the result goes, and what to report

The export is written to the **current working directory** of the
session, named after the applet:

```
<cwd>/<id>.html
```

`id` is the applet's directory name — the same name the picker's URL
segment uses (`scene-camera-lab.html`, `calorie-counter.html`). An
applet's id is stable across renames, so a re-export lands on the same
path and **overwrites** the earlier file without asking.

Report the path and nothing else. The user opens it; do not launch a
browser for them, and do not paste the file's contents into the chat.
One line is enough: `wrote /home/me/proj/scene-camera-lab.html`.

## 10. Prove it before you report

An export that silently fails to render reads as a broken feature.
Before you report the path, open the exported file **by `file://`** in
a browser and confirm two things:

1. **The browser made no `http(s)` requests.** The page loaded
   everything from inside itself.
2. **The console has no errors from the page.** No uncaught exception,
   no failed load, no rejected font.

What counts as a page error: an entry that carries the page's `file://`
URL and a stack frame. Firefox's log stream also carries `error`-level
entries with **no URL and no frame** — those come from the browser or
the harness, not the page, and a plain control page reproduces them.
When an entry names no URL, load an empty `file://` page the same way
and see whether it logs the same thing; if it does, the export is clean.
A page may also log **warnings** — three.js's `Clock` deprecation, for
one — that appear identically under the applets server; warnings are
not errors.

Headless Chromium and headless Firefox are enough, and a page with
fonts is checked in **both**: Chromium's font sanitizer tolerates a
corrupted font that Firefox rejects (§3), so a KaTeX page that passes
in Chromium alone has not been proven. Use the browser tooling you
have — drive either browser with its remote protocol and read the
network and console event streams, or load the page and inspect the
console by hand. The check is the two facts above, however you get to
them. Driving the two headless browsers over their protocols has a few
traps worth knowing before you start; they are in the appendix below.

What each failure looks like, so you know what you are reading:

| Symptom | Cause | Fix |
|---|---|---|
| `SyntaxError: Unexpected string` | the three.js re-export left a dangling `from"..."` | §7c |
| `Identifier 'THREE' has already been declared` | `import * as THREE` rewritten to `const THREE = THREE` | §7e |
| `import` is a syntax error in a classic script | an addon's multi-line import survived | §7d |
| `downloadable font: rejected by sanitizer` (Firefox) | a font read as text | §3 |
| `fetch` fails with a CORS error | the page still fetches a sibling | §8 |
| an `http(s)` request appears in the log | a `/vendor/` or sibling reference survived | find the request's URL in the file and inline it |

A plain `grep /vendor/` on the exported file always finds one hit that
is fine: `canvas.css`'s own header comment says `Served at
/vendor/canvas.css`. That is prose inside a stylesheet, not a path the
browser resolves. Trust the request log, not the grep — what matters is
that the browser asked for nothing.

A page that renders, made no network requests, and logged no errors is
a finished export.

## Appendix — driving the two headless browsers

Only if you go the remote-protocol route. Both browsers start headless
with `--headless --no-remote --remote-debugging-port <port>`; what
differs is what listens on the port.

**Chromium** speaks the Chrome DevTools Protocol. `GET
http://127.0.0.1:<port>/json` lists the pages and their WebSocket URLs.
`Network.enable` and `Runtime.enable` before navigating; then
`Network.requestWillBeSent` is the request stream and
`Runtime.exceptionThrown` the uncaught-exception stream. For a WebGL
page add `--use-gl=swiftshader --enable-unsafe-swiftshader`, or the
context is software-absent and the page reports a lost context.

**Firefox** speaks WebDriver BiDi — a WebSocket, and nothing else.

- There is no HTTP endpoint to poll. The WebSocket URL is announced on
  stderr as `WebDriver BiDi listening on ws://127.0.0.1:<port>`.
- **Write stderr to a file; never pipe it.** A headless Firefox emits
  enough on stderr to fill a pipe and block, and the launch hangs with
  no error.
- The handshake upgrades only on the **`/session` path**. The bare root
  answers HTTP 200 and a WebSocket client fails with a bare close 1006.
- `--profile` must name an **existing** directory; Firefox does not
  create it (Chromium does).
- A fresh Firefox already has one `about:blank` context; navigate that
  one (`browsingContext.getTree` to read its id). `browsingContext.create`
  is unnecessary, and its reply can time out even though the context was
  created.
- The parameter is `context` on `browsingContext.navigate` and
  `target.context` on `script.evaluate`. A result's value is at
  `result.result.value` — two levels.
- `session.subscribe` with `log.entryAdded` gives the console stream;
  count entries whose `level` is `error`, and read §10 for which of
  those are the page's.
