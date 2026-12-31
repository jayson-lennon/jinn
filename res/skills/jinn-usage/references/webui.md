# The web UI

A running jinn instance serves a browser UI at the root of its own port.
It is a mirror of the TUI with web UX: the same sessions, the same
transcript, the same single active session, and every action publishes
the same message the TUI's keybind does.

It covers the core loop — sessions and the library, the transcript and
its entry menu, the status bar and its session dash, images, the pickers,
themes, model refresh, and creating a session. The features that live on
the TUI alone are in [TUI-only features](#tui-only-features).

It is a **single-user, unauthenticated** surface — reach it over loopback
or a VPN you secure.

Its two palettes are dark and light, with a system mode that follows the
browser. Dark mode is a dark grey page with light text; light mode is a
pale page with dark text, and the filled buttons (Send, Q, Cancel) keep
white text on their coloured fill in both. It honours the OS's
reduced-motion setting: the breathing dots and the busy mark's halo stop
animating.

## Open it

Point a browser at the port's root, `http://127.0.0.1:8388/` by default
(or the `[webui]` bind
you configured — see the **Web UI** entry under
[Common asks → settings](configuration.md#common-asks--settings)).

The TUI's Dashboard tab names the address the server is running on, on
its **webui** row. Copy that line when the bind differs from the default
or uses port `0`. A wildcard bind (`0.0.0.0` / `::`) spans every
interface, and the row reads `serving on port <port> on all
interfaces (http://<your-ip>:<port>)`. Substitute your machine's IP.

The same row is the slice's health line. After the address it carries
`· N page(s) · last hello X ms`: how many browser pages are connected and
how long the last connect took to be answered. A connect's reply past
five seconds, or a write to a page that stalls, turns the row to a
warning tone and names the stall. A stuck web UI is visible from the TUI
alone.

**From another device — a phone, a tablet, a laptop.** The page is built
for a phone as much as for a desk, and everything under
[What it does](#what-it-does) is a tap: read the transcript, type a reply
in the composer, queue one behind a running turn, cancel, switch sessions,
fork, archive, pick a model, change persona, tools, and MCP servers. It is
the way to use jinn away from the terminal. The device has to reach this
machine's address: bind `[webui]` to an interface it can route to, or
bring loopback along through a VPN or an SSH tunnel. The page has
**no login**, so keep it on a network you trust. **Add to Home Screen**
installs it as an app, and [notifications](#notifications) then arrive as
a banner that taps through to the finished session.

One browser tab is the supported model. Two tabs both work, each on its
own.

## Install it

The page is an installable web app. **Add to Home Screen** (Android
Chrome, or iOS Safari under **Share**) or **Install app** (desktop
Chrome/Edge, in the address-bar menu) installs it as a standalone app
with its own icon. The installed app opens at the instance's root, on
the same sessions and the same single active session as the browser tab.

The bar above the page follows the chosen colour mode: the dark palette's
background in dark mode, the light one's in light, and the OS's in system
mode. An installed app picks up a jinn update by reloading itself — see
[Reconnecting](#reconnecting).

## What it does

- **Sessions | Library** — the sidebar's two-segment control chooses
  which list it shows: the loaded sessions outside the library, or the
  library members. Exactly one shows at a time. In either list the active
  session is highlighted, and clicking a row activates that session. The
  TUI follows.
  - Each row's `⋮` offers **add to library** or **remove from library**,
    which moves the session to the other list.
  - **teardown + archive** runs that session's teardown lifecycle, then
    archives it — the terminal's `x`. A session with nothing to tear down
    is archived at once.
  - **teardown + archive tree** and **archive tree** act on the session's
    whole subtree — the terminal's `X` and `A`. Each asks first: a tap
    turns the item into a confirm line naming how many sessions it will
    take, and a second tap on the same item runs it. A tap anywhere else
    drops the confirm. **teardown + archive tree** runs only the root
    session's teardown; its descendants are archived as they are.
  - **archive** archives the session and skips the teardown lifecycle.
  - **Reset context** force-excludes every non-pinned entry of that
    session, so the model sees only the pins on its next request — the
    terminal's `R`. The transcript stays as it is and nothing is sent; a
    session running a turn is refused with a toast.
  - **copy session id** puts that session's id on the clipboard — the
    terminal's `y`. A toast confirms the copy; it works over an http LAN
    address too, where the browser has no modern clipboard API.
  - A row whose session is running a turn, or whose teardown is running,
    shows a busy mark.
  - While the page waits for its first list, and again while the server
    loads its saved sessions at startup, whichever list is showing ends
    with a muted **loading sessions…** row: three breathing dots, below
    the rows already loaded, until the server says the list is complete.

  The **Sessions** list is a tree. A session forked from, spawned under,
  or bootstrapped as a bot under another is indented one level under its
  parent, as the terminal's sidebar draws it. A **subagent**'s, a
  **bot**'s, or an **automated** session's row (one a Lua script's
  `POST /run` created from inside another session) carries a second line
  under its title: `subagent`, `bot`, or `automated`, in that kind's
  colour — the terminal's own in dark mode (lilac, rose, and yellow),
  deepened in light mode to a violet, a rose, and a gold that read on the
  pale page. The viewed session's kind is named the
  same way above the composer: `[subagent]` / `[bot]` / `[automated]`, at
  the right edge, idle or busy. The **Library** list stays flat.
- **Session loading** — clicking a session row, or picking one from the
  **Archive** picker, raises a full-page **Loading session…** overlay at
  once: a card with three breathing dots, over everything. It covers the
  whole page, so a second click lands on nothing until it clears. It
  clears when that session's transcript
  arrives: in a few milliseconds for a session already in memory, longer
  for one read from disk. If no answer comes within thirty seconds the
  overlay clears and a toast names the timeout. The page stays on the
  session it was on.
- **Archive** — the sidebar's **Archive** button opens a picker over every
  stored session, loaded or archived, as a tree. A forked session is
  indented under its parent, and a filter that matches a child keeps its
  parent listed above it. Each row shows its title over a smaller, muted
  `date · project` line, in the browser's local time. An archived row is
  dimmed. The list is capped at 50 rows, taken as whole trees in rank
  order. Choosing a row activates it; an archived session is loaded from
  disk and leaves the archive. The sidebar lists loaded sessions only, so
  the Archive picker is the way to reach an archived one. A square **`+`**
  button sits to the right of the **Archive** button, on the same row.
- **New session** — the sidebar's **`+`** button, beside **Archive**, opens
  a modal with a Project select, a Lifecycle select (blank by default), and
  **Setup arguments** when the chosen lifecycle declares any; the menu's
  **New session** item opens the same modal. **Create session** makes the
  new session active and the page moves to it. On a phone, tapping the
  **`+`** closes the drawer behind the modal, and the **`+`** is shown at
  every time, with or without an active session. With no
  `[[project.entry]]` configured the modal says so.
- **Follows the active session** — when the active session changes
  anywhere (another web UI page, the TUI), every web UI page switches
  to it. An unsent draft and any pending images belong to the user, and
  are still there after the switch.
- **Unread marks** — a session that finishes a turn while the page is
  viewing another one is marked: its row turns gold, and so does the
  **Sessions** or **Library** tab whose list holds it. On a phone the `#`
  button turns gold and shows how many sessions are unread across both
  lists. Viewing the session clears its mark, by clicking its row or by
  the page following a switch made elsewhere. The mark is this browser's
  own record and survives a reload; a restart of jinn forgets every mark.
  A subagent's session is never marked.
- **Transcript** — a page of history, streamed live: markdown, thinking,
  tool calls and results, errors, and system messages all render as they
  arrive. The page opens on the **newest 200 entries or 1 MB** of the
  session, whichever comes first. Scrolling to the top loads the page
  before it. Three breathing dots sit at the top of the transcript while
  it loads, and the entry you were reading stays in place as the older
  ones land above it. Markdown covers footnotes, task lists, and tables.
  A bare `http(s)` address or an email in the prose becomes a link that
  opens in a new tab; `www.`, `ftp:`, and protocol-relative addresses stay
  text. Your own messages render as markdown too. An ordered list shows each
  item's number as it was written, so a list that skips or runs out of order
  reads exactly as its author wrote it. A web-search reply's
  sources are a collapsed `Sources (N)` line; open it for each source's
  linked title and address. Guidance the harness injects mid-turn — a
  rule interrupt, such as a watchdog stopping a repeated tool call — is
  a yellow-tinted block collapsed to `⚡ Rule fired: <rule> · <reason>`.
  Open it to read the guidance, shown without the `<system-interrupt>`
  wrapper the model sees. A model's thinking is a single collapsed
  `Thinking` line; click it to read the block. The text streams in while
  it is collapsed. A message that carries the clicks a canvas page collected
  shows them as a collapsed `canvas metrics · N events · <artifact>` line
  above your words, never as the `<canvas-metrics>` tags the model reads. A
  loaded skill's tool result is headed `skill ❖ <name>`; open it for the
  skill's body, with the `<skill>` wrapper taken off. Two floating buttons sit at the transcript's right
  edge, each shown while you are away from that end. An
  up-arrow-to-line button in the top-right corner jumps to the start. A
  down-arrow-to-line button in the bottom-right corner jumps to the end.
  At the end, the transcript follows a live stream on its own; scroll up
  and it holds still until you jump back. A running turn's text reaches
  the page in batches every 150 ms. Only a new entry moves the page; a
  growing entry leaves the reader in place.
  - A tool result that was truncated carries a **full output** disclosure
    under its text. Its full text is fetched from the server when the
    disclosure is opened — three breathing dots while it loads — and kept
    for the next open. The connect path carries the truncated text alone.
  - A tool result that carries a picture — a `read_image` result — shows it
    under its text once the result is opened; a closed result fetches
    nothing. Tap the picture to open it at full size in a lightbox over the
    page. `Esc`, a tap outside the picture, or its `✕` closes the lightbox.
- **Composer** — one row: the draft, a `+`, and the buttons, all on the
  same line. Sends a message, queues one while a turn is running, or
  cancels the running turn. The `+` opens a menu above the composer,
  flush with the screen's right edge: **File**, **Camera**, **Record**.
  *File* picks a file; *Camera* and *Record* open the capture overlay
  for a photo, a video, or a recording. A pasted file and an `https://`
  image URL in the text attach too. Each attachment shows as a chip
  above the draft with an `✕`, until the message sends. A sent image
  renders on its message; a sent clip renders as a player.
  `chat-input-tokens.md` has the overlay and the caps.
- **Model** — the title bar's model chip opens a two-row chooser:
  **OpenRouter Model Market** (below) or **Provider Model Picker**. The
  provider picker lists the available models, built by the TUI picker's
  own row builder: available models first alphabetically, with the
  current one promoted to the top. Each row is the model name over its
  provider name, with `· current` after the one in use and
  `· unavailable` after one whose provider has no API key. That row is
  disabled. The filter is the server-side fuzzy match. Choosing a row
  switches the session's model and closes the picker. **Refresh models**
  asks the registry to rediscover them; it is disabled and busy until the
  fresh rows arrive, and the list then updates in place with the typed
  filter intact. Alloys and multi-select are the TUI's.
- **OpenRouter Model Market** — the same catalog the TUI's `<leader>so`
  shows (see [models and providers](models-and-providers.md#the-openrouter-model-market)),
  as a table built for a phone. In portrait each model is two lines: the
  name with **PROJ** at the right, then a strip of IN/M, OUT/M, CACH/M,
  ECI, VALS in fixed columns, so every metric sits under the same header
  in every row; on a wide screen the same row is one line with every
  column beside the name. The header is the sort control: tap a column to
  sort by it (prices ascending, scores descending), tap it again to
  reverse; PROJ ascending is the default. **mix** toggles the pricing mix
  between the fixed `10M·98%·50k` and the session tree's measured usage;
  **⟳** refetches everything; a model it newly finds is in the model
  picker too, with no second refresh. The status line carries the catalog's age,
  the active mix, and the row count, and a **stale** note when a fetch
  fails (the rows stand). The filter is the server-side fuzzy match. Tap a
  row for its **detail page**: a **←** back button, a ⧉ link opening the
  model's openrouter.ai page in a new tab, a facts line (context window,
  free, pricing overrides), and its endpoints — the **Default
  (auto-route)** row first, then each provider's, with its own prices,
  latency, throughput and uptime. Tap an endpoint row to highlight it, then
  **Use this model** switches the session to the model and seeds the
  highlighted endpoint for new sessions (the Default row clears the seed). The session's
  current model is marked **· current** in the list, and its **Use this
  model** is disabled. The sort, direction and mix are remembered across
  opens in the browser; the filter is cleared on every open. `Esc` steps
  back from the detail page, then closes the market.
- **Title** — the session's title, cut with an ellipsis when it is longer
  than the bar has room for. Click the title to rename the session in
  place; the editor opens on the full title, `Enter` commits and `Esc`
  cancels.

## Status bar

The row under the title bar, shown while a session is active. It has
two buttons, and each opens something. Both are drawn in the accent
colour — the same colour as a link in the transcript — because on this
page clickable text is accent-coloured text.

- **The persona name (left)** — the session's current persona. Click it
  to open the persona picker, the same modal the menu's **Persona** item
  opens: the shortest way to switch persona is one click on the name and
  one click on a row.
- **The profile name** — right of the persona, after a `·`, the profile
  the session was last loaded from. Click it to open the profile picker.
  It appears once a profile has been loaded onto the session, and stays
  through a reload and through a hand change to any setting: it names
  what was loaded, not what the session still matches. A session that
  names no profile shows the bar with the persona alone. On a narrow
  screen the persona and the profile name share the width the context
  figure leaves, each cut with an ellipsis when it does not fit; the bar
  stays one row and the figure stays whole.
- **The context usage figure (right)** — `used%/max` when the model's
  context window is known, `used/???` when it is unknown. It is the
  terminal's own figure, so the two surfaces always agree. It follows
  every history change, pin, context toggle and model switch without a
  reload. Click it to open the [session dash](#session-dash).

The bar renders only while a session is active.

## Session dash

A card that drops down from the status bar's right edge, under the
context figure, with a scrim behind it. It is the session's own facts,
each computed by the function the terminal uses, so every figure matches
the TUI's. From top to bottom:

- **Session** — the model, its inputs (`text · image · video · audio`,
  the words spelled out, one per kind the model takes; `text` alone is a
  text-only model), context figure, tokens sent and received, cost,
  turns, working time, cache hit rate (when the provider reports one),
  and the directory, one per line. The directory is a button: click
  it to open the [change-directory modal](#change-directory). While the
  session tree holds more than one session, a **Tree** disclosure carries
  the whole tree's totals; its summary line is accent-coloured because it
  opens. The figures update live while the dash is open, and the directory
  follows a change made in the terminal too.
- **MCP servers** — the session's enabled servers with their live
  status, or **No MCP servers enabled**. The section's title is
  accent-coloured: clicking anywhere in the section closes the dash and
  opens the MCP picker.
- **Pinned** — the session's pinned entries, labeled as the TUI sidebar
  labels them, each with a trailing `❯` that says the row goes
  somewhere, or **No pinned entries**. Clicking one closes the dash
  and scrolls the transcript to that entry, loading older history until
  it is held. A jump that takes more than a moment covers the page with
  a **Navigating…** overlay (the same dots) that blocks the UI until the
  entry is reached. Its **Cancel** button closes the overlay and stops
  the load, leaving the transcript where it was. A jump that lands at
  once skips the overlay.
- **Tasks** — every phase with its tasks beneath it, the active phase
  accented and completed tasks struck through, or **No tasks yet**.

`Esc` or a click outside the card closes it; switching sessions closes
it too.

## Change directory

A modal for changing the session's working directory from the page — the
web UI's equivalent of the TUI's `<leader>cd` popup. Open it by clicking
the **directory** row in the [session dash](#session-dash); the dash
closes and the modal takes its place.

The field starts with the session's current directory, `~`-shortened and
fully selected, so typing replaces it. Accept `~` and paths relative to
the session's cwd; a line under the field is the verdict, resolved by the
server through the same resolver the TUI popup uses, each time the text
pauses for a moment: green with the resolved path for an existing
directory, red **not a directory: …** for a missing path or a file, and a
muted hint while the field is empty. The verdict is asked 100 ms after
the last keystroke, so a burst of typing costs one check.

**Accept** is enabled only while the verdict is green and current — an
edit disables it at once and the next green re-enables it. Clicking it
changes the cwd and closes the modal. **Cancel**, `Esc`, or a click
outside the card closes the modal without changing anything. There is no
ghost completion. Switching sessions closes an open modal too.

## Entry menu

Every transcript entry has a `⋮` at its bottom-right, always visible at
every width, so it works on a phone. It opens the popup with the things
you can do to that one entry. `Esc`, a click outside, or picking an item
closes it. The last entry's popup opens upward, clear of the composer.

- **Copy message** — puts that entry's text on the clipboard, the same
    text the TUI's `y` copies: a message as you wrote it or the model sent
    it, markdown marks included; a tool call's raw arguments; a tool
    result's output without the tool's name in front, in full when it was
    truncated. A toast confirms the copy; it works over an http LAN too,
    like **copy session id**.
- **Pin / Unpin** — pins the entry at its relative position, the same
  pin the TUI's `p` sets, and the entry shows a 📌 on its left edge.
  Pinned, the item reads **Unpin**. A pin takes the whole tool loop:
    pinning a tool call or result pins its loop, and each member shows the
    mark. Pins made in the TUI appear on the web UI at once. Top and bottom
    positioning live in the TUI's Pins sidebar.
  - **Exclude from context / Include in context** — flips the entry between
    forced-exclude and forced-include, the same override the TUI's `x` sets,
    and takes the whole tool loop like a pin does. The item names the action
    it will take: an entry in context reads **Exclude from context**, one
    out of it reads **Include in context**. An excluded entry is drawn
    dimmed. Excludes made in the TUI appear on the web UI at once. The item
    is absent on a pinned entry, since a pin overrides exclusion. Returning
    an entry to the default is the TUI's `r`.
  - **Fork** — forks the session at that entry into a new session holding
    the history up to and including it, the same fork the TUI's `f` makes;
    the new session is linked as the source's child and every page moves
    onto it. A "Loading session…" overlay covers the page while it is
    created. Offered while a turn is running too, like the TUI's `f`.

The `⋮` on a **session row** in the sidebar is a different menu: see
**Sessions | Library** under [What it does](#what-it-does).

## Menu

The `☰` at the title bar's left opens a full-height panel over a dimmed
page. It holds **New session**, **Applets**, **Sessions**, the **Light |
Dark | System** color mode group, and **Notifications** at every time,
and **Archive session**, **teardown + archive**, **Reset context**, **Copy
session id**, **Skills**, **Persona**, **Session profile**, **Tools**,
**MCP servers**, and **Full screen transcript** while a session is
active. On a window shorter
than its rows the panel scrolls to the rest.
**Sessions** opens the session list — on a phone the drawer; at
wider widths the sidebar is already in place. **Applets** lists the
instance's saved-app catalog. **Archive session** archives the session in
view; a session running a turn is refused with a toast. **teardown +
archive** runs the session in view's teardown lifecycle, then archives it
— the terminal's `x`, and the same item a row's `⋮` carries; a session
with nothing to tear down is archived at once, and a session running a
turn is refused with the same toast. **Reset context**
force-excludes every non-pinned entry of the session in view — the
terminal's `R` — and refuses a running turn the same way. **Copy session
id** puts the session in view's id on the clipboard — the terminal's `y`
— and confirms it with a toast. Each of the four pickers, and **Session
profile**, opens its picker. **Full screen transcript** removes every other control — the
sidebar, the title bar, the status bar, the composer, the jump buttons —
so the transcript fills the screen; it is for reading a long reply on a
phone turned to landscape. The only thing left on screen is a **✕** at
the transcript's top-right corner, and tapping it or pressing `Esc`
brings the rest back. A session switch from elsewhere — the TUI, a
notification tap — stays in full screen and shows the new session. Full screen lasts for
the page: a reloaded page starts with every control in place. What
**Notifications** does is under **Notifications** below. A scrim click,
`Esc`, or picking an item closes it.

**Archiving the session in view moves every page**, the way the TUI
moves when its own session is archived. The page switches to another
session, and when the archived one was the last, jinn creates a fresh
session and the page lands on it. It applies to **Archive session** here
and to **archive** in a row's `⋮` alike; archiving some other session
with a row's `⋮` leaves the page where it is. **teardown + archive** —
from here or from a row's `⋮` — and the two tree items in a row's `⋮`
do the same once their teardown has run.

## Notifications

A turn that ends while no page of this jinn is visible raises a banner
titled **jinn** with the body **Turn finished: <session title>**. It
carries no message content. Tapping it opens or focuses the page on that
session, and activates it. The terminal switches too. Subagents, bots, and
scripted `/run` sessions never notify; a fork of any of them does, like
any session you opened yourself.

The menu's **Notifications** item is the only place permission is asked
for, and browsers require a click for the prompt, so it waits for one.
Its label names the state:

- **Enable notifications** — the page can ask; clicking it prompts.
- **Notifications: on** — granted, and this browser is subscribed.
- **Notifications: blocked by the browser** — refused; the browser's own
  site settings are the only way back.
- **Notifications: unavailable on http** — the page was opened over
  plain `http://` on an address other than `127.0.0.1` or `localhost`.
  Browsers allow notifications only on a secure page. The rest of the
  page is unaffected and the gold unread row still marks a finished
  turn. Reaching the banner means `https` — a reverse proxy, a tunnel,
  or a VPN that terminates TLS — or loopback. A bind only chooses the
  interface the port answers on; it does not make the page secure. A
  self-signed certificate counts once the device has been made to trust
  it.
- **Notifications: unavailable on this server** — jinn could not write
  to its data directory, so the page sends no notifications.
- **Notifications: install the app to enable** — iOS, in a Safari tab:
  only a Home Screen web app can receive a push there (iOS 16.4+).

Notifications go to the address you opened jinn at, on each device.
Each device, and each address, is signed up on its own: turning
notifications on at `http://192.168.1.10:8388/` from a phone and at an
HTTPS tunnel address from a laptop is two sign-ups, and each device is
notified at the address it signed up on. Open jinn at the address you
want the banner to take you to.

Which devices are signed up is kept in `webui-push.toml` in jinn's data
directory. Deleting that file signs out every device; each one asks to
sign up again the next time it loads jinn.

Whether the banner arrives when jinn's page is closed or in the
background depends on the OS and browser:

- **Android** — the OS wakes the browser for a push even when the app is
  swiped away or the browser is closed. A force-stopped browser, or one
  under battery optimization, stays asleep.
- **iOS** — only an installed Home Screen web app (iOS 16.4+). A
  suspended app or a Safari tab sits outside the push; the gold unread
  row marks the turn either way.
- **Desktop (Linux, macOS, Windows)** — only while the browser is still
  running, in the background if need be. A fully quit browser receives
  nothing until it is opened again, and the push expires if its hour
  passes first. Safari on macOS is the exception: it receives while
  closed.

The gold unread mark on the session row survives every case. It waits
for the next time the page connects; only the timely banner is at
stake.

## Pickers

Every picker modal here covers the full viewport with a backdrop and a
card: a filter input on top, a scrollable list below. `Esc` or a
backdrop click closes it. The filter is the terminal's own, run on the
server. Its whitespace-separated terms are each matched, so `gpt 4`
finds `gpt-4`. The closest match ranks first, and the matched runs are
highlighted as you type (debounced). A modal whose rows are still on
their way shows a loading state instead of opening empty, so it never
says **No projects are configured** while the answer is still coming.

- **Applets** — the menu's **Applets** item (at every time) opens the
  saved applets, newest first, each a new-tab link to
  `http://<bind>/applets/<id>/` while the applets server is serving and a
  disabled line while it is offline. A status line above the list names
  the serving bind (`serving http://<bind>`) or reads `<server offline>`.
  A filter bar narrows the list by title as you type, with the matches
  highlighted. An empty catalog says **No applets saved yet**. Opening
  the modal wakes the applets server; its rows refresh by themselves
  when the server's serving phase changes or an applet is saved.
- **Color mode** — the menu's **Light | Dark | System** group, a single
  pill with a hairline between the three: the chosen mode is filled with an
  accent underline under it. The choice
  is saved (`state.toml`) and survives a reload and a restart. **System**
  follows the browser. It is applied before the transcript's first paint.
- **Notices** — every refusal and failure the server reports is a toast at
  the bottom right: a busy archive, a refused image, an unknown skill. It
  dismisses itself after a few seconds, and a tap dismisses it at once.
  The toast is the one surface for them.
- **Phone layout** — below 768px the sidebar becomes an off-canvas drawer
  opened by the small `#` button left of the `☰` in the title bar, or by
  the menu's **Sessions** item. A scrim tap, `Esc`, or picking a row
  closes it. At wider widths the sidebar is a fixed column and the `#`
  button goes away.
  - Pulling down from the top of the page leaves it as it is. Everything
    arrives live over the socket, and a mid-session reload discards an
    unsent draft. For a clean page, reload by hand, or in an installed
    app close and reopen it.
- **Skills** — the menu's **Skills** item (only while a session is
  active) opens the session's discovered skills: a `●` / `○` enabled
  mark, the name and description, a `project` badge on a project-scoped
  skill, and a `+` on each row. A filter bar narrows the list as you
  type, with the matches highlighted. The modal refreshes itself when a
  skill scan lands.
  - Clicking a row toggles that skill **at once** for the session. A
    loaded skill's row stays as it is.
  - `+` loads the skill's body into context as a pinned tool result,
    enabling the skill first if it was off. A skill already in context
    has its `+` disabled. In the transcript the result is headed
    `skill ❖ <name>`; open it to read the body, with the `<skill>` wrapper
    the model sees taken off.
- **Persona** — the menu's **Persona** item, or the persona name in the
  [status bar](#status-bar) under the title bar, opens the personas, in
  their own name-sorted order: a `●` on the session's current persona and
  a `○` on the rest, the name and description. The current persona's row
  is highlighted.
  - Clicking a row switches the session's persona and **closes the
    modal**. Tools and MCP servers stay open.
  - If the chosen persona carries no `<compaction>` handoff block, an
    error entry is pushed into the transcript — the same warning the
    TUI shows. It appears without a reload.
- **Session profile** — the menu's **Session profile** item (only while
  a session is active), or the profile name in the
  [status bar](#status-bar), opens the profiles saved in `jinn.toml`: a
  `●` on the profile the session was last loaded from and a `○` on the
  rest, the name, and a square `×` at the row's end. The rows are laid
  out as the Skills picker's are, with `×` where that picker has `+`. A
  square `+` sits to the right of the filter box. The two surfaces share
  the one list: a profile saved from the TUI's `<leader>sP` picker is
  listed here, and one saved here is listed there.
  - Clicking a row loads the profile onto the session and **closes the
    modal** — the same load as the TUI's `<enter>`, model, persona,
    system template, tools, skills and MCP servers alike.
  - `×` deletes that profile from `jinn.toml` at once, with no
    confirmation, and the modal **stays open** on the profiles that
    remain. A profile the session names stays named.
  - The `+` beside the filter box saves this session as a profile: it
    opens a small prompt over the picker with a name field, **Cancel**
    and **Save**. `Enter` saves. It saves the session's
    current settings under that name; a profile of the same name is
    replaced. **Save** is disabled while the name is blank. A session
    with no model is refused with the reason in the prompt, which stays
    open. A save that stands closes the prompt and the picker.
- **Tools** — the menu's **Tools** item opens one row per tool the
  session's registry offers, sorted case-insensitively by name: a `✓`
  (enabled) or `✗` (disabled) mark, the tool name, and the
  description's first sentence. Disabled rows are muted.
  - Clicking a row **writes the change at once**: the session's tool
    filter becomes a deny list over the disabled rows. The mark flips
    immediately and the modal **stays open**.
  - Dismissing the modal (`Esc` or a backdrop click) only closes it.
    A mis-click is undone by clicking the row again.
- **MCP servers** — the menu's **MCP servers** item opens one row per
  `[mcp.<name>]` entry in `jinn.toml`, sorted case-insensitively by
  name: a `●` (enabled) or `○` (disabled) mark, the server name, its
  launch summary (command + args), and a status badge reading `off`,
  `starting`, `running`, or `dead`. A disabled server reads `off` no
  matter what its connection last reported.
  - Clicking a row enables or disables that server for the session **at
    once**, the same toggle as the TUI's MCP picker, and the modal
    **stays open**.
  - The badge updates live on its own: an enabled server's badge moves
    to `running` by itself.
  - This is the simple toggle list. The TUI's inspector carries each
    server's stderr/log pane and tool list.

This is the one place the web UI's behavior is described. The other
references name a web control and point back here; the web UI's settings
— its `[webui]` bind, its theme persistence, its image limits — stay with
the other settings in `configuration.md`, `extending-jinn.md`, and
`chat-input-tokens.md`.

## Keys and buttons

The web UI's keys and buttons are these:

| Key                                         | Does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| --- | --- |
| `Enter` in the composer                     | Inserts a newline.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `Ctrl+Enter` in the composer                | Sends the message; queues it while a turn is running.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `Shift+Enter` in the composer               | Sends the message; queues it while a turn is running.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `Tab` with the `#` prompt popup open        | Inserts the highlighted template as a bare `#name`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `↑` / `↓` with the `#` prompt popup open    | Moves the highlight; the best match starts highlighted, at the bottom.                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `Enter` in a picker's filter                | Does nothing; a row is chosen by click.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `Esc`                                       | Closes the top overlay, one at a time: the `#` prompt popup, the title editor, an entry's `⋮` popup, a session row's `⋮` popup, the session dash, any picker modal (Skills, Persona, Tools, MCP servers, Applets, the model chooser, the model picker, the model market, the Archive picker), the New session modal, the Change directory modal, the `☰` menu, the phone drawer, or full-screen transcript mode — so with an entry's `⋮` popup open in full screen, the first `Esc` closes the popup and the second leaves full screen.   |
| `Esc` on the **Loading session…** overlay   | Does nothing. That overlay ends only when the load ends.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `Esc` on the **Navigating…** overlay        | Does nothing. Its **Cancel** button is the one way out.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

The composer's buttons follow the session's phase:

- **Idle** — **Send** only.
- **Working** — **Q** and **Cancel**, both filled buttons (accent and
  red). The draft's placeholder reads **Queue a message for after this
  turn…**. `Q` queues the draft behind the running turn, and any number
  of messages can wait there. A count beside the `Q` shows how many are
  queued; a queued message joins the transcript when its turn runs.

`Ctrl+Enter` and `Shift+Enter` follow the same rule: idle they send,
working they queue. `Enter` inserts a newline; on a phone the **Send**
button sends. An empty draft with no attachment does nothing either way;
an image or a clip with no text sends. An attachment over its cap — 5 MB
an image, 50 MB a video, 20 MB a recording — is refused in a toast, and
the draft and every chip stay.

A sent message appears at once. When a `user_prompt_submit` hook is
configured (`hooks.md`), it decides on the message in that moment: one
that loads or rewrites sends on as amended, and one that stops the send
removes the message and names the reason in a toast.

**Prompt templates.** Typing `#` at a word boundary in the draft — the
start, or right after a space or newline — opens a popup above the
composer listing the session's templates as `name - description`, at most
20 rows, narrowing as you type. `Tab` inserts the bare `#name`, which
expands at send exactly as the TUI's does; a tap picks a row on a phone.
Moving the caret out of the token closes it. The list is the session's
own, delivered with the snapshot and refreshed when a rescan finishes,
and filtered in the browser. Each keystroke stays local.

**Cancel** stops the running turn. Queued work is dumped into the TUI's
input box as an editable draft.

## Reconnecting

If the connection drops, a `disconnected, reconnecting…` overlay with a
row of breathing dots covers the page and it retries on its own; the
overlay clears when it is back. An unsent draft survives the reconnect.
A restarted jinn is a normal event: the page comes back on the newest
page of the transcript, and the rest loads on scroll.

The retry delay grows on every unanswered connect (250 ms doubling to 8 s)
and resets only once a connect has been answered, so a stalling server is
left alone. A reconnect that missed nothing is answered at once, and a
brief drop on an idle page clears in a moment. It keeps retrying for as
long as the page is open.

If the page reconnects to a jinn that was **updated** while it was open —
a tab left in the background across a restart, or an installed app
resumed after one — it reloads itself once to pick up the new bundle.
That reload lands on the hashed address of the new bundle, and the draft
does not survive it. An ordinary reconnect (same jinn) keeps the draft.

**On a slow link** the page still works. A request unanswered for two
seconds shows a **Loading. Slow link** banner under the status bar; it
clears when the answer lands. The sidebar and the model label fill in
while the transcript is still on its way, and a session switch clears
the transcript and shows **Loading transcript…** until the new session's
arrives.

## TUI-only features

Each feature below lives on the TUI. When a user asks for one on the web
UI, say it is TUI-only and name the surface that has it.

- **Renaming, deleting, or opening an applet in kiosk mode.** The TUI's
  applet picker has them: `<c-r>`, `<c-d>`, `<c-enter>`. The web's
  applets picker opens each one in a new tab.
- **Returning an entry to its default context state, isolate, and the
  per-entry audit popup.** The TUI's `r` reset, isolate, and audit keys
  do them, and its pin keys set top or bottom position. The web's entry
  `⋮` carries a two-way **Exclude from context / Include in context**
  toggle and **Pin** at the relative position. The web's entry `⋮`
  carries **Copy message** too, for the TUI's `y`.
- **Steer mode.** The TUI's `<s-enter>` steers a running turn. On the
  web a send while working queues; to steer, cancel and send.
- **Routing a session through an OpenRouter endpoint.** The TUI's endpoint
  picker and the model market's detail page set a route for this session
  (`<enter>`) or seed it for new sessions too (`<c-enter>`). The web's
  **Use this model** on an endpoint row switches the session and seeds the
  endpoint together.
- **The `@path` and `/command` input tokens.** The TUI's chat input expands
  them. The web composer sends that text verbatim and attaches a file
  through the `+` button. The `#prompt` token works on both — see
  **Prompt templates** above.
- **The `/export` slash command.** The TUI's chat input runs it. The web
  composer sends `/export` to the model as text; to export from the web,
  ask the agent to run `jinn remote export --session <id>` in bash — see
  `sessions-and-subagents.md` for both script-side doors.
- **Model alloys and the reasoning-effort picker.** The TUI's model picker
  carries them. The web's model market seeds an endpoint: **Use this model**
  switches the session to the model and seeds the highlighted endpoint, and
  the Default row clears the seed.
- **Creating, configuring, saving, and re-running a bot.** The TUI's
  `b`, `B`, `P`, the saved-bots picker, and `G` do them ([bots.md](bots.md)).
  The web shows a bot's row and transcript and resets its context with
  **Reset context** like any other session.

## How it works

The page holds all view state and talks to the server over a single
WebSocket using two message sets: one for commands the page sends, one
for facts the server sends back. The server sends data and only data: it
renders in the browser, and the page's view state stays in the browser.
That is what keeps the two in step.

On every (re)connect the page sends the newest entry id it holds and the
revision it saw. The server continues from there when it safely can: the
entries are still in the session, the revision still matches, and what
was missed fits one page. Otherwise it resends the newest page. A restart
or a long absence lands on a whole transcript, with every gap filled and
the history bounded to one page.
Image bytes and a tool result's untruncated output stay off the socket.
The page fetches an image from its attachment route and a full output
from its own route, on demand.
