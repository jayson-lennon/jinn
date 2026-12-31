# Chat Input Tokens

While typing a message (input mode: `i` from normal mode), three token kinds
do something special. Each opens an autocomplete popup anchored to the token
you're typing: `<tab>` confirms the highlighted suggestion, arrows move the
selection, typing narrows it.

## `#name`: prompt templates

`#` + a name expands to the full body of a **prompt template** at send time.
Templates are markdown files (with TOML frontmatter) loaded from
`~/.config/jinn/prompts/` and the project's `.agents/prompts/` directories;
when a name exists in both, the most-local file wins.

- A `#review` template might expand into your standard code-review instructions.
- Browse the available templates in the popup as you type after `#`.
- **Added a file? Refresh with `gcr` in normal mode**; it re-scans every
  project resource (prompt templates included), and the new template is
  picked up at next use.
- **Expansion runs in a first pass** before the message dispatches; `@path`
  attachment resolution is the second pass. By send time the `#token` has
  been replaced entirely, so the model reads the template body.

## `@path`: file attachments

`@` + a path attaches an **image, video, or audio file** to the message.
The popup lists matching files (directories with trailing slashes) as you
type.

- Paths resolve against the session cwd (`~`-style home paths work). The file
  must exist and be a readable image, or a video or audio file whose
  container jinn recognizes (WebM, MP4/M4A, Ogg, WAV, FLAC, MP3).
- **Attached images render green. Failed resolutions render red** (the file
  is missing or unreadable as an image), and the token stays literal text.
  The message still sends. A clip over its cap is an error naming the
  file, its size, and the cap, and the message does not send.
- The active model must support the kind: image input for an image, video
  input for a video, audio input for a recording. On a model without it,
  jinn blocks the attachment with an error entry naming the model and the
  fix.
- The flow is one-way: from your message to the model.
- **Display**: in graphics-capable terminals (kitty, ghostty, ...) the
  image also renders in the chat log below the message; `read_image`
  results render in place of their text summary. Without graphics
  support, images stay one-line text placeholders. Opt into block-glyph
  rendering on any terminal with `[graphics] protocol = "halfblocks"`
  in jinn.toml — it applies live and needs no detection. A video or audio
  attachment shows one placeholder line — `(video) 0:12 · 4.1 MB` /
  `(audio) 1:30 · 1.2 MB` — in the message's colour; the terminal does not
  play clips.

## The web UI's composer: images and clips

The web UI attaches images and clips three ways. Each lands as a chip
above the draft and goes with the message when it sends.

- **Paste** an image, a video, or an audio file anywhere on the page.
- **The `+`** opens a menu above the composer, flush with the screen's
  right edge. Three rows:
  - **File** opens the file picker. It takes images, video, and audio,
    several at once.
  - **Camera** opens the capture overlay on Photo.
  - **Record** opens the capture overlay on Audio.
  `Esc` or a tap elsewhere closes the menu.
- **A URL in the text**: an `https://` link ending in
  `.png .jpg .jpeg .gif .webp` attaches at send. The link stays in the
  message.

### The capture overlay

Full screen, three tabs.

- **Photo** — the camera, and *Take photo*.
- **Video** — the camera, and *Record* / *Stop*.
- **Audio** — a recording indicator, and *Record* / *Stop*.

The camera opens on the back one where the phone has it. `⇄` over the
preview switches cameras; the choice holds across tabs. The switch shows
when the phone has a second camera.

While Video or Audio records, the elapsed time and the bytes so far sit
under the frame — `00:12 (1,234 KiB)` — above a bar that fills toward the
cap. At the cap the recording stops. A photo or a finished recording
lands as a chip: a video's chip carries a thumbnail, an audio chip its
playing time. `Esc`, a tap on the scrim, or *Cancel* closes the overlay
and attaches nothing.

### Caps

| | Cap |
| --- | --- |
| Image | 5 MB |
| Video | 50 MB |
| Audio | 20 MB |

The browser checks at stop, the server again at upload. A clip over its
cap is refused in a sentence naming its size and the cap. A clip's bytes
cross over HTTP when you attach it; the send names it by id.
`doc/media-limits.md` lists the caps beside each provider's own.

### Sending

The model needs the input for the attachment's kind: image input for an
image, video input for a video, audio input for a recording. The
status bar shows the model's input modalities as glyphs after its name —
`<tiva>` takes all four, `<t>` text alone. On a model without the kind,
the send lands as an error entry naming the model and the session goes
back to idle. An image or a clip with no text sends.

A sent image renders on its message. A sent clip renders as a player —
`<video controls>` or `<audio controls>`.

Where the modalities come from: the provider's listing. OpenRouter
publishes what each model takes, so a new multimodal model works once it
is in the picker. A model no listing describes — a local server — takes
`input_modalities` under `[[providers.<name>.model_info]]` in
`providers.toml`, and the web UI honours it before the first refresh.
`models-and-providers.md` has the table.

The `#` token works in the web composer: a `#` at a word boundary opens
the popup above the draft, `Tab` inserts the bare `#name`, and a tap
picks on a phone. The `@path` and `/command` tokens are the TUI's; the web
composer sends that text verbatim and attaches through the `+`.
`Ctrl+Enter` and `Shift+Enter` send when idle and queue while a turn runs;
`Enter` inserts a newline. The keys: `webui.md` →
[Keys and buttons](webui.md#keys-and-buttons).

## `/command`: command popup

`/` opens the command popup only as the buffer's very first character; same
confirm/filter keys. At any other position in the text the slash is literal.
All three trigger characters share the confirm key (`<tab>`) and list
navigation.

## Newlines and submission

| Key | Action |
| --- | --- |
| `<enter>` | Send the message |
| `<s-enter>`, `<c-enter>` | Insert a newline (multi-line input) |
| `<c-e>` | Open the buffer in `$EDITOR` for long-form composition |

## Steer an in-flight turn

Input mode has two behaviors, toggled with `<M-q>`:

- **Steer** (the default): a message typed while the agent is working enters
  the steering buffer, which is flushed as one concatenated message between
  tool calls (reaching the model mid-turn) and lands in history as a
  normal user message. This is the only way to steer a live subagent: the
  end of a subagent turn disconnects it from the parent, so a queued
  message arrives after the subagent is gone. Correct the agent mid-turn
  and let the turn keep running. On an idle session, a Steer-mode
  submission behaves like a normal turn.
