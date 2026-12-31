# Theme toggle

Two separate things that are easy to conflate:

- **Part A is required on every artifact.** It reads the user's saved
  light/dark/system choice from a cookie and sets `data-jinn-theme` before
  first paint. Without it, the page follows the OS but silently ignores a
  theme the user picked in the jinn web UI.
- **Parts B–D are an optional in-page button** that *changes* the theme.
  Most artifacts do not need it. Copy these three parts in only when the
  page should let the user switch the theme itself, and put the markup
  wherever it fits — a header, a toolbar, a sidebar — and restyle it.

Copy the parts you need into an artifact. Part A goes first, in `<head>`,
above the `canvas.css` link.

## How it works

`canvas.css` decides the page's theme from one attribute on the root
element, `data-jinn-theme`. Every colour token is a `light-dark()` pair,
so setting the attribute repaints the whole page with no script. Part A
reads a saved choice before first paint and sets the attribute; Parts B–D
add a control that writes the choice back to the cookie.

The cookie is shared by every page on the host. A cookie is the one
browser store that crosses ports, and the canvas server binds its own
port beside the web UI's — `localStorage` would remember the choice per
port.

## Part A — first thing in `<head>`, before the `canvas.css` link

Reads the saved choice and sets the attribute synchronously, so the first
frame is already in the right theme and the user never sees a flash of
the wrong one.

```html
<script>
(function () {
  var m = /(?:^|;\s*)jinn-theme=(light|dark|system)\b/.exec(document.cookie);
  document.documentElement.setAttribute("data-jinn-theme", m ? m[1] : "system");
})();
</script>
```

## Part B — in `<head>`, after the `canvas.css` link

The toggle's styles. Only `--jinn-` tokens. The menu is positioned
against the toggle's own wrapper, so it drops in under the button wherever
the toggle sits. The one `rgba()` is the menu's drop shadow, which has to
be a translucent black in both themes.

```html
<style>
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
</style>
```

## Part C — in the page's flow, wherever it fits

One button that opens a three-item menu. The button's label is replaced
with the current mode's name when the page loads.

```html
<div class="jinn-theme-toggle">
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
</div>
```

## Part D — at the end of `<body>`

Wires the button and the three items. Every lookup is null-guarded, so a
page with Part A but no markup still gets its saved theme and nothing
breaks.

```html
<script>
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
</script>
```

The toggle is silent: it calls no `canvas.track` and carries no
`data-metric`, so the user's theme choice never appears in the click
report. It is page chrome, not something the user did on the page.

## Restyling

The toggle is plain markup and plain CSS. To change its look, override the
`.jinn-theme-toggle` rules in your own `<style>` block, or rewrite the
markup entirely — keep the `[data-jinn-theme-choice]` buttons and Parts A
and D, and the behaviour follows the markup. To put it somewhere specific,
wrap Part C in your own container and position that; the menu drops below
the button relative to the wrapper.

## Canvas and WebGL pages re-render themselves

CSS repaints on its own when the attribute changes. A chart or scene that
painted colours into a bitmap does not. If the page draws with Chart.js,
uPlot, p5, three.js, or a raw `<canvas>`, re-render on the change:

```js
new MutationObserver(function () { render(); })
  .observe(document.documentElement, { attributes: true, attributeFilter: ["data-jinn-theme"] });
```

And in system mode the OS setting can change with no attribute change, so
listen for that too:

```js
matchMedia("(prefers-color-scheme: dark)").addEventListener("change", function () {
  if (document.documentElement.getAttribute("data-jinn-theme") === "system") { render(); }
});
```

Read the tokens afresh inside `render()` — `getComputedStyle` returns the
resolved colour for the current theme, so a colour read once and cached
goes stale on the next switch.

## Known limitation: code highlighting

The vendored highlight.js stylesheets follow the OS setting, each linked
under its own `prefers-color-scheme` query. On a page forced to the
theme opposite the OS, a code block stays in the OS theme.
