# Canvas

The canvas is a scratch surface for pages the agent builds and serves:
ask for a chart, diagram, simulation, or "show me" anything, and the
agent writes an HTML page and serves it — then, when you want it
*changed*, you point at what's wrong instead of describing it. The same
kind of page saved permanently is an **applet** — see
[`applets.md`](applets.md).

## The "show me" surface

Ask naturally: "chart my benchmark numbers", "show me how this state
machine works", "make an interactive demo of that algorithm". The agent
writes the page, serves it, and puts the URL in its reply. You click the
link to open it. A canvas is bound to the session that served it, at
`/canvas/<session-id>` on the web UI's own address.

What you get:

- **Libraries included.** Chart.js, Mermaid, KaTeX, three.js, p5, Vega,
  Kanti Tiny (speech), maps, molecules, sheet music, icons, drag-and-drop,
  3D physics, and more are embedded in the jinn binary and served offline
  at `/vendor/…`; the agent picks one, and npm and the network stay out
  of it.
- **Live reload.** Every save to the page (or any file under its
  directory, at any depth) refreshes your tab. Say "make the bars red"
  and watch it change: the tab is a live view of the files.
- **Your clicks report back.** Interactive pages track what you click
  (quiz answers, slider positions, buttons). The clicks ride your **next
  chat message** as a numbered `<canvas-metrics>` list, so the agent sees
  what you did without you describing it. The terminal shows the list in
  its quiet metrics colour; the web UI shows it as a collapsed `canvas
  metrics · N events · <artifact>` line above your message.
- **One page at a time.** A second `canvas` call re-targets the same
  session's page: same URL, your tab follows to the new page. Artifacts
  live in your project directory as plain HTML files; edit them by hand
  if you like.
- **Point at what to change.** Every canvas page carries a layer over
  the live app: draw a box around what's wrong, type a note, click an
  element to pick it, and press **Build**. The box, the note, and the
  picked elements' markup go back to the agent as one message, and the
  page is rewritten in a real turn — no screenshot, no vision model.
  See _Revising a page_ below.
- **Light/dark.** A canvas page follows your OS light/dark setting and
  mirrors the web UI's palette in both themes: its page surfaces, its text
  greys, and its accent, error, success, and warning inks. It carries none
  of the web UI's session-kind or unread-mark colours, which a canvas page
  has no use for. A page that carries the theme
  toggle has a button showing the current mode; it opens **Light**,
  **Dark**, and **System**. The choice is remembered by your browser and
  applies to every canvas page and applet on that host, so you set it
  once.

## Authoring a page

You can produce visuals the user opens in their browser. The whole workflow
is file-based: write one HTML file, serve it, edit it. No Python, no npm, no
environment sidequests — every library is already inside the jinn binary.

### Think before you build

Most requests name a thing, not a spec: "a stopwatch", "a mini golf
score card", "a graph of how the parser works". Before writing code,
decide which kind of thing it is — an app someone uses, a diagram that
explains, a mockup of a screen, a piece of motion — because each is
finished by a different standard.

For an app, think through what a person does with the real one. A score
card is filled in hole by hole and survives a browser refresh; a
stopwatch starts, stops, and resets. Those verbs are the feature list.

For a diagram or mockup, lead with the one thing to notice and let the
rest support it. A mockup shows layout and flow, not working logic.
For motion, pick the beat and make it loop.

The first build is one shot: decide what makes sense for this
particular thing, build it without being asked, and tell the user what
you added. Once it's on screen, their feedback arrives as a Build
(_Revising a page_, below).

### The workflow

