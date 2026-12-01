---
name: applets
description: Save an agent-built HTML page as a durable applet — a small standalone web page jinn serves and the user reopens any time. Build a fresh applet from scratch, promote the current canvas artifact by copying it onto the shelf of saved applets, or export a saved applet as one standalone HTML file that opens without jinn. Listed in the `<leader>sa` picker. Use when the user wants to "keep this", "save this app/applet", "make it persistent", reopen a page later without asking you to rebuild it, or "export", "standalone", "single file", "send it to someone" for an applet they already have — but not for ordinary "build me an app/CLI/web app" requests, which are just coding tasks.
---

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

## Workflow 1 — build an applet

1. **Build the page** as a self-contained HTML file, following the
   canvas skill's authoring rules (self-contained file, `/vendor/`
   library paths only, no network fetches, inline your data). Do **not**
   serve it with the `canvas` tool — the saved applet is how the user
   opens it.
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

## Workflow 2 — promote the current canvas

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

## Workflow 3 — export an applet as a standalone file

An export is **one HTML file that opens from `file://` with nothing else
running** — no applets server, no `/vendor/` tree, no sibling files. It
is how an applet leaves the machine: send it, keep it after jinn is gone,
open it by double-click. The saved applet is never touched; the export
is a new file.

You carry out the export yourself with whatever tools the host has. No
script is shipped for it. The technique is worked through, shape by
shape, with the real before-and-after of each, in
[`references/standalone-export.md`](references/standalone-export.md) —
read it, and follow the section for every shape the page uses. Plain
scripts and stylesheets are a paste. KaTeX's fonts and three.js's
modules each have one rewrite that matters, and the reference shows it.

1. **Read the page** (`~/.local/share/jinn/applets/<id>/index.html`)
   and list what it references: `/vendor/` scripts, `/vendor/`
   stylesheets (and their `media`), KaTeX, a three.js import map, sibling
   files, any `fetch(` of a sibling.
2. **Get the library bytes** per the reference's §2 — the libraries are
   embedded in jinn, not on disk, so start the server with the `canvas`
   tool and fetch `/vendor/<path>` from the URL it returns (the applets
   server, if the user has it up, serves the same tree). Read fonts and
   images as bytes, never as text (§3).
3. **Build the file**, applying the reference's section for each shape
   you found: inline scripts (§4), stylesheets with `media` kept (§5),
   KaTeX's fonts as data URLs (§6), three.js rebuilt as one classic
   script (§7), a fetched sibling as a constant (§8).
4. **Write it to the current working directory** as `<id>.html`, where
   `<id>` is the applet's directory name. A re-export overwrites the
   earlier file without asking — the id is stable, and a stale copy is
   the worse outcome.
5. **Prove it before you report** (the reference's §10): open the file by
   `file://` in a browser and confirm the page renders, the browser made
   no `http(s)` requests, and the console has no errors. Check a page
   with fonts in Firefox as well as Chromium. If it fails, fix the cause
   and check again.
6. **Report the path**, and nothing else. One line: `wrote
   /home/me/proj/<id>.html`. The user opens it themselves.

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
