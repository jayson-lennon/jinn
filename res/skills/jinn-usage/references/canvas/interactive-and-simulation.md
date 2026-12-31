# Interactive & simulation

Canvas artifacts can run code in the user's browser: sketches, physics,
parameter playgrounds, widget dashboards. Interactivity is expensive
attention-wise and bug-wise — this file is as much about *when not to*
as how.

## When interactive beats static

Default **static**. Go interactive only when the mechanism itself is the
message — i.e., the user's question is "what happens when X changes":

| Ask                                     | Build                                   | Static alternative that's often enough |
| --------------------------------------- | --------------------------------------- | -------------------------------------- |
| "Show me how gravity affects orbits"    | p5 simulation with a mass slider         | Three still frames at three masses     |
| "How does the filter respond to Q?"     | Slider + live response curve             | A small grid of curves                 |
| "Help me grok this algorithm"           | Step-through visualizer (next/prev over recorded states) | Worked-example page with numbered steps |
| "What if we double the traffic?"        | Queue simulation with a rate slider      | Two annotated scenarios                |
| "Let me poke at the data"               | Vue widget: filters + chart re-render    | Faceted small multiples                |
| "Explain X" (no parameter implied)      | **Stay static.** An explainer page       | —                                      |

The explorable-explanation standard, worth internalizing: the interactive
element is integrated with the explanation — the page *reads as prose*
and the reader nudges the examples in place. A widget parked in a sandbox
with no surrounding text is a toy, not an explanation. And animation is
a medium, not a garnish: text for abstract concepts, graphs for broad
relationships, animation for temporal ones — pick per content.

**p5 or three.js?** By what the scene needs, not by which is more fun:
- Toy 3D — a spinning shape, orbit lines, a 2D-projected bouncing ball —
  and all 2D animation stay in **p5** (its WEBGL mode covers primitives;
  no camera/lighting model needed).
- Anything needing **a movable camera, real lighting, or perspective
  geometry** — surfaces, fields, molecules, model files, gamedev/CG
  demos — goes to **three.js** (`3d.md`). If you find
  yourself hand-rolling a camera or fake shading in p5, that is the
  signal to move.

## p5.js — sketches & generative animation

```html
<script src="/vendor/p5/p5.min.js"></script>
<div id="sketch"></div>
<script>
  // p5 paints with colour strings, so it cannot take a CSS var() directly:
  // read the resolved token once per draw. Re-read inside draw() so the
  // sketch follows a theme change (see the wiring section below).
  function token(name) {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  }
  function setup() {
    createCanvas(640, 360).parent('sketch');
    noLoop();                    // static by default; loop() to animate
  }
  function draw() {
    background(token('--jinn-bg'));
    stroke(token('--jinn-fg'));
    for (let i = 0; i < 100; i++) {
      point(random(width), random(height));
    }
  }
</script>
```

Use for: generative art, particle systems, wave/pendulum/orbit demos,
L-systems, cellular automata, "make it pretty" ambient animation.
**`noLoop()` for anything static** — an idle draw loop burns CPU in a
tab the user is half-watching. For heavy sketches, prefer
`frameRate(30)` and clear rectangles over full `background()` repaints.

Physics-free motion (waves, orbits, easing) is p5's sweet spot; for
*rigid-body* realism, drop to matter.js.

## matter.js — rigid-body physics

```html
<script src="/vendor/matter/matter.min.js"></script>
<script>
  const { Engine, Runner, Bodies, Composite } = Matter;
  const engine = Engine.create();
  Composite.add(engine.world, [
    Bodies.rectangle(320, 340, 640, 20, { isStatic: true }),  // floor
    Bodies.rectangle(320, 50, 30, 30),
    Bodies.circle(280, 30, 20),
  ]);
  const runner = Runner.create();
  Runner.run(runner, engine);
</script>
```

matter.js simulates; **you draw**. Render bodies yourself (canvas 2D or
SVG synced from `engine.world.bodies` each frame — a `requestAnimationFrame`
loop reading `body.position`/`body.angle`). Use for: collision demos,
stacking/toppling, pendulums-with-constraints, "why does the bridge
collapse". Coupling with p5 is the common pattern: matter updates
positions, p5 draws.

## Vue — stateful widgets & parameter playgrounds