1. **Create the artifact** as an HTML file at any writable path (use the
   session's project directory so it sits beside the code it describes).
   Start from the skeleton in `canvas/artifact-template.md` — copy it
   into the file with `cp` through `bash`. The skeleton is a ready
   HTML page with every library available as a commented script tag. The
   page follows the user's OS light/dark setting on its own, but **the
   skeleton's Part A theme block must be left in place**: four lines of
   script, before the `canvas.css` link, that read the user's saved
   light/dark/system choice from a shared cookie and set
   `data-jinn-theme`. Without it the page silently ignores a theme the
   user picked in the jinn web UI. Part A is not the toggle button —
   it is required on every artifact. The optional Light/Dark/System
   button (Parts B–D) is documented in `canvas/theme-toggle.md`.
2. **Uncomment the script tag(s)** for the library the visualization needs
   (mapping tables below). Write the visualization code in a `<script>`
   block at the end of `<body>`.
3. **Serve it**: `canvas` tool call, passing the artifact path (a
   relative path resolves against the session's working directory). The
   result text contains the URL — **put that URL in your reply** so the
   user can click it. jinn does not open a browser for the user. The
   page is served on the **web UI's own port**, at
   `/canvas/<session-id>`: it is bound to this session, and a Build
   comes back to this session.
4. **Edit freely**. Every save to the artifact (or any file under its
   directory, at any depth) hot-reloads the user's browser tab within a
   quarter second.
   Do not call the tool again after edits — the running canvas picks
   changes up by itself. For a nontrivial visualization, verify it
   yourself headlessly first (see _Testing and debugging_ below) — the
   user's tab should not be your test bench.
5. **Switch artifacts** with another `canvas` tool call naming the other
   path: the session's page re-targets in place at the same URL and
   connected browsers follow. Another session's canvas is untouched.

### Rules

- **One artifact = one HTML file, served at `/canvas/<session-id>`.**
  The artifact's directory is the **root**: every file under it, at any
  depth, serves at its root-relative path beside the page —
  `src="diagram.svg"`, `href="styles.css"`, `fetch('./data.json')`,
  `textures/wall.png` — each as the bytes on disk, typed by extension.
  Reference siblings with relative paths; a path the root does not hold
  is a 404. A URL that names a directory (`textures/`) returns a plain
  listing of its files; the slashless form (`textures`) redirects to it.
  Only the artifact itself gets live reload, click tracking, and the
  drawing layer: a sibling `.html` file serves as-is, without any of
  them.
- **Do not name a file or directory `ws`, `healthz`, `vendor`,
  `applets`, `canvas`, `canvas-static`, or `api`.** Those are the web
  UI's own routes (its socket, the liveness probe, the bundled
  libraries, the applets pages, the canvas page, the canvas layer's own
  files, the remote API). A file by one of those names is unreachable —
  the route answers first. Only the exact top-level name is reserved:
  `metrics.json` and `vendor.css` serve; a `vendor/` directory does not.
- **Every painted colour is a `--jinn-` token.** Use `--jinn-bg`,
  `--jinn-fg`, `--jinn-accent`, `--jinn-border`, and the rest for page
  colours. Never write a hex literal, a named colour, or `rgb()` for
  something the user sees: a hard-coded colour follows neither theme. The
  main exception is a translucent drop shadow (which must be black in both
  themes, so no token can express it); the only other is a brand colour the
  user explicitly asked for.
- **Semantic states use the semantic tokens, not the chart palette.**
  Yes/good/success is `--jinn-ok` (**blue**), no/bad/failure is
  `--jinn-danger` (**orange**) — a blue/orange pair chosen because red/green
  fails for the most common colour-vision deficiencies — caution is
  `--jinn-warn`, and text on any saturated fill is `--jinn-on-accent` (white
  in light, near-black in dark). `--jinn-chart-1` … `--jinn-chart-6` are a
  **categorical** palette for data series only: their hues are arbitrary, so
  they carry no good/bad meaning. A verdict chip is
  `background: var(--jinn-ok); color: var(--jinn-on-accent)`.
- **All library paths are `/vendor/...`** — see the template's commented
  tags for the exact paths. They work offline; never write a remote
  resource URL (an `http` or `https` address in a `src`/`href`/`fetch`
  position) into artifacts. XML namespace strings inside SVG markup — the
  `xmlns` attribute naming the w3 dot org — are fine: they are
  identifiers, not fetches.
- **Never fetch data from the network inside the artifact.** Inline the
  data as a JS const, or write it to a sibling JSON file and fetch it
  relatively (`fetch('./data.json')`).
- The server **never edits your file** — it injects the hot-reload
  script, the interaction tracker, and the drawing layer into the HTTP
  response only. What you write is exactly what's on disk.
- **After writing a Mermaid diagram, check the served page for Mermaid error
  boxes.** A syntax error renders as a visible error box, not a blank page —
  read the error text and fix the diagram source. The type references list
  syntax shapes that are verified against this binary (architecture edge
  syntax and diagram-type names differ between Mermaid versions).

### Revising a page

The canvas is one shot *and* the surface for every shot after it. Once a
page is on screen and the user wants it changed — "make this nicer",
"fix the layout", "I don't like this part", "tighten it up", "polish
it", "iterate on it", or any reply that reads as feedback on something
already on screen — the page they are looking at is already the surface
for that change: they draw a box, type a note, and press **Build**, and
the Build arrives as a normal user turn. The user cannot say *where* in
prose as precisely as a box can, so leave the page up and let them
point. There is no second tool: the `canvas` call that showed the page
is the one that serves it for revision.

#### The workflow

1. **Have an artifact** — the HTML file the canvas is already serving, or
   one you write now (start from `canvas/artifact-template.md` as for any
   canvas page; every library and the theme block work the same).
2. **Serve it**: `canvas` tool call, passing the artifact path (a relative
   path resolves against the session's working directory). The result
   text contains the URL — **put that URL in your reply**. The page is
   bound to this session, and its Build comes back to this session.
3. **Wait for the Build.** The user draws, notes, and presses Build; the
   message arrives as a normal user turn, prefixed by a `<canvas-build>`
   block (see below). There is nothing for you to do until it does.
4. **Read the block, edit the file, save.** Every save hot-reloads the
   user's page within a quarter second — the user watches each edit
   land. Do **not** call the tool again after edits; the running canvas
   picks changes up by itself.
5. **Finish the turn.** The page's **Build** button reads *done* when
   this session returns to idle — when you stop, not when the file
   changes. So make every edit the Build asked for before you end the
   turn. The user's drawn boxes clear on *done*; on *canceled* or
   *failed* they stay, so the user can press Build again without
   redrawing.

A serve is remembered for the session. When that session is next loaded
— switched to in the terminal, or opened from the web UI — the page is
served again with no second `canvas` call, and the web UI's session dash
shows a **Canvas** row under the directory with an **open ↗** link, so
the user can open it any time; a session with no canvas shows the same
row reading `(none)`. The row reads `(none)` when the artifact is
deleted (the binding is cleared rather than left dead) or the session is
archived; merely switching away from the session keeps it.

#### What a Build sends

A Build is a user message whose whole text is one block:

```
<canvas-build regions="2" elements="1">
<region index="1" bbox="10,20,300,140">
make this chart taller
</region>
<region index="2" bbox="0,0,80,20">
</region>
<element index="1">
&lt;button class="go"&gt;Go&lt;/button&gt;
</element>
</canvas-build>
```

- A **region** is a box the user drew: `bbox` is `x,y,w,h` in the page's
  CSS pixels from the top-left. The text under it is the note the user
  typed; it is empty when they drew a box and wrote nothing — the box
  itself is the instruction ("change *this*").
- An **element** is the page's own markup for something the user clicked,
  or that lies inside a drawn region, `outerHTML` with `<`, `>`, `&`
  escaped. Use it to find the node in the file: a class, an id, a text.
  A `note="…"` on its tag is what the user typed after clicking it a
  second time; absent means they only selected it. Elements a region
  holds are chosen by geometry, so a box that crosses several carries
  each one, each without a note of its own — the region's note speaks
  for them.

Read the notes as the brief, the markup as the address, and the bbox as
a place. Edit the file so the marked elements and regions do what the
notes say; leave the rest alone. The values are the real text — an
element's markup is real HTML, exactly as the page holds it.

##### Where a region sits is part of the instruction

A `bbox` is where the user drew, in the page's own pixels from the
top-left. That position is information the note alone cannot carry, and
the two must be read together:

- **A region with no elements inside it, or beside the content, is a
  place to put something.** The user drew a box in empty space — a
  margin, a column that does not exist yet, the area left of the main
  content — and that is where the new thing belongs. Do not fold it into
  the existing layout because that is where content already lives; the
  box is the user telling you *there*. Create the column, the sidebar,
  the panel, or the slot at that location, and size it to roughly the
  box.
- **A region with elements inside it is about those elements.** The note
  says what to change; the markup says which nodes; the bbox says the
  extent of the change.
- **A region that spans most of the page is about the layout as a
  whole** — spacing, alignment, overall structure — not one node.

When the note and the position seem to disagree, the position wins on
*where* and the note wins on *what*. "Add a red border" on a box at the
far left means a red-bordered thing at the far left.

The viewport's size is not in the block; infer it from the bboxes. A box
whose `x` is small and whose `w` stops well before the largest `x + w`
you see sits at the left edge, beside content that begins further
right. A box whose `x + w` is the largest is at the right edge.

#### Rules

- **Never write the canvas layer yourself.** jinn injects it into the
  served page; the file on disk never contains it. Write the plain page.
- **Never edit the artifact to add a canvas script, a toolbar, or a note
  box.** If the page needs a control, it is the page's own; the canvas's
  controls live outside it.
- **The Build is the user's words.** Treat a `<canvas-build>` message as
  a request from the user with a precise address, and answer it with
  edits, not with a description of what you would change.
- **Finish before you stop.** The Build button follows the session's
  phase. A turn that ends mid-edit reports *done* for work that is not
  finished.
- **Every library serves to a canvas page** — Chart.js, Mermaid, KaTeX,
  three.js, p5, Vega, Kanti — from the same `/vendor/` paths on the web
  UI's origin. Nothing new to learn, nothing to install.
- **Headless verification is still yours.** Hot reload means the user
  sees every save; verify a nontrivial change headlessly first (see
  _Testing and debugging_ below) rather than letting the user's tab be
  the test bench.

#### What the user does

For reference, so you know what a Build has been through: the page opens
in **run** mode — the app alone, filling the page, nothing over it — so
the user uses what they were shown first. A pill (pencil, plus the
selection count once there is one) sits where the bar will be; tapping
it, pressing `R` or `E`, or pressing `Esc` brings the bar up into
**Build** mode, a transparent layer over the live app — the app stays
interactive, so the user can navigate to the screen they mean, then
draw. Two tools, one rule: *click once to select, click again to note,
✕ to remove.*

- **▭ Region**: drag a box. The elements it will contain are outlined
  live as it is drawn. Click the box to open its note; its `R1 ✕` tag
  removes it.
- **⌖ Element**: click an element to select it; click it again to open
  its note; its `E1 ✕` tag removes it. A `✓` joins the tag once a note
  is saved.

In a note box, **Ctrl+Enter** (Cmd+Enter on a Mac) saves the note and
closes the box; a plain Enter is a newline in the note, and **Esc**
closes it keeping the text.

The `»` at the bar's end puts it away again — every canvas affordance
goes, so the app fills the page. The page binds to its session on the
server, not to one browser tab: a reload re-connects, asks where the session stands, and resolves a
Build that was in flight from that answer — waiting and finding the
session idle means done. Boxes and notes survive hot reloads and browser
reloads until a Build completes; when the session goes idle after a
Build, every region and element clears, whether the bar is up or away.
While a Build is in flight the page carries a tint and a spinner, and
the Build button itself reads *sending…* then *building…*, so the user
is not tempted to use an app that is being rewritten under them.

The bar is one row: the two tools (icons, the active one filled), a
tally of what is selected, a dim *clear*, the **Build** button carrying
its count, and `»` at the end, which puts the bar away so the app fills
the page — a pill with the selection count stays in its place and brings
the bar back. `Esc` toggles it; `R` and `E` pick a tool; `Enter` Builds.
On a phone the bar docks at the bottom as one row with thumb-sized
targets. The user can type into the note box with the OS's own
dictation; jinn adds no voice capture.

### Feedback from the page (metrics)

Every served page already carries a small interaction tracker (injected
next to the reload script — never add it by hand; a second copy would
report every click twice). Clicks reach you with the user's **next chat
message** inside a `<canvas-metrics>` block.

#### When to use

Use metrics whenever you generate something that is interactive and has clickable things:

- Multiple choice interactions (report what choice the user made)
- Interactive diagrams (report the state of a slider so you have a rough idea of what the user is looking at)
- Other interactive things like a kanban board, a map with clickable areas, etc

You will be able to use the metrics to help assist the user further without the
need to rely on the user to report exactly what they did.

If you are unsure if you should add metrics, err on the side of adding metrics. The point
of the metrics is so that you have visibility into how the user is actually interacting
with the canvas application.

#### Integrating the metrics

Two ways to report — `data-metric` attributes on elements, or
`canvas.track(name, props)` from script:

```html
<button data-metric="clicked-foo">Foo</button>
<button data-metric="flavored-click" data-metric-flavor="vanilla">
  Vanilla
</button>
<div data-metric="nested-click"><span>inner</span></div>
<button onclick="canvas.track('script-click', {no: 1})">Track</button>
```

When the user finishes with the page and comes back and sends a message,
the clicks made will be prepended to their message. Clicks are in the same
order that they were made, presented as a numbered list. An example:

```
<canvas-metrics artifact="quiz.html">
1. clicked-foo
2. flavored-click {"flavor":"vanilla"}
3. nested-click
4. script-click {"no":1}
</canvas-metrics>
```

The field names are yours — events are delivered verbatim, no schema on
either side. Name events for what the user did (`quiz-answer`,
`section-open`, `filter-changed`); the props are the context you'd want
if the user only said "the quiz is broken".

Notes:

- Clicks only — there is no dwell time, scroll depth, or visibility
  tracking, by design.
- Events accumulate server-side (bounded; oldest dropped) and are
  consumed on delivery: they ride the first user message sent after the
  activity, then the buffer is empty. A message sent with no page
  activity carries no block.
- The delivery is one-way, page → you. To push updates the other way,
  keep using live reload: edit the file.

### Testing and debugging

The user's browser tab is not your test bench — for anything nontrivial
(surface plots, simulations, multi-library pages), verify the artifact
yourself before telling the user it works. Everything you need is already
on the machine: a headless Chromium/Chrome binary. No Node, no npm, no
test framework.

#### Verify headlessly

**Serve first, then verify against the served URL.** The vendored
libraries exist only inside the jinn binary; there is no `/vendor/`
directory on disk to point a static server at, and a page opened as a
`file://` URL or through `python3 -m http.server` gets a 404 for every
`/vendor/...` tag and fails for a reason that has nothing to do with the
page. Call the `canvas` tool, take the URL it returns, and load **that**
in headless Chromium — the page resolves its libraries the same way the
user's tab does, and the check proves the real thing. Never go looking
for the library files, and never stand up your own server for a page
that uses them.

Then **make the page write its own verdict into the DOM**:

```bash
# <base-url> is the URL the canvas tool returned, e.g. a 127.0.0.1 loopback address
chromium --headless=new --no-sandbox --disable-gpu-sandbox \
  --disable-dev-shm-usage --virtual-time-budget=10000 \
  --dump-dom "<base-url>"
```

- `--no-sandbox` is required in most agent/CI environments; keep it.
- `--virtual-time-budget=10000` fast-forwards timers and animations so the
  page reaches its settled state before the dump (roughly ms of wall time).
  **It fast-forwards the clock, not work**: a result that depends on a
  Worker doing real compute, a `fetch`, or wall-clock time is not done
  when the budget expires, and the dump shows the page as if it never
  ran. When the verdict depends on one of those, this recipe cannot see
  it — do not build a harness around that; check the page's input/output
  contract instead (see _Speech_ below for the audio case), or hand the
  URL to the user and stop.
- **`requestAnimationFrame` barely advances under the virtual clock.** A
  page whose motion is rAF-driven — a physics loop, a p5 sketch, a
  three.js render loop — looks frozen at its first frame: boxes still at
  their spawn height, a scene that never rotated. That is the harness,
  not the page. Two ways to see the settled state: drive the loop by hand
  in the page (a `?debug=1` block that calls the step function N times,
  then writes the verdict — the cheaper and usual answer), or run with
  `--remote-debugging-port=<port>` and read the DOM over that port after a
  real wait, which lets rAF run on wall-clock time.
- **A WebGL page under headless software GL is slow, and virtual time
  does not help.** Headless Chromium has no GPU; `--use-angle=swiftshader
  --use-gl=angle --enable-unsafe-swiftshader` gives it a software one,
  which renders a lit scene at a fraction of real speed. The virtual
  budget fast-forwards the clock, not that compute, so `--dump-dom`
  captures while the scene is still on its first frames and the verdict
  never lands — it reads as "the page doesn't run" when the page is
  fine. For a 3D page, do not step the sim inside the rendered loop for
  the check: the `?debug=1` block should turn `renderer.shadowMap.enabled`
  off, step the **physics** only (`world.step()` N times, no
  `composer.render()`), and write the verdict from body positions. The
  served module graph and the WASM init are fast — three.js, OrbitControls
  and Rapier together load and initialise in about a quarter second through
  the canvas server — so a verdict that never arrives is a harness
  problem, not a hosting one.
- `--dump-dom` prints the final DOM. **It cannot see JS variables,
  `console.log`, or the canvas bitmap** — only markup.

So instrument the artifact while you're testing: have the code
`document.body.appendChild` a `<div data-result='...'>` carrying what it
proved — data point count, computed min/max, rendered element count,
`renderer.getContext()` readback totals. Then assert on the dumped HTML
with `rg` or `sed -n` through `bash`. For a canvas/WebGL render, read pixels back in
the artifact (`gl.readPixels` on the rendering context, or
`context.getImageData` for 2D) and record e.g. the count of distinct
colors into the verdict div: a scene that "rendered" paints many colors;
a black scene paints one.

For interactive checks beyond the settled state, drive the page from a
tiny injected `<script>` (dispatch synthetic events, step an animation,
set slider values) and let it stamp results into the same verdict div.

#### Reading failures

- **Verdict div missing entirely** → the script never produced output:
  classic-script syntax error, or a module whose import graph failed to
  resolve. Check with `--enable-logging=stderr` to see console text.
- **`Failed to fetch dynamically imported module: <url>`** — misleading:
  the URL was served fine (curl it to confirm 200). The real cause is one
  level deeper: that module's _own_ imports failed, or a top-level
  evaluation threw. Isolate by importing the suspect URL into a probe
  page inside `try/catch` — and to see the true underlying error, fetch
  the file as text, wrap it in a `Blob` URL, and `import()` that: the
  blob import surfaces the real message (e.g. "does not provide an
  export named 'X'" — a version/API drift — or "Failed to resolve module
  specifier './three.core.min.js'" — a missing sibling file).
- **3D scene renders black** → geometry loaded but nothing is lit, or the
  camera is inside the object. Add an `AmbientLight` + a
  `DirectionalLight`, pull the camera back, and re-run the pixel-count
  check.
- **Page looks right but numbers are wrong** → check the verdict values,
  not the pixels: dump the computed counts/min/max/first-row into the div
  and compare against the source data.

#### Mermaid is its own debugger

Mermaid does not throw on bad syntax — it renders a visible error box
into the page. The dump-dom output contains the box's text: read it, fix
the diagram source, re-dump. The type references list syntax shapes
verified against this exact vendored build; stay inside them.

#### Do not

- Don't screenshot as your only check — a screenshot shows pixels but not
  state, and you can't compare values from one.
- Don't build a Node/npm toolchain to test HTML. Everything above runs
  with the browser binary and shell text tools (`rg`, `sed -n`).
- Don't leave test instrumentation (verdict divs, injected drivers) in the
  final artifact — strip it once it passes, or gate it behind a
  `?debug=1` check.

### Picking the library

| The user wants                                                  | Use                                      |
| --------------------------------------------------------------- | ---------------------------------------- |
| Bar/line/pie/radar/scatter charts                               | **Chart.js**                             |
| Dense time series, thousands of points, zoomable                | **uPlot**                                |
| Rich interactive viz from JSON (Vega-Lite grammar)              | **Vega-Lite** (via vega-embed)           |
| Layered composition of scales/axes/marks, d3-flavored           | **Observable Plot** (+ D3 when needed)   |
| Flowcharts, sequence diagrams, gantt, mindmaps                  | **Mermaid** (text → diagram)             |
| Math typesetting (LaTeX)                                        | **KaTeX**                                |
| Generative/creative sketches, p5-style animation                | **p5.js**                                |
| Reactive UI with state (small dashboard widgets)                | **Vue** (global build) or **preact+htm** |
| Physics simulation (gravity, collisions)                        | **matter.js**                            |
| True 3D scenes — math surfaces, gamedev, molecules, model files | **three.js**                             |
| Highlighted code snippets in the artifact                       | **highlight.js**                         |
| Speech: read a passage aloud, say a flashcard, narrate           | **Kanti Tiny** (text → speech)            |
| A map / choropleth ("by country", "where")                        | **D3** (`geoPath`) + **topojson-client** + the vendored `world-atlas` data |
| A molecule from a SMILES string                                   | **SmilesDrawer**                          |
| Sheet music from ABC notation                                     | **abcjs**                                 |
| Hand-drawn / sketchy diagrams and sketches                        | **Rough.js**                              |
| Reorderable lists, a kanban board                                 | **SortableJS**                            |
| A dashboard the user rearranges (drag, resize)                    | **gridstack.js**                          |
| Icons in a page                                                   | **lucide**                                |
| Markdown body text on a page                                       | **marked**                                |
| 3D rigid-body physics (falls, stacks, joints)                     | **Rapier** (3D) — matter.js is 2D only    |
| A logo / icon / floor plan turned into a 3D solid                 | **three.js** + `SVGLoader`                |
| Bloom, glow, and other post effects in a 3D scene                 | **three.js** + `EffectComposer`           |

Default to Chart.js for a plain "chart of this data" ask; reach further
down the table only when the ask names the richer shapes.

Every library below is embedded in the jinn binary and served at `/vendor/`
while the canvas server is running. Versions are pinned in the canvas
slice's manifest; the paths are stable across upgrades.

| Path                                                      | Library                | Strengths                                                                                                                                                 | Watch out for                                                                                                                                                                                    |
| --------------------------------------------------------- | ---------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `/vendor/chartjs/chart.umd.js`                            | Chart.js               | The 80% chart: bar, line, pie, doughnut, radar, scatter. Tiny API, fast to write.                                                                         | Antialiasing-free pixel access and huge datasets are not its game.                                                                                                                               |
| `/vendor/uplot/uPlot.iife.min.js` + `uPlot.min.css`       | uPlot                  | Time-series at scale: 100k+ points, synchronized cursors, zoom. Needs the CSS link too.                                                                   | API is terse; you size the canvas yourself. Global is `uPlot`.                                                                                                                                   |
| `/vendor/vega/vega.min.js`                                | Vega                   | Full visualization grammar, lowest level.                                                                                                                 | Prefer vega-embed + Vega-Lite unless you need Vega's expressiveness.                                                                                                                             |
| `/vendor/vega/vega-lite.min.js`                           | Vega-Lite              | Declarative JSON chart grammar: encode data → marks → channels.                                                                                           | Spec, not code: large specs get unwieldy. Its global is `vegaLite` (not `vl`) — vega-embed calls it for you.                                                                                     |
| `/vendor/vega/vega-embed.min.js`                          | vega-embed             | One call (`vegaEmbed('#el', spec)`) to render a Vega-Lite spec with interactions.                                                                         | Loads the other two vega files itself — include all three tags.                                                                                                                                  |
| `/vendor/plot/plot.umd.min.js`                            | Observable Plot        | Concise d3-flavored plots: `Plot.dot(data, {x:, y:}).plot()`.                                                                                             | Pair with D3 for axes outside the default frame.                                                                                                                                                 |
| `/vendor/d3/d3.min.js`                                    | D3                     | Scales, shapes, axes, selections, force and hierarchy layouts — the toolbox.                                                                              | Full D3 is a commitment; Plot or Chart.js is usually enough.                                                                                                                                     |
| `/vendor/mermaid/mermaid.min.js`                          | Mermaid                | Text → diagram: ~25 types incl. flowchart, sequence, class, state, ER, gantt, git graph, mindmap, timeline, C4, quadrant, sankey, treemap, packet, radar. | Load with a **plain script tag** — the vendored build sets a `mermaid` global and is **not** an ES module (`import` fails). Syntax errors render as error boxes.                                 |
| `/vendor/katex/katex.min.js` + `katex.min.css` + `fonts/` | KaTeX                  | LaTeX math typesetting, fast, offline (fonts served alongside the CSS).                                                                                   | Include the CSS; use `katex.render(tex, el, { throwOnError: false })`.                                                                                                                           |
| `/vendor/p5/p5.min.js`                                    | p5.js                  | Creative coding: setup/draw loop, canvas drawing, generative art.                                                                                         | Runs an animation loop — stop it (`noLoop()`) for static images.                                                                                                                                 |
| `/vendor/vue/vue.global.prod.js`                          | Vue 3                  | Reactive state for widget-y dashboards without a build step.                                                                                              | Global build: use `Vue.createApp`, templates in-string.                                                                                                                                          |
| `/vendor/preact/standalone.umd.js`                        | Preact + htm           | Same idea as Vue with a JSX-less `html\`\`` tagged templates.                                                                                             | One global: `htmPreact` (contains `html`, `render`, hooks). Smaller ecosystem than Vue.                                                                                                          |
| `/vendor/highlightjs/highlight.min.js` + `github.min.css` + `github-dark.min.css` | highlight.js           | Syntax-highlight code snippets inside the artifact. Link both stylesheets, each under its own `prefers-color-scheme` query, so code follows the OS light/dark setting.  | Common languages only (core build — rust/python/typescript and friends are present); call `hljs.highlightElement`. Code does not follow the saved theme choice (it follows the OS only).                                    |
| `/vendor/matter/matter.min.js`                            | matter.js              | 2D rigid-body physics: gravity, collisions, constraints.                                                                                                  | Ties to your own canvas/render loop; it simulates, you draw.                                                                                                                                     |
| `/vendor/three/three.module.min.js` + `addons/`           | three.js               | Real 3D: math surfaces & vector fields, gamedev scenes, molecules, STL/OBJ/glTF models.                                                                   | ES module, not a script tag — needs an **import map** plus `<script type="module">` (see the template's commented block and `canvas/3d.md`). OrbitControls, SVGLoader, and the EffectComposer closure live under `/vendor/three/addons/`. |
| `/vendor/kanti/index.js`                                   | Kanti Tiny              | Offline English text → speech in the page. ES module: `import { speak, say, stream } from '/vendor/kanti/index.js'`. Design it into the page from the requirements — see _Speech_ below. | ES module, not a script tag. English only. Browsers gate audio on a user gesture.                                                                                                                  |
| `/vendor/d3/d3.min.js` + `/vendor/topojson/topojson-client.min.js` + `/vendor/worldatlas/countries-110m.json` | Maps | Choropleth, bubble, and boundary maps from Natural Earth 110m country outlines, offline, no tiles. `d3.geoPath`/`geoMercator` are in the vendored D3. | The data is a **fetched sibling** (`fetch('/vendor/worldatlas/countries-110m.json')`), not a script. No street tiles, no Leaflet — a tile server needs the network. |
| `/vendor/smiles/smiles-drawer.min.js`                     | SmilesDrawer           | 2D skeletal formula from a SMILES string, to a `<canvas>` or `<svg>`. Global `SmilesDrawer`; `SmilesDrawer.parse(smiles, tree => drawer.draw(tree, 'el', 'light'/'dark'))`. | Fonts to Arial/Helvetica, not the page font; it paints, so it does not follow the theme by itself — pass `'dark'` when `data-jinn-theme` is dark. |
| `/vendor/abcjs/abcjs-basic-min.js`                        | abcjs                  | ABC notation → engraved SVG, optional playback. Global `ABCJS`; `ABCJS.renderAbc('el', abcText)`. | Engraving quality depends on the ABC being well-formed; a bad tune renders with warnings in the output, not a thrown error. |
| `/vendor/rough/rough.js`                                 | Rough.js               | Sketchy hand-drawn SVG/canvas primitives: `rough.svg(el).rectangle(x, y, w, h, { roughness, fill })`. | IIFE, global `rough`. Decorative — do not use it for data charts; use it for the sketchnote/whiteboard look. |
| `/vendor/sortable/Sortable.min.js`                       | SortableJS             | Reorderable drag-and-drop lists; lists sharing a `group` name pass items between them (kanban columns). `Sortable.create(el, { group: 'cards' })`. | Touch + mouse; add `data-metric` to items so drops report back. Keyboard reorder is not built in — give a list an "up/down" button pair when the order matters. |
| `/vendor/gridstack/gridstack-all.js` + `gridstack.min.css` | gridstack.js        | Draggable, resizable, multi-column dashboard grid with save/restore of the layout. Global `GridStack`; `GridStack.init({ column: 12 })`. | Needs both the script and the stylesheet. Each widget is a `.grid-stack-item` with `.grid-stack-item-content`; read `grid.save()` to persist. |
| `/vendor/lucide/lucide.min.js`                           | lucide                | ~1,800 icons: write `<i data-lucide="menu"></i>`, call `lucide.createIcons()`. Inline SVG, coloured by `currentColor`. | Call `createIcons()` after any DOM that adds icons (Vue re-render, dynamic cards). Icon names are the kebab-case ones on lucide.dev; a wrong name leaves the `<i>` empty, not an error. |
| `/vendor/marked/marked.umd.min.js`                       | marked                | Markdown → HTML: `marked.parse(md)`. Global `marked`. | It does not sanitise. For any text the user did not write through you, keep to your own strings or strip the output before inserting it. |
| `/vendor/rapier/rapier.mjs`                              | Rapier                | 3D rigid-body engine. ES module, namespace export, WASM inlined: `await RAPIER.init()`, then `new RAPIER.World({x,y,z})`, `RigidBodyDesc.dynamic()`, `ColliderDesc.cuboid()`, `world.step()`. | The one vendored asset above 2 MB (~1.7 MB gzipped, ~4.3 MB raw): load it only on a page that needs physics. Rotations are plain `{x,y,z,w}` objects; no setup tables. See `canvas/3d.md`. |
| `/vendor/canvas.css`                                      | jinn canvas stylesheet | The web UI's light/dark palettes, spacing, system fonts, and a thin component layer: bare `button`/`input`/`select`/`textarea`/`table`/`dialog` styled on the tokens, plus `.jinn-btn--accent`, `.jinn-card`, `.jinn-badge--ok/--warn/--danger`, `td.num`. Follows the OS setting; the root's `data-jinn-theme` attribute overrides it. Always safe to link. | Does not style charts. Every component rule is overridable by name. |

### The mapping: what to build for the request

Route by what the user _asked for_, not by which library you know best.
Full per-area guidance, snippets, and antipatterns live in the reference
files listed after the tables.

#### Learning, study & explanation

| The user asks for                             | Represent it as                                                      | Libraries                |
| --------------------------------------------- | -------------------------------------------------------------------- | ------------------------ |
| An overview / one-page explainer of a topic   | Informational infographic page (header, sections, one visual each)   | HTML + canvas.css        |
| "Compare A and B" (options, libraries, plans) | Comparison page: side-by-side columns with shared row axes           | HTML + canvas.css        |
| A key term / vocabulary                       | Frayer grid (definition / characteristics / examples / non-examples) | HTML + canvas.css        |
| How concepts relate                           | Concept map — nodes + labeled arrows                                 | Mermaid flowchart        |
| Brainstorm / outline / organize thoughts      | Mind map (radial hierarchy)                                          | Mermaid mindmap          |
| Why something happened / root cause           | Fishbone-style cause map                                             | Mermaid flowchart        |
| History, milestones, version timeline         | Timeline (dated spine, grouped eras)                                 | Mermaid timeline         |
| Quiz me / flashcards for X                    | Flip cards, click-to-reveal Q → A                                    | HTML + CSS + a little JS |
| Teach me this algorithm / worked example      | Numbered walkthrough: code + annotation + intermediate states        | highlight.js + HTML      |
| Summarize a paper/lecture visually            | Sketchnote-style page (icons, arrows, short text)                    | HTML + inline SVG        |
| Study sheet / cheat sheet                     | Card grid: sections → cards, 2–3 columns, code highlighted           | HTML + highlight.js      |

#### Systems, code & process

| The user asks for                                | Represent it as                                     | Libraries                       |
| ------------------------------------------------ | --------------------------------------------------- | ------------------------------- |
| System architecture / how this app fits together | C4-style context or container diagram               | Mermaid C4Context or block      |
| Request lifecycle / how services talk            | Sequence diagram                                    | Mermaid sequence                |
| State machine / lifecycle of an entity           | State diagram                                       | Mermaid state                   |
| Database schema / data model                     | ER diagram                                          | Mermaid ER                      |
| Class relationships / OOP design                 | Class diagram                                       | Mermaid class                   |
| Decision flow / what happens when                | Flowchart with decision diamonds                    | Mermaid flowchart               |
| Branching strategy / merge history               | Git graph                                           | Mermaid gitGraph                |
| Module dependencies / import graph               | Compute the graph, draw it as a force layout        | D3 force                        |
| Where code is big / coverage by file             | Treemap (area = size, color = rating)               | Mermaid treemap or D3 hierarchy |
| Where time goes / profile breakdown              | Flame-graph-style icicle (width = share of samples) | D3 hierarchy (partition)        |
| Annotated code / explain this snippet            | Code block with margin callouts                     | highlight.js + HTML             |
| Diff two versions visually                       | Side-by-side pre blocks, additions/deletions tinted | highlight.js + HTML             |
| Wire format / packet / bit-field layout          | Packet diagram                                      | Mermaid packet                  |
| Grammar / syntax of a DSL                        | Railroad-style diagram                              | Mermaid railroad                |
| Plan / schedule with dependencies                | Gantt chart                                         | Mermaid gantt                   |
| Sprint progress / work remaining                 | Burndown line; cumulative-flow stacked area         | Chart.js                        |

#### Data questions

| The user asks for                             | Represent it as                                      | Libraries                          |
| --------------------------------------------- | ---------------------------------------------------- | ---------------------------------- |
| "Chart this data" (default)                   | Bar or line chart                                    | Chart.js                           |
| Compare values across categories              | Grouped bar (horizontal when labels are long)        | Chart.js                           |
| Trend over time                               | Line / area; small multiples for many series         | Chart.js; Vega-Lite for facets     |
| Huge time series (100k+ points, dense, zoom)  | Dense line with synchronized cursors                 | uPlot                              |
| Distribution / spread / outliers              | Histogram, boxplot, error bars                       | Vega-Lite                          |
| Correlation of two variables                  | Scatter + trend line (loess/regression built in)     | Vega-Lite                          |
| Composition / "what fraction"                 | Pie (≤5 slices) or stacked bar; treemap beyond that  | Chart.js; Mermaid treemap          |
| Ranking / leaderboard / benchmark results     | Sorted horizontal bar; bump chart for rank-over-time | Chart.js                           |
| Budget vs actual / vs target                  | Deviation bars or bullet-style rows                  | Chart.js + rule annotations        |
| "How the total moved" (bridge from X to Y)    | Waterfall (floating stacked bars)                    | Chart.js or Vega-Lite              |
| Flow between stages / where traffic goes      | Sankey                                               | Mermaid sankey                     |
| Hierarchy with sizes (spend, disk usage, org) | Treemap / sunburst / icicle                          | Mermaid treemap; D3 for control    |
| "N percent of the whole" (one number)         | Waffle grid (10×10) or big-number KPI card           | HTML + canvas.css                  |
| Progress toward a goal                        | Gauge / bullet row / progress bar                    | HTML + canvas.css                  |
| Uncertainty / confidence intervals            | Error bars / bands                                   | Vega-Lite                          |
| Heatmap (two dimensions × intensity)          | Rect heatmap; calendar heatmap for daily activity    | Vega-Lite or D3                    |
| Prioritize / 2×2 matrix                       | Quadrant chart                                       | Mermaid quadrant                   |
| Strategy / evolution map                      | Wardley-style map                                    | Mermaid flowchart styled as stages |
| Cost / token usage over time                  | Stacked time series + summary table                  | uPlot or Vega-Lite                 |

#### Specialist, science & play

| The user asks for                                                    | Represent it as                                    | Libraries                        |
| -------------------------------------------------------------------- | -------------------------------------------------- | -------------------------------- |
| Math formula / derivation                                            | Typeset LaTeX                                      | KaTeX                            |
| Shape of a function / equation                                       | Function plot                                      | Observable Plot or Vega-Lite     |
| Surface z = f(x, y) / multivariable calculus                         | 3D surface mesh (code geometry, no assets)         | three.js                         |
| Vector fields, gradient/loss-surface descent                         | 3D field of arrows; sphere walk on the surface     | three.js                         |
| Multivariable data / embedding clusters                              | 3D scatter (or 2D first — see the 3D bar below)    | three.js                         |
| Crystal lattices / simple molecules (3D)                             | Ball-and-stick from hard-coded coordinates         | three.js                         |
| "View / inspect this STL/OBJ/glTF model file"                        | Load into a lit scene with an orbiting camera      | three.js + loader addon          |
| Gamedev / computer-graphics concept (camera, lighting, PBR, shadows) | Small 3D scene demonstrating exactly that concept  | three.js                         |
| "Let me tweak the parameters"                                        | Interactive playground: sliders + live re-render   | Vue + Plot, or p5                |
| Gravity / pendulum / waves / orbits                                  | Animated simulation                                | p5 (2D) / three.js (3D)          |
| Collisions / rigid bodies                                            | Physics simulation                                 | matter.js (+ your own draw loop) |
| Force diagram / free-body problem                                    | SVG arrows sized and labeled per force             | Inline SVG; p5 to animate        |
| Circuit / schematic explanation                                      | Schematic symbols + (when useful) a pictorial view | Inline SVG                       |
| "Make it move" on a static diagram                                   | Rebuild as an interactive simulation               | p5 or Vue                        |
| Generative art / ambient animation                                   | Generative sketch                                  | p5                               |

Default to the **simplest genre that answers the question** — the smallest
diagram or plainest chart that carries the point beats an elaborate one,
and a static page beats an interactive one unless a parameter is the point.

### References

Read the one that matches the request; each carries detailed mappings,
verified snippets, and its own antipatterns section (paths relative to this
file's directory):

| File                                          | Covers                                                                                                                                           |
| --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `canvas/artifact-template.md`             | The single-file HTML skeleton with every library tag ready to uncomment                                                                          |
| `canvas/charts-and-data.md`               | Chart selection by intent, statistical marks, business chart genres (waterfall, Pareto, bump, waffle, quadrant), dashboards                      |
| `canvas/diagrams-for-systems-and-code.md` | The verified Mermaid type catalog and syntax notes, C4/UML selection, dependency graphs, annotated code and diff pages                           |
| `canvas/learning-and-study.md`            | Infographic page layouts, graphic organizers (Frayer, T-chart, concept maps), timelines, flashcards, cheat sheets                                |
| `canvas/flows-hierarchies-networks.md`    | Sankey/alluvial, treemap/sunburst/icicle, dendrograms, force-directed graphs, heatmaps                                                           |
| `canvas/interactive-and-simulation.md`    | Explorable-explanation discipline, p5 sketches, matter.js, Vue widgets, when interactive beats static                                            |
| `canvas/specialist-and-scientific.md`     | Math pages, function plots, physics/force diagrams, schematics, maps, and the honest gaps                                                        |
| `canvas/3d.md`                            | Real 3D with three.js: the import-map loading pattern, surfaces/vector fields, molecules, model viewers, gamedev/CG scenes, and when 2D beats 3D |

#### Combining libraries

- Vega-Lite: include all three vega tags and call `vegaEmbed('#el', spec)`.
- Observable Plot + D3: Plot renders into a div; D3 selects inside it for
  annotations.
- KaTeX + anything: independent; math typesetting layers onto any page.
- Mermaid: **plain script tag** (`<script src="/vendor/mermaid/mermaid.min.js"></script>`),
  independent of the UMD tags. Do not copy the template's commented
  module-import line — with this build it throws.
- three.js: needs the **import map before the module script** (see the
  template's commented block). Mixes freely with the UMD libraries —
  a KaTeX label layer over a 3D scene works; so does a Vue panel
  driving a three.js scene's uniforms.

#### Speech

Kanti Tiny turns English text into speech entirely in the page — no
network, no server, no model download. It is a **capability the page
uses**, not a feature to demo: decide what the page needs spoken and
when, then reach for the call that fits. Do not add a "Speak" button by
default — that is one requirement among many, and usually not the one
the page has.

Load it as a module and import what the design needs:

```html
<script type="module">
  import { speak, say, stream, wav, sampleRate, KantiError } from '/vendor/kanti/index.js';
</script>
```

| Export | What it does | Resolves to |
| --- | --- | --- |
| `speak(text)` | Synthesises and plays through Web Audio. | A promise for when playback **ends**. Rejects with `KantiError` code `GESTURE` when called outside a user gesture. |
| `say(text)` | Synthesises without playing. | A promise for an `Int16Array` of mono PCM at `sampleRate` (24000 Hz). |
| `stream(text, onSamples)` | Synthesises and hands chunks to `onSamples` as they are produced. | A promise for when the last chunk was handed over. |
| `wav(samples)` | Wraps `say()`'s output in a WAV container. | `Uint8Array` of a 16-bit mono WAV file. |
| `sampleRate` | The output rate. | `24000`. |
| `KantiError` | The error class; `.code` is one of `TEXT`, `SEED`, `GESTURE`, `AUDIO`, `SYNTHESIS`, `WORKER`. | — |

Blank text rejects with `TEXT`.

**The gesture rule shapes every design.** A browser lets audio start
only after the user has clicked, tapped, or pressed a key on the page.
`speak()` called from a `click` handler is inside the gesture; called
from a timer, a `load` event, or an `await` that outlived the handler,
it is not, and rejects with `GESTURE`. Once the user has interacted,
later calls are free — so a page that narrates on load needs one
interaction first (a "Start" on the intro card is the honest shape),
and a page that already has a click can speak from it.

Fit the call to what the page needs:

| The page needs | Use | Because |
| --- | --- | --- |
| Say a word when a flashcard flips, a choice is picked, a step completes | `speak(text)` from that element's handler | The interaction is already the gesture. |
| Narrate the page on load | One "Start" interaction, then `speak()` from it | Audio cannot begin before any gesture; make the first click the unlock rather than a mysterious silence. |
| Highlight the word being spoken, live captions, a karaoke line | `stream()` with the text split to match chunk boundaries | Chunks arrive as produced, so the page can advance in step with the audio it is about to play. |
| A waveform, a VU meter, an audio file to download | `say()` then draw from the samples, or `wav()` for a file | Samples in hand are anything the page can draw or save. |
| Stop, pause, or skip what is playing | `say()` and play the samples through the page's own `AudioContext` | `speak()` owns its node and exposes no handle; a page that must interrupt cannot use it. |

A queue is just `await speak(...)` in sequence — calls are serialised,
so a page that speaks several lines in a row can `for ... await` them.

**Verifying speech: do not.** Headless Chromium has no speakers and no
gesture, `--virtual-time-budget` does not wait for the Worker (see
_Verify headlessly_), and the only real test is a human hearing it.
Check the contract once if you must — `say('Hello.')` resolves to a
non-empty `Int16Array` — then serve the page, hand over the URL, and
stop. Building a browser-automation harness to prove audio plays is
never worth it.

`element.js` beside it defines a `<kanti-say>` custom element — a
button with a built-in "Speaking…" state and error output
(`<kanti-say text="Hello">Speak</kanti-say>`, after
`import '/vendor/kanti/element.js'`). It is for the one design where a
speak button *is* the requirement. Its button lives in a shadow root,
so mark the
`<kanti-say>` host with `data-metric` — not an inner element — for the
click to report.

#### Data in

Inline small datasets as JS consts. For bigger data or data shared across
artifacts, write a sibling file (`data.json`) and `fetch('./data.json')` —
the server serves the artifact's directory watch scope over the same
origin, and a sibling change triggers reload like an artifact change does.

#### Styling

Link `/vendor/canvas.css` (the template does). Use its custom properties
(`--jinn-bg`, `--jinn-fg`, `--jinn-accent`, `--jinn-space`, font stack) so
artifacts match the web UI's palette.

The stylesheet also styles the page's native controls by default: a bare
`<button>`, `<input>`, `<select>`, `<textarea>`, `<table>`, `<details>`,
and `<dialog>` already match the palette in both themes, so write plain
HTML and reach for a class only when the bare look is not the point:

- `class="jinn-btn--accent"` on a `<button>` — the primary action.
- `class="jinn-card"` — a raised, bordered panel.
- `class="jinn-badge jinn-badge--ok"` (or `--warn`, `--danger`) — a
  semantic pill; the semantic tokens are blue/orange/amber, not the chart
  palette.
- `class="num"` on a numeric `<td>`/`<th>` — right-aligned tabular digits.

Every rule is one class or one element selector, so a page's own CSS
overrides any of them by name.

Theming works at two levels. **System-following is automatic** — every
token is a `light-dark()` pair resolved from `data-jinn-theme` on `<html>`,
and with no attribute the page follows the OS. **Honouring a saved choice
is not automatic**: the user's light/dark/system pick is stored in a
`jinn-theme` cookie, and the page must read it before first paint and set
the attribute. That is the four-line script in the skeleton and in
`canvas/theme-toggle.md` Part A — copy it in and do not remove it.
Parts B–D of that reference add an optional in-page toggle button that
*writes* the cookie; most pages do not need it.

Only a `<canvas>`/WebGL page needs extra work: CSS repaints itself when
the attribute changes, but painted bitmaps do not, so re-render on a
`data-jinn-theme` mutation and on a `prefers-color-scheme` change (see
`canvas/theme-toggle.md`).
