# Artifact template

The single-file HTML artifact skeleton. Create a file with this content
(uncommenting the script tag(s) for the libraries you need), then serve
it with the `canvas` tool. Every `/vendor/...` path below is served by
the canvas server itself, so the artifact works offline. The libraries
live inside the jinn binary, not on disk: there is nothing to copy and
no folder to serve — the page only resolves when jinn serves it, so
verify it against the URL the `canvas` tool returns (see _Testing and
debugging_ in `canvas.md`).

```html
<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>canvas</title>

  <!-- REQUIRED: read the user's saved light/dark/system choice before first
       paint. Keep this block, and keep it above the canvas.css link. Without
       it the page follows the OS but silently ignores a theme the user picked
       in the jinn web UI. This is Part A of theme-toggle.md, and
       it is not the optional toggle button (Parts B-D below). -->
  <script>
  (function () {
    var m = /(?:^|;\s*)jinn-theme=(light|dark|system)\b/.exec(document.cookie);
    document.documentElement.setAttribute("data-jinn-theme", m ? m[1] : "system");
  })();
  </script>

  <!-- jinn canvas stylesheet: every colour token is a light-dark() pair, so
       the page repaints for the theme with no JavaScript. No dependencies. -->
  <link rel="stylesheet" href="/vendor/canvas.css">

  <!-- OPTIONAL: an in-page Light/Dark/System button. Most pages do not need
       it — omit everything below unless the page should let the user change
       the theme itself. Parts B-D of theme-toggle.md. -->
  <!-- <style>
  .jinn-theme-toggle { position: relative; display: inline-block; }
  .jinn-theme-toggle-button {
    font: inherit; font-size: 13px; color: var(--jinn-fg);
    background: var(--jinn-bg-raised); border: 1px solid var(--jinn-border);
    border-radius: 6px; padding: 4px 10px; cursor: pointer;
  }
  .jinn-theme-toggle-menu {
    position: absolute; left: 0; top: 100%; z-index: 10; margin: 4px 0 0; padding: 4px;
    list-style: none; min-width: 8em;
    background: var(--jinn-bg-raised); border: 1px solid var(--jinn-border);
    border-radius: 6px; box-shadow: 0 4px 16px rgba(0, 0, 0, .25);
  }
  .jinn-theme-toggle-menu button {
    font: inherit; font-size: 13px; color: var(--jinn-fg);
    background: none; border: 0; border-radius: 4px; padding: 4px 8px; width: 100%;
    text-align: left; cursor: pointer;
  }
  .jinn-theme-toggle-menu button:hover { background: var(--jinn-border); }
  .jinn-theme-toggle-menu button[aria-checked="true"] { font-weight: 600; color: var(--jinn-accent); }
  </style> -->

  <!-- The hot-reload script and the interaction tracker are injected by
       the canvas server into the served response — never add either by
       hand. To report clicks back to the agent, mark elements with
       data-metric="name" (and data-metric-* props), or call
       canvas.track(name, props) in your script. -->

  <!-- Uncomment ONE charting/diagram library (or two that layer well).
       Every path below is served by the canvas server — the artifact
       works offline and from any directory. -->

  <!-- Declarative charts, small: -->
  <!-- <script src="/vendor/chartjs/chart.umd.js"></script> -->

  <!-- Time-series / dense numeric line charts, fastest at scale: -->
  <!-- <link rel="stylesheet" href="/vendor/uplot/uPlot.min.css"> -->
  <!-- <script src="/vendor/uplot/uPlot.iife.min.js"></script> -->

  <!-- Declarative (JSON-to-vega-lite) visualization grammar: -->
  <!-- <script src="/vendor/vega/vega.min.js"></script> -->
  <!-- <script src="/vendor/vega/vega-lite.min.js"></script> -->
  <!-- <script src="/vendor/vega/vega-embed.min.js"></script> -->

  <!-- Grammatical layering of scales/shapes/axes (imperative): -->
  <!-- <script src="/vendor/plot/plot.umd.min.js"></script> -->
  <!-- <script src="/vendor/d3/d3.min.js"></script> -->

  <!-- Diagrams from text (flowcharts, sequence, gantt, mindmaps).
       Plain script tag — this build sets a `mermaid` global and is NOT
       an ES module (import resolves to undefined): -->
  <!-- <script src="/vendor/mermaid/mermaid.min.js"></script> -->

  <!-- Math typesetting: -->
  <!-- <link rel="stylesheet" href="/vendor/katex/katex.min.css"> -->
  <!-- <script src="/vendor/katex/katex.min.js"></script> -->

  <!-- Creative coding / generative sketches: -->
  <!-- <script src="/vendor/p5/p5.min.js"></script> -->

  <!-- Reactive UI without a build step: -->
  <!-- <script src="/vendor/vue/vue.global.prod.js"></script> -->
  <!-- <script src="/vendor/preact/standalone.umd.js"></script> -->

  <!-- Code snippet highlighting. Two themes, each under its own OS query, so
       a code block follows the light/dark setting (it does not follow the
       theme toggle's override — see theme-toggle.md). -->
  <!-- <script src="/vendor/highlightjs/highlight.min.js"></script> -->
  <!-- <link rel="stylesheet" href="/vendor/highlightjs/github.min.css" media="(prefers-color-scheme: light)"> -->
  <!-- <link rel="stylesheet" href="/vendor/highlightjs/github-dark.min.css" media="(prefers-color-scheme: dark)"> -->

  <!-- 2D rigid-body physics: -->
  <!-- <script src="/vendor/matter/matter.min.js"></script> -->

  <!-- Maps without a tile server: Natural Earth countries as TopoJSON,
       plus the client that turns it into GeoJSON for d3-geo (in d3.min.js).
       The data is fetched as a sibling at runtime — it is a .json file:
       <script src="/vendor/d3/d3.min.js"></script>
       <script src="/vendor/topojson/topojson-client.min.js"></script>
       fetch('/vendor/worldatlas/countries-110m.json').then(r => r.json()).then(topo => { ... });
       -->

  <!-- Molecules from a SMILES string (2D skeletal formula, canvas or SVG): -->
  <!-- <script src="/vendor/smiles/smiles-drawer.min.js"></script> -->

  <!-- Sheet music from ABC notation (SVG): -->
  <!-- <script src="/vendor/abcjs/abcjs-basic-min.js"></script> -->

  <!-- Hand-drawn / sketchy SVG and canvas primitives: -->
  <!-- <script src="/vendor/rough/rough.js"></script> -->

  <!-- Drag-and-drop lists and kanban columns: -->
  <!-- <script src="/vendor/sortable/Sortable.min.js"></script> -->

  <!-- Draggable, resizable dashboard grid (needs its stylesheet): -->
  <!-- <link rel="stylesheet" href="/vendor/gridstack/gridstack.min.css"> -->
  <!-- <script src="/vendor/gridstack/gridstack-all.js"></script> -->

  <!-- Icons: write <i data-lucide="menu"></i>, then call lucide.createIcons().
       Icons are inline SVG coloured by currentColor, so they follow the
       page's text colour and the theme with it. -->
  <!-- <script src="/vendor/lucide/lucide.min.js"></script> -->

  <!-- Markdown to HTML (explainer and study pages): -->
  <!-- <script src="/vendor/marked/marked.umd.min.js"></script> -->

  <!-- 3D rigid-body physics (Jolt). ES module, default export, WASM inlined —
       no locateFile, no sibling .wasm. Init once: `const Jolt = await jolt();`
       then see 3d.md for body/collider/step-loop shape. -->
  <!-- <script type="module">
    import jolt from '/vendor/jolt/jolt-physics.wasm-compat.js';
    window.Jolt = await jolt();
  </script> -->

  <!-- Offline English text → speech (Kanti Tiny). ES module, not a script
       tag. Design the speech into the page from its requirements — which
       call, when it fires, and the gesture rule — see the Speech section
       of canvas.md. Import only what that design needs. English only. -->
  <!-- <script type="module">
    import { speak, say, stream, wav, sampleRate, KantiError } from '/vendor/kanti/index.js';
  </script> -->

  <!-- Real 3D scenes (math surfaces, gamedev, molecules, models):
       ES module + import map — uncomment BOTH blocks. Addons are separate
       files that import the bare `three` specifier, so the map must come
       before any module script:
       <script type="importmap">
       {
         "imports": { "three": "/vendor/three/three.module.min.js" },
         "scopes": { "/vendor/three/": { "three": "/vendor/three/three.module.min.js" } }
       }
       </script>
       Core + orbiting camera (OrbitControls needs the map):
       <script type="module">
         import * as THREE from 'three';
         import { OrbitControls } from '/vendor/three/addons/controls/OrbitControls.js';
         window.THREE = THREE; window.OrbitControls = OrbitControls;
       </script>
       Addons also vendored, import them the same way when a scene needs them:
         loaders/SVGLoader.js              SVG outlines → extrude into 3D
         postprocessing/EffectComposer.js  bloom and other passes (3d.md)
         postprocessing/RenderPass.js, ShaderPass.js, MaskPass.js, Pass.js,
         postprocessing/UnrealBloomPass.js, shaders/CopyShader.js,
         shaders/LuminosityHighPassShader.js   (the composer's closure)
       -->
</head>
<body>
  <main>
    <h1>canvas</h1>
    <!-- Theme toggle, part C of four: the markup (theme-toggle.md).
         Move it wherever the page needs it and restyle it freely. -->
    <!-- <div class="jinn-theme-toggle">
      <button type="button" class="jinn-theme-toggle-button"
              aria-haspopup="menu" aria-expanded="false">System</button>
      <ul class="jinn-theme-toggle-menu" role="menu" hidden>
        <li><button type="button" role="menuitemradio" data-jinn-theme-choice="light"
                    aria-checked="false">Light</button></li>
        <li><button type="button" role="menuitemradio" data-jinn-theme-choice="dark"
                    aria-checked="false">Dark</button></li>
        <li><button type="button" role="menuitemradio" data-jinn-theme-choice="system"
                    aria-checked="false">System</button></li>
      </ul>
    </div> -->
    <div id="canvas-root"><!-- your visualization mounts here --></div>
  </main>

  <!-- Theme toggle, part D of four: the behaviour (theme-toggle.md). -->
  <!-- <script>
  (function () {
    var root = document.documentElement;
    var LABELS = { light: "Light", dark: "Dark", system: "System" };

    function current() {
      var v = root.getAttribute("data-jinn-theme");
      return LABELS[v] ? v : "system";
    }
    function btn() { return root.querySelector(".jinn-theme-toggle-button"); }
    function menu() { return root.querySelector(".jinn-theme-toggle-menu"); }

    // Sync the items' check marks and the button's label to the attribute.
    function reflect() {
      var mode = current();
      root.querySelectorAll("[data-jinn-theme-choice]").forEach(function (b) {
        b.setAttribute("aria-checked", String(b.getAttribute("data-jinn-theme-choice") === mode));
      });
      if (btn()) { btn().textContent = LABELS[mode]; }
    }
    function open() {
      if (!menu()) { return; }
      menu().hidden = false; if (btn()) { btn().setAttribute("aria-expanded", "true"); }
    }
    function close() {
      if (!menu()) { return; }
      menu().hidden = true; if (btn()) { btn().setAttribute("aria-expanded", "false"); }
    }
    // Set the theme, remember it for every page on this host, and close.
    function choose(mode) {
      if (!LABELS[mode]) { return; }
      root.setAttribute("data-jinn-theme", mode);
      document.cookie = "jinn-theme=" + mode + ";path=/;max-age=31536000;SameSite=Lax";
      reflect();
      close();
    }

    reflect();

    if (btn()) {
      btn().addEventListener("click", function () { menu() && menu().hidden ? open() : close(); });
    }
    root.querySelectorAll("[data-jinn-theme-choice]").forEach(function (b) {
      b.addEventListener("click", function () { choose(b.getAttribute("data-jinn-theme-choice")); });
    });
    document.addEventListener("click", function (ev) {
      var t = root.querySelector(".jinn-theme-toggle");
      if (t && !t.contains(ev.target)) { close(); }
    });
    document.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape") { close(); }
    });
  })();
  </script> -->
</body>
</html>
```