```html
<script src="/vendor/vue/vue.global.prod.js"></script>
<div id="app">
  <label>mass: {{ mass }} kg</label>
  <input type="range" min="1" max="100" v-model.number="mass">
  <div id="plot"></div>
</div>
<script src="/vendor/plot/plot.umd.min.js"></script>
<script>
  Vue.createApp({
    data: () => ({ mass: 10 }),
    watch: {
      mass(m) { renderPlot(m); }
    },
    mounted() { renderPlot(this.mass); }
  }).mount('#app');

  function renderPlot(m) {
    const pts = d3.range(0, 10, 0.1).map(t => ({ t, x: m * t * t / 2 }));
    document.getElementById('plot').replaceChildren(
      Plot.plot({
        marks: [Plot.line(pts, { x: 't', y: 'x' })],
        y: { label: 'distance (m)' }, x: { label: 'time (s)' }
      })
    );
  }
</script>
```

(Uncomment the d3 tag too when using `d3.range`; Observable Plot alone
suffices if you build the array with a plain loop.)

The slider + watch + re-render loop is the workhorse: every "let me
tweak" ask. Keep charts *controlled* (re-render on change) rather than
reactive-graph-bound for Plot/Vega — replaceChildren is cheap and avoids
stale-widget bugs. Preact+htm is the same idea with `htmPreact.html`
tagged templates; pick Vue for template-in-string ergonomics, preact
when you want function components.

### Step-through algorithm visualizer

Record algorithm states into an array (snapshots per loop iteration),
then Next/Prev buttons + a slider index the array; render each snapshot
as bars/grid/nodes. This is the honest way to "animate" an algorithm:
deterministic, scrubbable, and the states are real outputs of the real
code you're teaching — not hand-faked frames.

## SortableJS — reorderable lists and kanban

```html
<script src="/vendor/sortable/Sortable.min.js"></script>
<div class="cols">
  <ul class="col" id="todo"><li data-metric="card-moved" data-id="1">Write tests</li></ul>
  <ul class="col" id="doing"><li data-id="2">Ship vendor set</li></ul>
</div>
<script>
  for (const id of ['todo', 'doing']) {
    Sortable.create(document.getElementById(id), {
      group: 'cards',          // same name = items pass between lists
      animation: 150,
      onEnd: evt => canvas.track('card-moved', {
        id: evt.item.dataset.id, to: evt.to.id, index: evt.newIndex,
      }),
    });
  }
</script>
```

Lists sharing a `group` name exchange items; a list with no `group`
only sorts within itself. `data-metric` on an `<li>` reports clicks;
`onEnd` reports drops with the destination. Keyboard reorder is not
built in — when order matters, give each item up/down buttons too.
Styled lists come from the page's CSS; Sortable moves DOM nodes and
paints nothing.

## gridstack.js — a dashboard the user rearranges

```html
<link rel="stylesheet" href="/vendor/gridstack/gridstack.min.css">
<script src="/vendor/gridstack/gridstack-all.js"></script>
<div class="grid-stack" id="dash"></div>
<script>
  const grid = GridStack.init({ column: 6, cellHeight: 90 }, '#dash');
  grid.addWidget({ w: 3, h: 2, content: '<div class="jinn-card">Panel A</div>' });
  grid.addWidget({ w: 3, h: 4, content: '<div class="jinn-card">Panel B</div>' });
  grid.on('change', () => canvas.track('layout-changed', { layout: grid.save() }));
</script>
```

Users drag widgets by their header and resize them from the corner.
`grid.save()` returns the layout (`[{x, y, w, h, id, content}]`) for
`grid.load()` later — keep it in `sessionStorage` so a live reload does
not reset it. Each widget's content is yours: a Vue panel, a Chart.js
canvas, plain HTML. gridstack's stylesheet paints the grid chrome; the
widget surfaces are `.jinn-card`.

## lucide — icons

```html
<script src="/vendor/lucide/lucide.min.js"></script>
<p><i data-lucide="check-circle-2"></i> Passed &nbsp; <i data-lucide="alert-triangle"></i> Failed</p>
<script>
  lucide.createIcons();
</script>
```

