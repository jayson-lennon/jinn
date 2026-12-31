# Slate

The slate is the canvas's revision surface. A canvas page is one shot: the
agent writes it, the user looks at it, and the only way to change it is to
describe the change in chat. A **slate** is the same page with a layer over
it that lets the user *point*: draw a box around what's wrong, say what
belongs there, and press **Build**. The agent gets the box, the words, and
the page's own markup for the elements inside it, and rewrites the page in a
real turn with its tools. No screenshot, no vision model — the message is
text.

## When to serve a slate

Serve a slate whenever the user wants to **change** a page rather than
just see one: "make this nicer", "fix the layout", "I don't like this
part", "tighten it up", "polish it", "iterate on it", or any reply that
reads as feedback on something already on screen. The user cannot tell you
*where* in prose as precisely as a box can, so hand them the box.

Keep the canvas for the first "show me" — a chart, a diagram, a demo —
where the user has not seen anything yet. Once a page exists and the ask
is about changing it, serve that page as a slate.

## The workflow

1. **Have an artifact** — the HTML file the canvas is already serving, or
   one you write now (start from `canvas/artifact-template.md` as for any
   canvas page; every library and the theme block work the same).
2. **Serve it**: `slate` tool call, passing the artifact path (a relative
   path resolves against the session's working directory). The result
   text contains the URL — **put that URL in your reply**. The URL is on
   the **web UI's own port**, at `/slate/<session-id>`: the page is bound
   to this session, and its Build comes back to this session.
3. **Wait for the Build.** The user draws, notes, and presses Build; the
   message arrives as a normal user turn, prefixed by a `<slate-build>`
   block (see below). There is nothing for you to do until it does.
4. **Read the block, edit the file, save.** Every save hot-reloads the
   user's page within a quarter second, exactly as the canvas does — the
   user watches each edit land. Do **not** call the tool again after
   edits; the running slate picks changes up by itself.
5. **Finish the turn.** The page's **Build** button reads *done* when this
   session returns to idle — when you stop, not when the file changes. So
   make every edit the Build asked for before you end the turn. The user's
   drawn boxes clear on *done*; on *canceled* or *failed* they stay, so
   the user can press Build again without redrawing.

A second `slate` call for the same session re-targets that session's page
to the new artifact at the same URL; another session's slate is untouched.

## The slate comes back on its own

A serve is remembered for the session. When that session is next loaded
— switched to in the terminal, or opened from the web UI — the page is
served again with no second `slate` call, and the web UI's session dash
shows a **Slate** row under the directory with an **open ↗** link, so the
user can open it any time; a session with no slate shows the same row
reading `(none)`. Edit the artifact and save; the page hot-reloads as
before.

The row reads `(none)` when the artifact is deleted (the binding is cleared
rather than left dead) or the session is archived. Merely switching away
from the session keeps it.

## What a Build sends

A Build is a user message whose whole text is one block:

```
<slate-build regions="2" elements="1">
<region index="1" bbox="10,20,300,140">
make this chart taller
</region>
<region index="2" bbox="0,0,80,20">
</region>
<element index="1">
&lt;button class="go"&gt;Go&lt;/button&gt;
</element>
</slate-build>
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

### Where a region sits is part of the instruction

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

## Rules

- **Never write the slate layer yourself.** jinn injects it into the
  served page; the file on disk never contains it. Write the plain page.
- **Never edit the artifact to add a slate script, a toolbar, or a note
  box.** If the page needs a control, it is the page's own; the slate's
  controls live outside it.
- **The Build is the user's words.** Treat a `<slate-build>` message as a
  request from the user with a precise address, and answer it with edits,
  not with a description of what you would change.
- **Finish before you stop.** The Build button follows the session's phase. A
  turn that ends mid-edit reports *done* for work that is not finished.
- **The vendor set is the canvas's.** Every library the canvas serves —
  Chart.js, Mermaid, KaTeX, three.js, p5, Vega, Kanti — serves to a slate
  page from the same `/vendor/` paths on the web UI's origin. Nothing new
  to learn, nothing to install.
- **Headless verification is still yours.** A slate's hot reload means
  the user sees every save; verify a nontrivial change headlessly first
  (see _Testing and debugging_ in [`canvas.md`](canvas.md)) rather than
  letting the user's tab be the test bench.

## What the user does

For reference, so you know what a Build has been through: the page opens
in **Build** mode with a transparent layer over the live app — the app
stays interactive, so the user can navigate to the screen they mean, then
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

A **Use** toggle hides every slate affordance so the app fills the page.
The page binds to its session on the server, not to one browser tab: a
reload re-connects, asks where the session stands, and resolves a Build
that was in flight from that answer — waiting and finding the session
idle means done. Boxes and notes survive hot reloads and browser reloads until a Build
completes; when the session goes idle after a Build, every region and
element clears, whether the bar is up or away. While a Build is in flight
the page carries a tint and a spinner, and the Build button itself reads
*sending…* then *building…*, so the user is not tempted to use an app that
is being rewritten under them.

The bar is one row: the two tools (icons, the active one filled), a tally
of what is selected, a dim *clear*, the **Build** button carrying its
count, and `»` at the end, which puts the bar away so the app fills the
page — a pill with the selection count stays in its place and brings the
bar back. `Esc` toggles it; `R` and `E` pick a tool; `Enter` Builds. On a
phone the bar docks at the bottom as one row with thumb-sized targets.
The user can type into the note box with the OS's own dictation; jinn adds
no voice capture.

## See also

- [`canvas.md`](canvas.md) — the first-shot surface, the authoring
  workflow, the library mapping, and headless verification, all of which a
  slate shares.
- [`webui.md`](webui.md) — the web UI the slate is served from, and how
  a `<slate-build>` entry reads in its transcript.
