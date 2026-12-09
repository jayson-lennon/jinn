# Applets — saved pages the user can reopen

An **applet** is a snapshot of an agent-built page in
`~/.local/share/jinn/applets/<id>/`, served by jinn's applets server
(loopback by default) and listed in the `<leader>sa` picker, where
`ENTER` opens it in the user's browser any time — even after the
session that built it is gone.

An applet is a *saved, re-openable* page — a small standalone web page
hosted by jinn. Ordinary app-building requests ("make me a web app")
are just coding tasks and do not involve applets; saving, re-opening,
and exporting pages does.

Building and serving the page itself is [`canvas.md`](canvas.md);
the standalone export is [`canvas-export.md`](canvas-export.md).

## The picker and the saved copies

"Keep this" or "save this as an applet" turns the current canvas page
into a snapshot under `~/.local/share/jinn/applets/`. The agent can also
build an applet from scratch. The agent's authoring workflows — build one
from scratch, promote the current canvas — are below; export is
[`canvas-export.md`](canvas-export.md). Either way:

- Open the picker with `<leader>sa`; it shows every saved applet with a
  live filter, and a status line in its footer: `<server offline>` until
  the applets server has bound, then `serving http://127.0.0.1:<port>`
  in green. Opening the picker wakes the server (it binds on the first
  picker open, or on the first `<enter>`), so the address is visible
  without opening an applet first. `<enter>` opens it in your browser,
  `<c-enter>` opens it in a **kiosk window** — full-screen, chromeless,
  even while your normal browser is running (jinn launches a
  Chromium-family browser it finds with its own profile; set
  `[applets] kiosk_command` in `jinn.toml` to launch a specific browser
  instead — `{url}`, `{profile}`, `{id}`, and `{title}` are substituted
  into your command verbatim). `<c-r>` renames, `<c-d>` deletes (removes
  the saved copy for good), `<esc>` closes.
- In the web UI, the `☰` menu's **Applets** item opens the saved applets
  as a filterable list of new-tab links; rename, delete, and kiosk are
  the TUI's (`webui.md` → [Pickers](webui.md#pickers)).
- An applet is a **snapshot**. Later improvements to the canvas page it
  came from stay on the canvas; the applet keeps the copy it was made
  from. Ask the agent to re-promote (a fresh copy) when you want the
  improvements.
- Click metrics come only from a live canvas page. The applets server
  sends the page exactly as saved, so an opened applet is a static copy.
- Asking the agent to **export** an applet produces one self-contained
  HTML file in the session's working directory, named after the applet
  (`scene-camera-lab.html`), that opens straight from the file with no
  jinn running — every library and font it uses is inside it. The agent
  checks it in a browser before it reports the path. It is a copy: the
  saved applet stays on the shelf, and re-exporting overwrites the file.
  The procedure is [`canvas-export.md`](canvas-export.md).
- Hand edits work too: each applet is a plain directory with
  `index.html` plus any data files, cataloged in `applets.json` beside
  them. The picker rescans when opened, so external changes show up; an
  applet whose directory is deleted disappears from the list.

Renaming and deleting in the picker rewrite the catalog. The picker is
the source of truth for titles and order.

## Build an applet from scratch

1. **Build the page** as a self-contained HTML file, following the
   authoring rules in [`canvas.md`](canvas.md) (self-contained file,
   `/vendor/` library paths only, no network fetches, inline your data).
   Do **not** serve it with the `canvas` tool — the saved applet is how
   the user opens it.
2. **Choose an id and a title**. The id is the directory name and URL
   segment: lowercase letters, digits, and hyphens (`sales-dashboard`,
   `ph-equilibrium-lab`). The title is what the picker shows (`Sales
   Dashboard`).
3. **Save the artifact directory** under
   `~/.local/share/jinn/applets/<id>/`: the entry page must be
   `index.html`; siblings (data JSON, extra CSS) sit beside it and are
   served at `<id>/<sibling>`.
4. **Register the applet** by adding its entry to
   `~/.local/share/jinn/applets/applets.json` (create the file if
   missing):

   ```json
   {
     "entries": [
       {
         "id": "sales-dashboard",
         "title": "Sales Dashboard",
         "created_at": "<current UTC time, ISO 8601>"
       }
     ]
   }
   ```

   Keep the array sorted newest-first (highest `created_at` first).
5. **Tell the user**: the applet is saved; open it with `<leader>sa` →
   `ENTER` in the picker. Do not paste a URL — the server binds lazily
   on the first open, so the port does not exist until then.

## Promote the current canvas

1. **Locate the canvas artifact** you are serving: the path from the
   original `canvas` tool call. The artifact is an HTML file; any
   siblings it fetches sit beside it in the same directory.
2. **Choose an id and a title**. The id is the directory name and URL
   segment: lowercase letters, digits, and hyphens (`sales-dashboard`,
   `ph-equilibrium-lab`). The title is what the picker shows (`Sales
   Dashboard`).
3. **Copy the artifact directory** to
   `~/.local/share/jinn/applets/<id>/`, renaming the entry HTML file to
   `index.html`. Copy every sibling the page fetches; siblings are
   served at `<id>/<sibling>`. The copy is a **snapshot**: later edits
   to the canvas file never change the saved applet, and the saved
   applet will not live-reload the way the canvas tab does — say so
   when you promote.
4. **Register the applet** by adding its entry to
   `~/.local/share/jinn/applets/applets.json` (create the file if
   missing):

   ```json
   {
     "entries": [
       {
         "id": "sales-dashboard",
         "title": "Sales Dashboard",
         "created_at": "<current UTC time, ISO 8601>"
       }
     ]
   }
   ```

   Keep the array sorted newest-first (highest `created_at` first).
5. **Tell the user**: the applet is saved; open it with `<leader>sa` →
   `ENTER` in the picker. If the canvas artifact improves later and the
   user wants the improvements, re-do the promotion (a fresh copy), not
   an edit in place.

## Rules

- **Self-contained directories.** Everything the page fetches must be in
  the applet directory or under `/vendor/…` (same offline library
  inventory as canvas). No remote URLs in `src`/`href`/`fetch`.
- **`applets.json` is the catalog of record for titles and order.** A
  directory without a row is not listed. An entry whose directory is
  gone disappears at the next picker open (jinn reconciles).
- **The id is constrained**: `[a-z0-9-]+`, no dots, no slashes, not
  `applets.json` (that file is never served as an applet). A malformed
  entry is silently dropped by jinn — check your id format.
- **Never write applet files outside `~/.local/share/jinn/applets/`.**
  Never edit the picker, server, or bind config by hand; `[applets]
  bind` in `jinn.toml` configures the bind and needs a jinn restart.
- The user's own renames and deletes (`<c-r>` / `<c-d>` in the picker)
  rewrite `applets.json`; do not assume your last write is still current
  if the user has touched the picker since.
- **When unsure the page is ready, test it as a canvas artifact first**
  (that workflow has live reload), then promote once it works.