`createIcons()` finds every `<i data-lucide="name">` and replaces it
with an inline `<svg>` that inherits `color` via `currentColor` — so a
`.jinn-badge--ok` icon is white on blue with no extra work. Icon names
are the kebab-case ones listed on lucide.dev; an unknown name leaves the
`<i>` empty with no error. **Call it again after any code that adds
icons to the page** (a Vue re-render, `addWidget`, a `forEach` that
builds cards) — icons added after the first call are not converted.

## marked — Markdown body text

```html
<script src="/vendor/marked/marked.umd.min.js"></script>
<article id="notes"></article>
<script>
  const md = `## Findings

- Chart.js covers the 80% case.
- uPlot for **dense** time series.`;
  document.getElementById('notes').innerHTML = marked.parse(md);
</script>
```

Explainer pages, study sheets, and "summarize this as a page" asks
write the prose as Markdown and let marked produce the HTML. It does
**not** sanitise: the Markdown must be the agent's own string, never
text piped in from the user or a fetched file without stripping
`<script>`/`<iframe>` first. Headings and lists land on canvas.css's
bare-element styles; add `.jinn-card` wrappers in the HTML around the
output, not in the Markdown.

## Wiring live re-render to canvas.css

Read the theme's custom properties once per render so charts follow the
theme. `getComputedStyle` returns the *resolved* colour for the current
theme (an `rgb()` string), so a token read once and cached goes stale on
the next switch:

```js
const css = getComputedStyle(document.documentElement);
const fg = css.getPropertyValue('--jinn-fg').trim();
const accent = css.getPropertyValue('--jinn-accent').trim();
```

Pass into Chart.js colors, Plot's `color`/`stroke` options, SVG fills.
CSS repaints itself when the theme changes, but a chart that painted into
a bitmap does not — re-render on both of these, since the theme can change
either way:

```js
// The user picked a theme with the toggle (theme-toggle.md).
new MutationObserver(render).observe(document.documentElement,
  { attributes: true, attributeFilter: ['data-jinn-theme'] });
// In system mode the OS setting itself changed.
matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
  if (document.documentElement.getAttribute('data-jinn-theme') === 'system') render();
});
```

## Dashboard composition

Vue for layout + state, library-of-the-question for each panel:

- KPI cards (pure HTML), 2–4 charts (Chart.js/uPlot), one table.
- Filters in Vue state; each panel watches and re-renders.
- Keep per-panel rendering functions pure (data in, DOM out) so a filter
  change re-renders exactly one panel.

## Antipatterns

- **Interactive by reflex.** If no parameter is the point, animation and
  sliders are attention tax with no learning payoff — ship the static
  page (the explorable-explanation literature is explicit: widgets
  dumped in a sandbox "are not explanations").
- **Animation that animates nothing.** Spinners, pulsing headers,
  floating particles around a *static* chart: motion signals "this is
  changing"; when nothing changes it's noise.
- **The idle draw loop.** A p5 sketch without `noLoop()` (or a physics
  runner without a stop control) burns CPU forever in a background tab.
  Static image ⇒ no loop; live sim ⇒ visible pause button.
- **matter.js with no render.** It simulates invisibly; the user sees a
  blank page and assumes it's broken. Wire the draw side before
  celebrating the engine side.
- **Handlers that assume globals.** Multiple sketches/widgets on one
  page: p5's global mode collides — use *instance mode*
  (`new p5(s, container)`) per widget.
- **Vue app hydrating a chart the library already owns.** Don't bind
  Vue templates *inside* a Chart.js canvas or Plot SVG; Vue owns the
  chrome (sliders, layout), the library owns its render root.
- **Interaction without keyboard/pointer fallback.** Sliders are native
  elements and free; custom drag-only interactions need at least a
  range input twin, or the widget is mouse-only.
- **Recording "animation frames" by hand-faking positions.** For
  algorithm demos, snapshot *real* intermediate states (see step-through
  recipe); invented frames teach the wrong algorithm.
- **State lost on every live-reload.** Long-running parameter sessions
  fight the quarter-second hot reload; persist widget state in
  `location.hash` or `sessionStorage` so an edit doesn't reset the
  user's sliders.
- **Thirty-second "interactives".** If wiring the widget costs more
  than building three static variants, build the three statics — the
  user gets the same insight sooner.
