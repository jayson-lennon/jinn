//! The HTML export format.
//!
//! Produces one self-contained file: inline CSS, no script, no external
//! font, and every image inlined as a `data:` URI. The file opens correctly
//! from disk with no network and no sibling assets, which is the whole point
//! of an export — it has to survive being emailed.
//!
//! Dark is the default palette; a `prefers-color-scheme: light` block
//! overrides it, so the document reads correctly in either. There is no
//! toggle control and no JavaScript, deliberately.
//!
//! Prose (user, assistant, actor, system, error, compaction summaries) is
//! rendered from markdown via `pulldown-cmark`, footnotes included. Tool
//! arguments, tool results, and reasoning are *not* markdown — they are JSON,
//! tool output, and model scratchwork — so they go into `<pre><code>`,
//! HTML-escaped. Every string reaching the output is either escaped or emitted
//! by the markdown renderer, never interpolated into markup by hand.
//!
//! Two rules hold because everything in a session is model or provider output.
//! A link becomes an address only when its scheme is one a reader can be sent
//! to, in prose and in a Sources list alike; any other link keeps its text and
//! loses its tags. And a Sources entry is rendered from its citations as a
//! bulleted list of links, never from its flattened text, which carries titles
//! and no addresses.
//!
//! A turn reads as my turn, your turn. Each user message's intermediate work —
//! reasoning, tool calls, tool results, the model's narration between them —
//! folds into one disclosure, so a reader scrolls user, reply, user, reply, and
//! opens a turn to see how the reply was reached. Each step inside keeps its own
//! disclosure, so a long tool result stays collapsed until it is wanted. The
//! reply is the turn's last assistant message; an error or a Sources list is
//! the turn's outcome and stays visible.
//!
//! Terminal affordances are not reproduced. There is no gutter, no pin
//! glyph, no "press h to show" hint, and no `---(N lines hidden above)---`
//! marker: the tail-fold a terminal needs has no meaning in a scrolling
//! document, where the body is already a click away.

use pulldown_cmark::{Event, Options, Parser, Tag};

use crate::document::ExportCitation;
use crate::document::ExportDocument;
use crate::document::ExportEntry;
use crate::document::ExportMedia;
use crate::document::ExportToolStatus;
use crate::document::is_safe_link;
use crate::format::ExportFormat;
use jinn_core_types::attachment::AttachmentKind;

/// Escapes text for interpolation into HTML character data or an attribute
/// value.
fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// The dark palette, as CSS custom properties.
const DARK_PALETTE: &str = "\
  --bg: #16181d;
  --fg: #d7dae0;
  --muted: #8b919e;
  --rule: #2b2f38;
  --user: #7fb3ff;
  --assistant: #6fd6a8;
  --actor: #e2c76b;
  --system: #8b919e;
  --error: #f08a8a;
  --thinking: #c9a6f0;
  --tool: #7fd4d6;
  --failure: #ffb000;
  --user-chip: #2f6fc0;
  --user-chip-text: #ffffff;
  --assistant-chip: #7fc49a;
  --assistant-chip-text: #111111;
  --surface: #1d2027;
";

/// The light palette, as CSS custom properties.
const LIGHT_PALETTE: &str = "\
  --bg: #ffffff;
  --fg: #1c1f24;
  --muted: #5f6672;
  --rule: #dfe3e8;
  --user: #1a5fb4;
  --assistant: #1a7f4b;
  --actor: #8a6d00;
  --system: #5f6672;
  --error: #b3261e;
  --thinking: #7b3fbf;
  --tool: #0f6f73;
  --failure: #b45309;
  --user-chip: #9ec5fe;
  --user-chip-text: #111111;
  --assistant-chip: #c9e5d2;
  --assistant-chip-text: #111111;
  --surface: #f4f6f8;
";

/// The stylesheet with `{dark}`, `{light}`, and `{light_indented}` standing
/// where the two palettes go.
const STYLESHEET_TEMPLATE: &str = "\
:root {
{dark}}
@media (prefers-color-scheme: light) {
  :root {
{light_indented}
  }
}
/* Theme and greyscale switches, with no script: hidden radios and a hidden
   checkbox hold the state and the page reads them with sibling selectors.
   The file stays inert, so it still survives being mailed.
   System is the default and applies no override, so the OS setting decides.
   Light and dark each re-declare their palette on the main element, and being
   later and more specific than the media query those rules win on the cascade
   alone. Both are needed: on a light OS the query has already switched the
   root to light, so an unchecked light radio does not by itself mean dark. */
.theme-toggle, .greyscale-toggle { position: absolute; opacity: 0; pointer-events: none; }
.switch {
  display: inline-block; margin: 0 .35rem 1rem 0; padding: .25rem .7rem;
  font-size: .78rem; color: var(--fg); background: var(--surface);
  border: 1px solid var(--rule); border-radius: 999px; cursor: pointer;
  user-select: none;
}
#theme-light:checked ~ .switch[for=theme-light],
#theme-dark:checked ~ .switch[for=theme-dark],
#theme-system:checked ~ .switch[for=theme-system],
.greyscale-toggle:checked ~ .switch[for=greyscale] { font-weight: 700; text-decoration: underline; }
#theme-light:checked ~ main {
{light}}
#theme-dark:checked ~ main {
{dark}}
.greyscale-toggle:checked ~ main { filter: grayscale(1); }
";

/// The inlined stylesheet: dark by default, light by the OS setting, and
/// both overridable by the theme switch.
///
/// Each palette is spliced in from one constant, so the default, the media
/// query, and the switch's override cannot drift apart.
#[must_use]
fn stylesheet() -> String {
    let mut css = STYLESHEET_TEMPLATE
        .replace(
            "{light_indented}",
            LIGHT_PALETTE.replace("\n  ", "\n    ").trim_end(),
        )
        .replace("{dark}", DARK_PALETTE)
        .replace("{light}", LIGHT_PALETTE);
    css.push_str(BASE_STYLES);
    css
}

/// The rules that do not depend on the theme: layout, type, entries, and
/// the disclosures. Appended after the palette and the switches.
const BASE_STYLES: &str = "\
* { box-sizing: border-box; }
body {
  margin: 0 auto;
  padding: 1.5rem 1.25rem 3rem;
  max-width: 56rem;
  background: var(--bg);
  color: var(--fg);
  font: 16px/1.65 -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif;
}
/* The sheet the reader reads. It is painted from its own variables, so the
   theme switch restyles it while the margin around it follows the OS. */
main {
  padding: 1.5rem 1.25rem 4rem;
  background: var(--bg);
  color: var(--fg);
  border-radius: 8px;
}
h1 { font-size: 1.5rem; margin: 0 0 .25rem; }
h2 { font-size: 1.15rem; margin: 2rem 0 .5rem; }
code, pre { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }
pre {
  background: var(--surface);
  border: 1px solid var(--rule);
  border-radius: 6px;
  padding: .7rem .85rem;
  overflow-x: auto;
  white-space: pre-wrap;
  word-break: break-word;
  font-size: .85rem;
}
a { color: var(--user); }
hr { border: 0; border-top: 1px solid var(--rule); margin: 2rem 0; }
.meta { color: var(--muted); font-size: .85rem; margin: .5rem 0 0; }
.meta div { display: flex; align-items: baseline; }
.meta dt { flex: 0 0 9.5rem; margin: 0; }
.meta dt::after { content: ':'; }
.meta dd { flex: 1 1 auto; margin: 0; overflow-wrap: anywhere; }
.entry { margin: 1.1rem 0; }
.entry-user { border-left: 3px solid var(--user); padding-left: .8rem; }
.entry-assistant { border-left: 3px solid var(--assistant); padding-left: .8rem; }
.entry-actor { border-left: 3px solid var(--actor); padding-left: .8rem; }
.entry-system, .entry-error { color: var(--muted); border-left: 3px solid var(--rule); padding-left: .8rem; }
.entry-error { color: var(--error); border-left-color: var(--error); }
.entry-tool_call, .entry-tool_result { border-left: 3px solid var(--rule); padding-left: .8rem; }
.entry-tool_call > details > summary, .entry-tool_result > details > summary { color: var(--fg); }
.entry-tool_result.outcome-failure { border-left-color: var(--failure); }
.entry-tool_result.outcome-failure > details > summary { color: var(--failure); font-weight: 700; }
.entry-tool_result.outcome-pending { border-left-color: var(--muted); }
.entry-tool_result.outcome-pending > details > summary { color: var(--muted); }
.state { display: inline-block; width: 1.2rem; font-weight: 700; text-align: center; }
.entry-thinking { border-left: 3px solid var(--thinking); padding-left: .8rem; }
.entry-thinking > details > summary { color: var(--thinking); }
.entry-compaction, .entry-annotation { border-left: 3px solid var(--actor); padding-left: .8rem; }
.entry-turn { border-left: 3px solid var(--tool); padding-left: .8rem; margin: 1.1rem 0; }
.entry-turn > summary { font-weight: 600; }
.entry-turn > .entry { margin: .6rem 0; }
.role {
  display: inline-block; margin: 0 0 .2rem; padding: .08rem .5rem; border-radius: 4px;
  font-size: .68rem; font-weight: 700; text-transform: uppercase; letter-spacing: .08em;
  color: var(--fg); background: var(--surface);
}
.entry-user > .role { background: var(--user-chip); color: var(--user-chip-text); }
.entry-assistant > .role { background: var(--assistant-chip); color: var(--assistant-chip-text); }
ul.sources { margin: .3rem 0; padding-left: 1.4rem; }
ul.sources li { margin: .15rem 0; }
.footnote-reference a { text-decoration: none; }
.footnote-definition { font-size: .85rem; color: var(--muted); margin: .2rem 0; }
.footnote-definition-label { margin-right: .35rem; }
.entry > .label { font-size: .78rem; text-transform: uppercase; letter-spacing: .06em; color: var(--muted); }
details > summary { cursor: pointer; font-size: .9rem; color: var(--tool); }
details[open] > summary { margin-bottom: .5rem; }
details > summary .status-failure { color: var(--error); }
details > summary .status-pending { color: var(--actor); }
img { max-width: 100%; border: 1px solid var(--rule); border-radius: 6px; margin: .4rem 0; }
blockquote { margin: .5rem 0; padding-left: .9rem; border-left: 3px solid var(--rule); color: var(--muted); }
table { border-collapse: collapse; }
td, th { border: 1px solid var(--rule); padding: .3rem .5rem; }
ul, ol { padding-left: 1.4rem; }
";

/// Renders markdown source to HTML.
///
/// Raw HTML in the source is escaped rather than passed through, so a
/// `<script>` written by a model (or pasted into a message) stays inert text
/// in the export instead of becoming live markup. Everything else is
/// delegated to pulldown-cmark's own renderer, which escapes text nodes.
///
/// `entry_anchor` names the entry the source belongs to. It prefixes every
/// footnote anchor, because the parser names a footnote by its label alone, so
/// two entries that each define `[^1]` would otherwise share one target and a
/// reference would jump to the first entry's note.
fn render_markdown(source: &str, entry_anchor: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    // Footnotes are the `[^n]` references the research prompts ask a model to
    // write. Without this option their definition lines are lazy paragraph
    // continuations, and a report's whole source list merges into one block.
    options.insert(Options::ENABLE_FOOTNOTES);

    // The whole event stream is rewritten first and rendered in one pass, so
    // the library's writer keeps a single consistent state.
    let events = SafeEvents::new(Parser::new_ext(source, options), entry_anchor);
    let mut out = String::with_capacity(source.len() + source.len() / 4);
    pulldown_cmark::html::push_html(&mut out, events);
    out
}

/// A markdown event stream made safe for a standalone export.
///
/// Rewrites four things as the stream is consumed, each because model output
/// is the source:
///
/// - Raw HTML becomes a text node, so a `<script>` written by a model (or
///   pasted into a message) stays inert text instead of live markup.
/// - A link whose address is not one a reader can be sent to loses its tags.
///   The children pass through untouched, so the link text survives as plain
///   text inside the paragraph it already belongs to. Nesting the link in a
///   paragraph of its own would be invalid: the parser emits links *inside* a
///   paragraph, so that would put a `<p>` within a `<p>`. A safe link nested
///   inside a refused one keeps its own tags.
/// - Every footnote anchor is prefixed with the owning entry's anchor.
/// - The paragraph that is a footnote definition's own body loses its tags.
///   The definition is already a block, and the parser wraps its body in a
///   paragraph; left in, that paragraph is a block beside the note's number,
///   so the number sits alone on one line and the body drops to the next under
///   a paragraph's margin. Unwrapped, they share a line. A paragraph deeper in
///   the note, inside a list or a quote, is structure and stays.
struct SafeEvents<'a> {
    /// The parser borrows the source for its whole life; the second lifetime
    /// is its broken-link callback's, which is never set and so equals the first.
    inner: Parser<'a, 'a>,
    entry_anchor: &'a str,
    /// One entry per link currently open, innermost last: `true` when that
    /// link's tags are being dropped. A stack rather than a count, because a
    /// safe link nested inside a refused one keeps its tags, and its close must
    /// not end the outer refusal.
    open_links: Vec<bool>,
    /// The block containers currently open, innermost last. A footnote
    /// definition's body paragraph is the one that opens when the innermost
    /// container is the definition itself.
    open_blocks: Vec<Block>,
}

/// A block container the unwrapping rule has to tell apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    FootnoteDefinition,
    List,
}

impl<'a> SafeEvents<'a> {
    fn new(inner: Parser<'a, 'a>, entry_anchor: &'a str) -> Self {
        Self {
            inner,
            entry_anchor,
            open_links: Vec::new(),
            open_blocks: Vec::new(),
        }
    }

    /// Whether a paragraph opening now is a footnote definition's own body:
    /// inside exactly one definition, with no list or quote in between.
    fn is_footnote_body(&self) -> bool {
        self.open_blocks.last() == Some(&Block::FootnoteDefinition)
    }

    /// The anchored form of a footnote label: the entry's anchor, a hyphen,
    /// then the label. The parser writes this into both the reference's `href`
    /// and the definition's `id`, so the prefix separates two entries' `[^1]`.
    fn anchored(&self, label: &pulldown_cmark::CowStr<'a>) -> pulldown_cmark::CowStr<'a> {
        pulldown_cmark::CowStr::from(format!("{}-{}", self.entry_anchor, label))
    }

    /// The event as the export emits it, or `None` when the export drops it.
    fn rewrite(&mut self, event: Event<'a>) -> Option<Event<'a>> {
        match event {
            Event::Start(Tag::Paragraph) | Event::End(Tag::Paragraph)
                if self.is_footnote_body() =>
            {
                None
            }
            Event::Html(text) => Some(Event::Text(text)),
            Event::FootnoteReference(label) => {
                Some(Event::FootnoteReference(self.anchored(&label)))
            }
            Event::Start(Tag::FootnoteDefinition(label)) => {
                self.open_blocks.push(Block::FootnoteDefinition);
                Some(Event::Start(Tag::FootnoteDefinition(self.anchored(&label))))
            }
            Event::End(Tag::FootnoteDefinition(_)) => {
                self.open_blocks.pop();
                Some(Event::End(Tag::FootnoteDefinition(
                    pulldown_cmark::CowStr::from(""),
                )))
            }
            Event::Start(Tag::List(_)) => {
                self.open_blocks.push(Block::List);
                Some(event)
            }
            Event::End(Tag::List(_)) => {
                self.open_blocks.pop();
                Some(event)
            }
            other => Some(other),
        }
    }
}

impl<'a> Iterator for SafeEvents<'a> {
    type Item = Event<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let event = self.inner.next()?;
            match event {
                Event::Start(Tag::Link(_, ref dest, _)) => {
                    let refused = !is_safe_link(dest);
                    self.open_links.push(refused);
                    if refused {
                        // Dropping the event here would read as the end of the
                        // stream and truncate the entry; fall through instead.
                        continue;
                    }
                    return Some(event);
                }
                Event::End(Tag::Link(..)) => {
                    if self.open_links.pop() == Some(true) {
                        continue;
                    }
                    return Some(event);
                }
                other => match self.rewrite(other) {
                    Some(event) => return Some(event),
                    None => (),
                },
            }
        }
    }
}

/// The visible label above a prose entry.
fn prose_label(class: &str) -> &'static str {
    match class {
        "user" => "You",
        "assistant" => "Assistant",
        "actor" => "Actor",
        "system" => "System",
        "error" => "Error",
        "compaction" => "Compaction summary",
        "annotation" => "Sources",
        _ => "Entry",
    }
}

/// A stable anchor id for the entry at `index`.
fn anchor_id(index: usize) -> String {
    format!("entry-{index}")
}

/// Renders one entry as a disclosure block.
///
/// The summary is the precomputed one-line label; the body is the full text
/// in a `<pre><code>`, HTML-escaped. No tail-fold: the whole payload is two
/// clicks away and truncation is a terminal constraint, not a document one.
///
/// The summary names no kind: a reasoning line says "reasoning", a tool
/// call is a name followed by its arguments, and a result is a name followed
/// by its outcome. The colour of the line says the rest — a call is blue, a
/// result green or red by how it ended — so the words carry no redundant
/// `tool_call`, `tool_result`, or a second copy of the outcome.
fn render_disclosure(entry: &ExportEntry) -> String {
    let summary = entry
        .summary
        .as_deref()
        .map_or_else(|| entry.class.to_owned(), std::borrow::ToOwned::to_owned);
    format!(
        "<details><summary><span class=\"state\" aria-hidden=\"true\">{glyph}</span>\
         <span class=\"summary-label\">{summary}</span></summary>\
         <pre><code>{body}</code></pre></details>",
        glyph = state_glyph(entry),
        summary = escape_html(&summary),
        body = escape_html(&entry.body),
    )
}

/// The glyph that names a disclosure's state without relying on colour.
///
/// A failed result is the one state a reader must not miss, so it is the one
/// state with its own colour; the glyph says the same thing to a reader who
/// cannot tell that colour from any other, or who prints the page.
fn state_glyph(entry: &ExportEntry) -> &'static str {
    match entry.class {
        "tool_call" => "▸",
        "tool_result" => match entry.tool_status {
            Some(ExportToolStatus::Failure) => "✕",
            Some(ExportToolStatus::Pending) => "…",
            _ => "✓",
        },
        _ => "·",
    }
}

/// Renders one entry as inline prose plus any inlined media.
///
/// An image is an `<img>`; a clip is a playable control with its bytes as
/// the source, so the page plays offline exactly as it shows an image
/// offline. Each element names its kind in `data-media` so a reader of the
/// file can tell the three apart.
fn render_prose(entry: &ExportEntry, anchor: &str) -> String {
    let mut out = format!(
        "<div class=\"entry entry-{}\" id=\"{anchor}\">",
        escape_html(entry.class)
    );
    out.push_str("<div class=\"role\">");
    out.push_str(&escape_html(prose_label(entry.class)));
    out.push_str("</div>");
    out.push_str(&render_markdown(&entry.body, anchor));
    for media in &entry.media {
        out.push('\n');
        out.push_str(&render_media(media));
    }
    out.push_str("</div>");
    out
}

/// One attachment as the HTML element that plays or shows it, its bytes
/// inlined as a data URL.
fn render_media(media: &ExportMedia) -> String {
    let src = escape_html(&media.data_url());
    match media.kind {
        AttachmentKind::Image => {
            format!("<img src=\"{src}\" alt=\"attached image\" data-media=\"image\" />")
        }
        AttachmentKind::Video => {
            format!("<video controls src=\"{src}\" data-media=\"video\"></video>")
        }
        AttachmentKind::Audio => {
            format!("<audio controls src=\"{src}\" data-media=\"audio\"></audio>")
        }
    }
}

/// The text a reader clicks for a citation: its title, or its address when the
/// citation carried none, so no source is ever an empty link.
fn citation_text(citation: &ExportCitation) -> &str {
    if citation.title.is_empty() {
        &citation.url
    } else {
        &citation.title
    }
}

/// Renders one citation as a list item: a link for an address a reader can be
/// sent to, otherwise its title as plain text.
fn render_citation(citation: &ExportCitation) -> String {
    let text = escape_html(citation_text(citation));
    if is_safe_link(&citation.url) {
        format!(
            "<li><a href=\"{url}\">{text}</a></li>",
            url = escape_html(&citation.url)
        )
    } else {
        format!("<li>{text}</li>")
    }
}

/// Renders a Sources entry as a bulleted list of links, one source per line.
///
/// A citation's address is model or provider output, so it becomes a link only
/// when its scheme is one a reader can be sent to; every other source is
/// listed by title alone.
fn render_sources(entry: &ExportEntry, anchor: &str) -> String {
    let mut out = format!(
        "<div class=\"entry entry-{}\" id=\"{anchor}\">",
        escape_html(entry.class)
    );
    out.push_str("<div class=\"role\">");
    out.push_str(&escape_html(prose_label(entry.class)));
    out.push_str("</div>");
    if !entry.citations.is_empty() {
        out.push_str("\n<ul class=\"sources\">");
        for citation in &entry.citations {
            out.push('\n');
            out.push_str(&render_citation(citation));
        }
        out.push_str("\n</ul>");
    }
    out.push_str("</div>");
    out
}

/// The session header: title plus the metadata a reader needs to place it.
///
/// Each field is its own row — term, colon, value — so a long working
/// directory wraps within the value column instead of breaking the run of
/// fields wherever an inline line happens to end.
fn render_header(doc: &ExportDocument) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "<h1>{}</h1>", escape_html(&doc.title));
    let fields = [
        ("model", doc.model.clone()),
        ("working directory", doc.cwd.to_string()),
        ("created", doc.created_at.to_string()),
        ("updated", doc.updated_at.to_string()),
        ("entries", doc.entries.len().to_string()),
    ];
    out.push_str("<dl class=\"meta\">");
    for (term, value) in fields {
        let _ = write!(
            out,
            "<div><dt>{term}</dt><dd>{}</dd></div>",
            escape_html(&value)
        );
    }
    out.push_str("</dl>\n");

    out
}

/// The theme and greyscale switches: hidden radios and a checkbox, each
/// followed by its label, all siblings of `<main>` so the stylesheet can read
/// them. `system` is checked by default and applies no override, so the page
/// follows the OS until a reader picks a theme.
fn render_switches() -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for (id, label, checked) in [
        ("theme-system", "system", true),
        ("theme-light", "light", false),
        ("theme-dark", "dark", false),
    ] {
        let _ = write!(
            out,
            "<input type=\"radio\" name=\"theme\" id=\"{id}\" class=\"theme-toggle\"{checked} />\n\
             <label for=\"{id}\" class=\"switch\">{label}</label>\n",
            checked = if checked { " checked=\"checked\"" } else { "" },
        );
    }
    out.push_str(
        "<input type=\"checkbox\" id=\"greyscale\" class=\"greyscale-toggle\" />\n\
         <label for=\"greyscale\" class=\"switch\">greyscale</label>\n",
    );
    out
}

/// Renders a whole document as a standalone HTML file.
#[must_use]
pub fn render_html(doc: &ExportDocument) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(16 * 1024);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n");
    out.push_str("<meta charset=\"utf-8\" />\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n");
    let _ = writeln!(out, "<title>{}</title>", escape_html(&doc.title));
    out.push_str("<style>\n");
    out.push_str(&stylesheet());
    out.push_str("</style>\n</head>\n<body>\n");
    out.push_str(&render_switches());

    out.push_str("<main>\n<header>\n");
    out.push_str(&render_header(doc));
    out.push_str("</header>\n");

    out.push_str(&render_turns(&doc.entries));
    out.push_str("</main>\n</body>\n</html>\n");
    out
}

/// How one entry relates to the turn it sits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Always visible: the user's message, the turn's reply, an error, or a
    /// Sources list.
    Visible,
    /// Intermediate work, folded into the turn's disclosure.
    Step,
    /// An empty assistant message a provider emits beside tool calls. It has
    /// nothing to show and is never mistaken for the reply.
    Nothing,
}

/// Whether an assistant entry is the empty carrier a provider emits when it
/// answers with tool calls and no text.
fn is_empty_assistant(entry: &ExportEntry) -> bool {
    entry.class == "assistant" && entry.body.trim().is_empty()
}

/// The index of the entry a turn replies with, if it has one.
///
/// A turn's reply is its last non-empty assistant entry: a model that narrates
/// between tool calls ("I have the numbers now…") says its answer last.
fn reply_index(turn: &[ExportEntry]) -> Option<usize> {
    turn.iter()
        .rposition(|entry| entry.class == "assistant" && !is_empty_assistant(entry))
}

/// The entries forming one turn, starting at document index `start`.
///
/// A turn runs from a user message up to the next one, so a reader sees my
/// turn, your turn. Anything before the first user message is a leading turn
/// of its own, so a resumed or forked session's opening tool work still folds.
/// Returns the turn's length, which is never zero.
fn turn_len(entries: &[ExportEntry], start: usize) -> usize {
    entries
        .iter()
        .skip(start + 1)
        .position(|entry| entry.class == "user")
        .map_or(entries.len() - start, |at| at + 1)
}

/// Where an entry at `at` within `turn` goes, given the turn replies at
/// `reply`. An index past the turn is treated as a visible entry, which never
/// happens for a caller iterating the turn. Every kind not named here is
/// visible: a kind this renderer does not fold must still be shown.
fn place_of(turn: &[ExportEntry], at: usize, reply: Option<usize>) -> Place {
    let Some(entry) = turn.get(at) else {
        return Place::Visible;
    };
    match entry.class {
        "assistant" if Some(at) == reply => Place::Visible,
        "assistant" if is_empty_assistant(entry) => Place::Nothing,
        "assistant" | "thinking" | "tool_call" | "tool_result" | "actor" | "system"
        | "compaction" | "rule_interrupt" | "intersession" => Place::Step,
        _ => Place::Visible,
    }
}

/// One run of a turn: either a single entry that stays visible, or a stretch
/// of consecutive steps bound for the disclosure. Each carries its document
/// index, which is the entry's anchor whether or not it folds.
enum Segment<'a> {
    Visible {
        index: usize,
        entry: &'a ExportEntry,
    },
    Steps(Vec<(usize, &'a ExportEntry)>),
}

/// Splits a turn into its visible entries and its runs of steps, in order.
///
/// Empty assistant entries belong to neither and are dropped here, so nothing
/// downstream has to know they exist. Their document index is skipped with
/// them, which is what keeps the surviving entries' anchors equal to the ones
/// a flat rendering would give them.
fn segments(turn: &[ExportEntry], start: usize) -> Vec<Segment<'_>> {
    let reply = reply_index(turn);
    let mut segments: Vec<Segment> = Vec::new();
    for (at, entry) in turn.iter().enumerate() {
        let index = start + at;
        match place_of(turn, at, reply) {
            Place::Visible => segments.push(Segment::Visible { index, entry }),
            Place::Nothing => {}
            Place::Step => match segments.last_mut() {
                Some(Segment::Steps(steps)) => steps.push((index, entry)),
                _ => segments.push(Segment::Steps(vec![(index, entry)])),
            },
        }
    }
    segments
}

/// Renders every turn, folding each one's intermediate work into a disclosure.
fn render_turns(entries: &[ExportEntry]) -> String {
    let mut out = String::new();
    let mut start = 0;
    while start < entries.len() {
        let len = turn_len(entries, start);
        if let Some(turn) = entries.get(start..start + len) {
            out.push_str(&render_turn(turn, start));
        }
        start += len;
    }
    out
}

/// Renders one turn whose first entry is document entry `start`.
///
/// The turn's steps share one disclosure, placed where the first step sat, so
/// the user's message comes before it and the reply after it. A visible entry
/// that landed between steps — an error, a Sources list — comes after the
/// disclosure, so the disclosure is never split into two boxes a reader could
/// open independently. Every entry keeps the anchor its document index gives
/// it, folded or not.
fn render_turn(turn: &[ExportEntry], start: usize) -> String {
    let segments = segments(turn, start);
    let steps = steps_of(&segments);
    let mut out = String::new();
    let mut block_written = false;
    for segment in &segments {
        match segment {
            // The block is written only here, at the first step's position:
            // writing it at the first visible entry would put it before the
            // user's own message.
            Segment::Steps(_) if !block_written => {
                out.push_str(&render_turn_block(&steps));
                block_written = true;
            }
            Segment::Visible { index, entry } => {
                out.push_str(&render_entry(entry, &anchor_id(*index)));
            }
            _ => {}
        }
    }
    out
}

/// Every step in a turn's segments, in order, across all of its runs.
fn steps_of<'a>(segments: &[Segment<'a>]) -> Vec<(usize, &'a ExportEntry)> {
    segments
        .iter()
        .filter_map(|segment| match segment {
            Segment::Steps(steps) => Some(steps.iter().copied()),
            Segment::Visible { .. } => None,
        })
        .flatten()
        .collect()
}

/// The turn's one disclosure: a summary naming how many steps folded, then
/// each step rendered the way its kind renders.
fn render_turn_block(steps: &[(usize, &ExportEntry)]) -> String {
    let body = steps
        .iter()
        .map(|(index, entry)| render_entry(entry, &anchor_id(*index)))
        .collect::<String>();
    format!(
        "<details class=\"entry-turn\"><summary><span class=\"summary-label\">Tool loop · {count} steps</span></summary>\n{body}</details>\n",
        count = steps.len()
    )
}

/// Renders one entry the way its kind renders, inside its anchored wrapper.
///
/// A tool result's wrapper also names how it ended, so the stylesheet can
/// colour a failure red and a success green without the summary repeating the
/// word.
fn render_entry(entry: &ExportEntry, anchor: &str) -> String {
    use std::fmt::Write as _;
    if entry.class == "annotation" {
        let mut out = render_sources(entry, anchor);
        out.push('\n');
        return out;
    }
    let mut out = String::new();
    if entry.is_disclosure {
        let outcome = entry.tool_status.map_or_else(String::new, |status| {
            format!(" outcome-{}", status.as_str())
        });
        let _ = writeln!(
            out,
            "<div class=\"entry entry-{}{outcome}\" id=\"{anchor}\">",
            escape_html(entry.class)
        );
        out.push_str(&render_disclosure(entry));
        out.push_str("\n</div>\n");
    } else {
        out.push_str(&render_prose(entry, anchor));
        out.push('\n');
    }
    out
}

/// The HTML [`ExportFormat`].
///
/// Named only here and in `format.rs`'s resolver arm; no other call site
/// knows this type exists.
#[derive(Debug, Clone, Copy)]
pub struct HtmlExport;

impl ExportFormat for HtmlExport {
    fn name(&self) -> &'static str {
        "html"
    }

    fn extension(&self) -> &'static str {
        "html"
    }

    fn render(&self, doc: &ExportDocument) -> String {
        render_html(doc)
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;
    use crate::document::ExportCitation;
    use crate::document::ExportMedia;
    use jiff::Timestamp;

    fn doc_with(entries: Vec<ExportEntry>) -> ExportDocument {
        // The cwd is fixture data nothing reads back from disk: the temp root
        // only keeps test paths off absolute literals, so it is deleted when
        // this helper returns and no tempdir lifetime reaches the call sites.
        let dir = jinn_testutil::tempdir();
        let cwd = dir.path.join("work").expect("temp root joins a bare name");
        ExportDocument {
            title: "Test session".to_owned(),
            model: "test-model".to_owned(),
            cwd,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
            session_id: "s-1".to_owned(),
            entries,
        }
    }

    fn entry_of(class: &'static str, body: &str) -> ExportEntry {
        ExportEntry {
            class,
            body: body.to_owned(),
            summary: None,
            is_disclosure: false,
            media: Vec::new(),
            citations: Vec::new(),
            tool_status: None,
            line_count: None,
            token_count: None,
            timestamp: Timestamp::UNIX_EPOCH,
        }
    }

    /// A Sources entry citing `urls` with titles `Title 1`, `Title 2`, ...
    fn sources_of(urls: &[&str]) -> ExportEntry {
        let mut entry = entry_of("annotation", "");
        entry.citations = urls
            .iter()
            .enumerate()
            .map(|(at, url)| ExportCitation {
                url: (*url).to_owned(),
                title: format!("Title {}", at + 1),
            })
            .collect();
        entry
    }

    fn citations_of(html: &str) -> Vec<&str> {
        html.lines().filter(|line| line.contains("<li>")).collect()
    }

    /// A tool call entry that collapses, labelled with its summary.
    fn tool_call(label: &str) -> ExportEntry {
        let body = format!(r#"{{"cmd":"{label}"}}"#);
        let mut entry = entry_of("tool_call", &body);
        entry.is_disclosure = true;
        entry.summary = Some(format!("bash · {label}"));
        entry
    }

    /// A tool result entry that collapses, labelled with its summary.
    fn tool_result(label: &str) -> ExportEntry {
        let mut entry = entry_of("tool_result", "output");
        entry.is_disclosure = true;
        entry.summary = Some(format!("{label} · success · 1 lines"));
        entry
    }

    /// Where `needle` first appears in `html`, for ordering assertions.
    fn position_of(html: &str, needle: &str) -> usize {
        html.find(needle)
            .unwrap_or_else(|| panic!("not found: {needle}"))
    }

    /// Where the turn's own disclosure ends: its closing tag is the last one
    /// before the next entry, since each step inside closes its own.
    fn turn_block_end(html: &str) -> usize {
        html.rfind("</details>")
            .unwrap_or_else(|| panic!("no turn block"))
    }

    /// Where the turn's disclosure opens.
    fn turn_block_start(html: &str) -> usize {
        position_of(html, "<details class=\"entry-turn\">")
    }

    fn turn_blocks(html: &str) -> usize {
        html.matches("<details class=\"entry-turn\">").count()
    }

    /// Collects every `name="value"` attribute value found in `html`.
    ///
    /// Walks with `match_indices`/`get` rather than indexing, so it cannot
    /// panic on a multi-byte character boundary.
    fn attribute_values<'a>(html: &'a str, name: &'a str) -> Vec<(&'a str, &'a str)> {
        let needle = format!("{name}=\"");
        let open = needle.len();
        html.match_indices(&needle)
            .filter_map(|(at, _)| {
                let rest = html.get(at + open..)?;
                let end = rest.find('"')?;
                Some((name, rest.get(..end)?))
            })
            .collect()
    }

    #[rstest::rstest]
    fn output_loads_no_external_resource() {
        // Given a document with an inlined image and a linked source.
        let mut image_entry = entry_of("user", "look");
        image_entry.media = vec![ExportMedia {
            kind: AttachmentKind::Image,
            media_type: "image/png".to_owned(),
            data: vec![1, 2, 3],
        }];
        let doc = doc_with(vec![
            image_entry,
            entry_of("assistant", "see [this](https://example.com/page)"),
        ]);

        // When rendering it to HTML.
        let html = render_html(&doc);

        // Then the document loads nothing from outside: every image is inline
        // and the file references no script or stylesheet. A link is not a
        // load — it is an address the reader may choose to follow.
        for (attr, value) in attribute_values(&html, "src") {
            assert!(
                value.starts_with("data:"),
                "external resource loaded: {attr}=\"{value}\""
            );
        }
        assert!(!html.contains("<link"));
        assert!(!html.contains("@import"));
        assert!(!html.contains("url("));
    }

    #[rstest::rstest]
    #[case(AttachmentKind::Video, "video/webm", "<video controls", "</video>")]
    #[case(AttachmentKind::Audio, "audio/webm", "<audio controls", "</audio>")]
    fn a_clip_is_inlined_as_a_playable_control(
        #[case] kind: AttachmentKind,
        #[case] media_type: &str,
        #[case] open: &str,
        #[case] close: &str,
    ) {
        // Given a user entry carrying one clip.
        let mut clip_entry = entry_of("user", "listen");
        clip_entry.media = vec![ExportMedia {
            kind,
            media_type: media_type.to_owned(),
            data: vec![1, 2, 3],
        }];
        let doc = doc_with(vec![clip_entry]);

        // When rendering it to HTML.
        let html = render_html(&doc);

        // Then the clip is a playable control whose source is its own bytes,
        // inlined as a data URL for its media type.
        assert!(html.contains(open), "no player in: {html}");
        assert!(html.contains(close));
        let src = attribute_values(&html, "src")
            .into_iter()
            .find(|(_, value)| value.starts_with(&format!("data:{media_type};base64,")))
            .expect("a data URL for the clip's media type");
        assert_eq!(src.1, format!("data:{media_type};base64,AQID"));
    }

    #[rstest::rstest]
    fn an_image_still_renders_as_an_img() {
        // Given a user entry carrying one image.
        let mut image_entry = entry_of("user", "look");
        image_entry.media = vec![ExportMedia {
            kind: AttachmentKind::Image,
            media_type: "image/png".to_owned(),
            data: vec![1, 2, 3],
        }];
        let doc = doc_with(vec![image_entry]);

        // When rendering it to HTML.
        let html = render_html(&doc);

        // Then it is an `<img>` with a data URL, and no player.
        assert!(html.contains("<img src=\"data:image/png;base64,AQID\""));
        assert!(!html.contains("<video"));
        assert!(!html.contains("<audio"));
    }

    #[rstest::rstest]
    fn every_link_targets_an_address_a_reader_can_be_sent_to() {
        // Given a document mixing safe prose links, a footnote, a refused
        // link, and a refused source.
        let assistant = "[web](https://example.com) and [file](ftp://example.com/f) \
                         and [bad](javascript:x), cited[^1].\n\n[^1]: [Note](https://example.com/n)";
        let doc = doc_with(vec![
            entry_of("assistant", assistant),
            sources_of(&["https://example.com/s", "javascript:y"]),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then every href is a permitted scheme or an in-page footnote jump.
        for (attr, value) in attribute_values(&html, "href") {
            let permitted = ["http:", "https:", "ftp:"]
                .iter()
                .any(|scheme| value.starts_with(scheme));
            assert!(
                permitted || value.starts_with('#'),
                "unfollowable address linked: {attr}=\"{value}\""
            );
        }
    }

    #[rstest::rstest]
    fn each_disclosure_kind_renders_as_a_details_element() {
        // Given one tool call, one tool result, and one reasoning entry.
        let mut tool_call = entry_of("tool_call", r#"{"cmd":"ls"}"#);
        tool_call.is_disclosure = true;
        tool_call.summary = Some("bash · ls".to_owned());
        let mut tool_result = entry_of("tool_result", "output");
        tool_result.is_disclosure = true;
        tool_result.summary = Some("read · success · 1 lines".to_owned());
        let mut thinking = entry_of("thinking", "considering");
        thinking.is_disclosure = true;
        thinking.summary = Some("reasoning · ~12 tokens".to_owned());
        let doc = doc_with(vec![tool_call, tool_result, thinking]);

        // When rendering it.
        let html = render_html(&doc);

        // Then all three collapse into details elements of their own.
        assert!(html.contains("<span class=\"summary-label\">bash · ls</span></summary>"));
        assert!(
            html.contains(
                "<span class=\"summary-label\">read · success · 1 lines</span></summary>"
            )
        );
        assert!(
            html.contains("<span class=\"summary-label\">reasoning · ~12 tokens</span></summary>")
        );
    }

    #[rstest::rstest]
    fn reasoning_summary_names_no_kind() {
        // Given a reasoning entry.
        let mut thinking = entry_of("thinking", "considering");
        thinking.is_disclosure = true;
        thinking.summary = Some("reasoning · ~12 tokens".to_owned());
        let doc = doc_with(vec![thinking]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the summary is the reasoning line alone.
        assert!(html.contains("reasoning · ~12 tokens</span></summary>"));
        assert!(!html.contains(">thinking<"));
    }

    #[rstest::rstest]
    fn tool_call_summary_is_the_name_and_arguments_alone() {
        // Given a tool call.
        let doc = doc_with(vec![tool_call("ls")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then no kind word follows the summary.
        assert!(html.contains("bash · ls</span></summary>"));
        assert!(!html.contains(">tool_call<"));
    }

    #[rstest::rstest]
    fn tool_result_summary_states_its_outcome_once() {
        // Given a tool result that succeeded.
        let doc = doc_with(vec![tool_result("read")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the outcome appears once, in the summary, with no badge after it.
        let summary = html
            .split("<summary>")
            .find(|rest| rest.contains("read · success · 1 lines"))
            .and_then(|rest| rest.split("</summary>").next())
            .expect("the tool result's summary");
        assert_eq!(summary.matches("success").count(), 1);
        assert!(!html.contains(">tool_result<"));
    }

    #[rstest::rstest]
    fn a_failed_tool_result_is_marked_so_the_stylesheet_can_colour_it() {
        // Given a tool result that failed.
        let mut failed = tool_result("bash");
        failed.summary = Some("bash · failure · 4 lines".to_owned());
        failed.tool_status = Some(crate::document::ExportToolStatus::Failure);
        let doc = doc_with(vec![failed]);

        // When rendering it.
        let html = render_html(&doc);

        // Then its wrapper names the failure.
        assert!(html.contains("class=\"entry entry-tool_result outcome-failure\""));
    }

    #[rstest::rstest]
    fn a_successful_tool_result_is_marked_so_the_stylesheet_can_colour_it() {
        // Given a tool result that succeeded.
        let mut ok = tool_result("bash");
        ok.tool_status = Some(crate::document::ExportToolStatus::Success);
        let doc = doc_with(vec![ok]);

        // When rendering it.
        let html = render_html(&doc);

        // Then its wrapper names the success.
        assert!(html.contains("class=\"entry entry-tool_result outcome-success\""));
    }

    #[rstest::rstest]
    fn only_a_failed_result_has_its_own_colour() {
        // Given any document.
        let doc = doc_with(vec![entry_of("assistant", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then calls and successes use the text colour, and failure alone is chromatic.
        assert!(html.contains(
            ".entry-tool_call > details > summary, .entry-tool_result > details > summary { color: var(--fg); }"
        ));
        assert!(html.contains(
            ".entry-tool_result.outcome-failure > details > summary { color: var(--failure);"
        ));
        assert!(!html.contains("--call:"));
        assert!(!html.contains("--success:"));
    }

    #[rstest::rstest]
    #[case("tool_call", None, "▸")]
    #[case("tool_result", None, "✓")]
    #[case("tool_result", Some(ExportToolStatus::Success), "✓")]
    #[case("tool_result", Some(ExportToolStatus::Failure), "✕")]
    #[case("tool_result", Some(ExportToolStatus::Pending), "…")]
    #[case("thinking", None, "·")]
    fn a_disclosure_leads_with_the_glyph_of_its_state(
        #[case] class: &'static str,
        #[case] status: Option<ExportToolStatus>,
        #[case] glyph: &str,
    ) {
        // Given a disclosure of that kind and outcome.
        let mut entry = entry_of(class, "body");
        entry.is_disclosure = true;
        entry.summary = Some("label".to_owned());
        entry.tool_status = status;
        let doc = doc_with(vec![entry]);

        // When rendering it.
        let html = render_html(&doc);

        // Then its summary opens with that glyph.
        let expected = format!("<span class=\"state\" aria-hidden=\"true\">{glyph}</span>");
        assert!(html.contains(&expected));
    }

    #[rstest::rstest]
    fn the_role_label_is_a_chip() {
        // Given a user message.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then its label is rendered as a chip element, not a plain label.
        assert!(html.contains("<div class=\"role\">You</div>"));
        assert!(!html.contains("class=\"label\""));
    }

    #[rstest::rstest]
    fn user_and_assistant_chips_have_distinct_fills() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then each role's chip is filled from its own colour, in both schemes.
        assert!(html.contains(
            ".entry-user > .role { background: var(--user-chip); color: var(--user-chip-text); }"
        ));
        assert!(html.contains(".entry-assistant > .role { background: var(--assistant-chip); color: var(--assistant-chip-text); }"));
        assert_eq!(html.matches("--user-chip:").count(), 4);
        assert_eq!(html.matches("--assistant-chip:").count(), 4);
    }

    #[rstest::rstest]
    fn the_theme_switch_offers_system_light_and_dark() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then three radios in one group carry the choice.
        for id in ["theme-system", "theme-light", "theme-dark"] {
            assert!(
                html.contains(&format!("<input type=\"radio\" name=\"theme\" id=\"{id}\"")),
                "missing theme radio {id}"
            );
        }
    }

    #[rstest::rstest]
    fn system_is_the_default_theme() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then only the system radio is checked, so the OS setting decides.
        let system = html
            .split("id=\"theme-system\"")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .expect("the system radio");
        assert!(system.contains("checked=\"checked\""));
        assert!(!html.contains("id=\"theme-light\" class=\"theme-toggle\" checked"));
        assert!(!html.contains("id=\"theme-dark\" class=\"theme-toggle\" checked"));
    }

    #[rstest::rstest]
    fn picking_light_overrides_the_os_setting_without_important() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then a light override exists, carries the light palette, and uses
        // the cascade rather than `!important`.
        assert!(html.contains("#theme-light:checked ~ main {"));
        assert!(html.contains("--bg: #ffffff;"));
        assert!(!html.contains("!important"));
    }

    #[rstest::rstest]
    fn the_palettes_cannot_drift_between_their_uses() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then each palette appears exactly three times: as the root default
        // (dark), inside the media query (light), and as a switch override.
        let count = |token: &str| html.matches(token).count();
        for token in ["--bg:", "--user-chip:", "--assistant-chip-text:"] {
            assert_eq!(
                count(token),
                4,
                "token {token} appears an unexpected number of times"
            );
        }
    }

    #[rstest::rstest]
    fn greyscale_is_a_toggle_that_needs_no_script() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then a checkbox drives the filter through CSS alone, and the file
        // still carries no script.
        assert!(
            html.contains(
                "<input type=\"checkbox\" id=\"greyscale\" class=\"greyscale-toggle\" />"
            )
        );
        assert!(html.contains(".greyscale-toggle:checked ~ main { filter: grayscale(1); }"));
        assert!(!html.contains("<script"));
    }

    #[rstest::rstest]
    fn the_greyscale_toggle_sits_before_main_as_a_sibling() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the checkbox precedes <main>, which the sibling selector requires.
        let toggle = position_of(&html, "id=\"greyscale\"");
        let main = position_of(&html, "<main>");
        assert!(toggle < main);
    }

    #[rstest::rstest]
    fn script_in_assistant_text_is_escaped() {
        // Given an assistant message containing a script tag.
        let doc = doc_with(vec![entry_of("assistant", "<script>alert('xss')</script>")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then it is inert escaped text, not live markup.
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("&lt;script&gt;"));
    }

    #[rstest::rstest]
    fn stylesheet_carries_a_light_scheme_override() {
        // Given any document.
        let doc = doc_with(vec![entry_of("assistant", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the stylesheet adapts to a light colour scheme.
        assert!(html.contains("@media (prefers-color-scheme: light)"));
    }

    #[rstest::rstest]
    fn markdown_heading_in_assistant_text_becomes_a_heading() {
        // Given an assistant message with a markdown heading.
        let doc = doc_with(vec![entry_of("assistant", "## Findings")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then it becomes a real heading element.
        assert!(html.contains("<h2>Findings</h2>"));
    }

    #[rstest::rstest]
    fn every_entry_is_still_rendered_when_there_is_no_contents_list() {
        // Given a three-entry document.
        let doc = doc_with(vec![
            entry_of("user", "first message"),
            entry_of("assistant", "second message"),
            entry_of("actor", "third message"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then every body is present, whatever order turn grouping gives them.
        assert!(html.contains("first message"));
        assert!(html.contains("second message"));
        assert!(html.contains("third message"));
    }

    #[rstest::rstest]
    fn a_turn_reads_user_then_tool_work_then_reply() {
        // Given a user message, a tool loop, and the reply.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the user's message precedes the block, and the reply follows it.
        let user = position_of(&html, "question");
        let reply = position_of(&html, "answer");
        assert!(user < turn_block_start(&html));
        assert!(turn_block_end(&html) < reply);
    }

    #[rstest::rstest]
    fn the_header_has_no_table_of_contents() {
        // Given a document with several entries.
        let doc = doc_with(vec![
            entry_of("user", "one"),
            entry_of("assistant", "two"),
            entry_of("user", "three"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then no contents listing is emitted.
        assert!(!html.contains("Contents"), "output still has a TOC");
        assert!(!html.contains("class=\"toc\""));
    }

    #[rstest::rstest]
    fn document_contains_no_script_element() {
        // Given a document whose body mentions script.
        let doc = doc_with(vec![entry_of("assistant", "no scripts here")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the file carries no script element or javascript url.
        assert!(!html.contains("<script"));
        assert!(!html.contains("javascript:"));
    }

    #[rstest::rstest]
    fn sources_render_as_one_list_item_per_citation() {
        // Given a Sources entry citing three pages.
        let doc = doc_with(vec![sources_of(&[
            "https://example.com/a",
            "https://example.com/b",
            "https://example.com/c",
        ])]);

        // When rendering it.
        let html = render_html(&doc);

        // Then each source is its own line in one bulleted list.
        assert_eq!(html.matches("<ul class=\"sources\">").count(), 1);
        assert_eq!(citations_of(&html).len(), 3);
    }

    #[rstest::rstest]
    fn sources_link_each_title_to_its_address() {
        // Given a Sources entry citing one page.
        let doc = doc_with(vec![sources_of(&["https://example.com/a"])]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the title is a link carrying that address.
        assert!(html.contains(r#"<li><a href="https://example.com/a">Title 1</a></li>"#));
    }

    #[rstest::rstest]
    #[case("ftp://files.example.com/doc.txt")]
    #[case("http://example.com")]
    #[case("https://example.com")]
    fn sources_link_addresses_a_reader_can_be_sent_to(#[case] url: &str) {
        // Given a Sources entry citing one page at that address.
        let doc = doc_with(vec![sources_of(&[url])]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the address becomes a link.
        assert!(html.contains(&format!(r#"<a href="{url}">"#)));
    }

    #[rstest::rstest]
    fn sources_list_an_unfollowable_address_by_title_alone() {
        // Given a Sources entry whose citation carries a script address.
        let doc = doc_with(vec![sources_of(&["javascript:alert(1)"])]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the title is plain text and nothing links to the address.
        assert!(html.contains("<li>Title 1</li>"));
        assert!(!html.contains(r#"<a href="javascript:"#));
    }

    #[rstest::rstest]
    fn sources_with_no_citation_render_no_empty_list() {
        // Given a Sources entry citing nothing.
        let doc = doc_with(vec![sources_of(&[])]);

        // When rendering it.
        let html = render_html(&doc);

        // Then no list element is emitted.
        assert!(!html.contains("<ul"));
    }

    #[rstest::rstest]
    fn footnote_definitions_each_render_as_their_own_note() {
        // Given a report whose three sources are defined one per line.
        let report = "Claim[^1] and claim[^2].\n\n\
                      [^1]: [First](https://example.com/1)\n\
                      [^2]: [Second](https://example.com/2)\n\
                      [^3]: [Third](https://example.com/3)";
        let doc = doc_with(vec![entry_of("assistant", report)]);

        // When rendering it.
        let html = render_html(&doc);

        // Then each definition is its own note, not one merged paragraph.
        assert_eq!(html.matches("class=\"footnote-definition\"").count(), 3);
    }

    #[rstest::rstest]
    fn footnote_reference_links_to_its_own_entrys_note() {
        // Given an entry with one footnote.
        let doc = doc_with(vec![entry_of(
            "assistant",
            "Claim[^1].\n\n[^1]: [First](https://example.com/1)",
        )]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the reference and the definition share one anchored name.
        assert!(html.contains(r##"href="#entry-0-1""##));
        assert!(html.contains(r#"id="entry-0-1""#));
    }

    #[rstest::rstest]
    fn two_entries_defining_the_same_footnote_get_distinct_anchors() {
        // Given two entries that each define `[^1]`.
        let body = "Claim[^1].\n\n[^1]: [First](https://example.com/1)";
        let doc = doc_with(vec![
            entry_of("assistant", body),
            entry_of("assistant", body),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then each entry's reference targets a note in its own entry.
        assert!(html.contains(r##"href="#entry-0-1""##));
        assert!(html.contains(r##"href="#entry-1-1""##));
        assert!(html.contains(r#"id="entry-0-1""#));
        assert!(html.contains(r#"id="entry-1-1""#));
        assert!(!html.contains(r#"id="1""#));
    }

    #[rstest::rstest]
    fn footnote_numbers_restart_per_entry() {
        // Given a second entry that also starts its numbering at one.
        let doc = doc_with(vec![
            entry_of("assistant", "A[^1].\n\n[^1]: First"),
            entry_of("assistant", "B[^1].\n\n[^1]: Again"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then both references read as note one.
        assert_eq!(html.matches(r#"">1</a></sup>"#).count(), 2);
    }

    #[rstest::rstest]
    #[case("javascript:alert(1)")]
    #[case("JaVaScRiPt:alert(1)")]
    #[case(" javascript:alert(1)")]
    fn prose_link_a_reader_cannot_be_sent_to_loses_its_tags(#[case] dest: &str) {
        // Given an assistant message linking to an unfollowable address.
        let doc = doc_with(vec![entry_of(
            "assistant",
            &format!("[click here]({dest})"),
        )]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the link text survives as plain text and nothing is an address.
        assert!(html.contains("click here"));
        assert!(!html.contains("<a href=\"javascript"));
    }

    #[rstest::rstest]
    fn prose_link_a_reader_can_be_sent_to_stays_a_link() {
        // Given an assistant message with an ordinary web link.
        let doc = doc_with(vec![entry_of("assistant", "[site](https://example.com)")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then it is a real link.
        assert!(html.contains(r#"<a href="https://example.com">site</a>"#));
    }

    #[rstest::rstest]
    fn prose_after_a_refused_link_is_still_rendered() {
        // Given a message whose refused link is followed by more text.
        let doc = doc_with(vec![entry_of(
            "assistant",
            "[bad](javascript:x) then a heading\n\n## Still here",
        )]);

        // When rendering it.
        let html = render_html(&doc);

        // Then nothing after the refused link is truncated.
        assert!(html.contains("<h2>Still here</h2>"));
    }

    #[rstest::rstest]
    fn refused_link_does_not_nest_a_paragraph_inside_a_paragraph() {
        // Given a paragraph containing a refused link.
        let doc = doc_with(vec![entry_of(
            "assistant",
            "before [bad](javascript:x) after",
        )]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the paragraph is well formed: one open, one close.
        assert_eq!(html.matches("<p>").count(), 1);
        assert_eq!(html.matches("</p>").count(), 1);
    }

    #[rstest::rstest]
    fn a_turn_folds_its_tool_work_into_one_disclosure() {
        // Given a user message, a tool loop, and the reply.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            tool_result("ls"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then exactly one turn block holds the tool work.
        assert_eq!(turn_blocks(&html), 1);
    }

    #[rstest::rstest]
    fn the_final_assistant_message_stays_outside_the_turn_block() {
        // Given a turn whose reply follows its tool loop.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the block closes before the reply begins.
        let reply = position_of(&html, "answer");
        assert!(turn_block_end(&html) < reply);
    }

    #[rstest::rstest]
    fn mid_loop_narration_folds_into_the_turn_block() {
        // Given a turn where the model narrates between tool calls.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("assistant", "gathering data"),
            tool_call("rg"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the narration is inside the block and the reply is after it.
        let narration = position_of(&html, "gathering data");
        assert!(turn_block_start(&html) < narration);
        assert!(narration < turn_block_end(&html));
        assert!(turn_block_end(&html) < position_of(&html, "answer"));
    }

    #[rstest::rstest]
    fn each_turn_gets_its_own_disclosure() {
        // Given two user turns that each run tools.
        let doc = doc_with(vec![
            entry_of("user", "first"),
            tool_call("ls"),
            entry_of("assistant", "first answer"),
            entry_of("user", "second"),
            tool_call("pwd"),
            entry_of("assistant", "second answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then there is one block per turn.
        assert_eq!(turn_blocks(&html), 2);
    }

    #[rstest::rstest]
    fn a_turn_that_ends_in_an_error_leaves_the_error_visible() {
        // Given a turn whose stream was cancelled after a tool call.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("error", "stream cancelled"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the error is rendered outside the block.
        let block_end = turn_block_end(&html);
        let error = position_of(&html, "stream cancelled");
        assert!(block_end < error);
    }

    #[rstest::rstest]
    fn sources_after_the_reply_stay_outside_the_turn_block() {
        // Given a turn followed by its Sources list.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("assistant", "answer"),
            sources_of(&["https://example.com/a"]),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the Sources list is rendered after the block.
        let block_end = turn_block_end(&html);
        let sources = position_of(&html, "class=\"sources\"");
        assert!(block_end < sources);
    }

    #[rstest::rstest]
    fn turn_summary_counts_every_folded_step() {
        // Given a turn with three steps.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            tool_result("ls"),
            tool_call("rg"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the summary names three steps.
        assert!(html.contains("Tool loop · 3 steps</span>"));
    }

    #[rstest::rstest]
    fn actor_message_mid_loop_folds_into_the_turn_block() {
        // Given a turn with an actor message between tool calls.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            entry_of("actor", "actor says"),
            tool_call("ls"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the actor message is inside the block.
        let actor = position_of(&html, "actor says");
        let block_end = turn_block_end(&html);
        assert!(actor < block_end);
    }

    #[rstest::rstest]
    fn an_error_between_tool_calls_does_not_split_the_turn_block() {
        // Given a turn with an error between two tool calls.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("error", "tool refused"),
            tool_call("rg"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the turn still has one block.
        assert_eq!(turn_blocks(&html), 1);
    }

    #[rstest::rstest]
    fn an_error_between_tool_calls_follows_the_block() {
        // Given a turn with an error between two tool calls.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("error", "tool refused"),
            tool_call("rg"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the error is visible after the whole block.
        let block_end = turn_block_end(&html);
        let error = position_of(&html, "tool refused");
        assert!(block_end < error);
    }

    #[rstest::rstest]
    fn an_empty_assistant_entry_renders_nothing() {
        // Given a turn with the empty assistant carrier a provider emits.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("assistant", ""),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the reply is the only assistant entry rendered.
        assert_eq!(html.matches("class=\"entry entry-assistant\"").count(), 1);
    }

    #[rstest::rstest]
    fn an_empty_assistant_entry_is_not_counted_as_a_step() {
        // Given a one-step turn that also carries an empty assistant entry.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("assistant", ""),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the summary counts the tool call alone.
        assert!(html.contains("Tool loop · 1 steps</span>"));
    }

    #[rstest::rstest]
    fn an_empty_assistant_entry_is_never_the_reply() {
        // Given a turn whose last assistant entry is the empty carrier, so the
        // real reply precedes the tool work it was followed by.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            entry_of("assistant", "the real answer"),
            tool_call("ls"),
            entry_of("assistant", ""),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the real answer stays visible, and the folded work follows it.
        let answer = position_of(&html, "the real answer");
        assert!(answer < turn_block_start(&html));
    }

    #[rstest::rstest]
    fn entries_before_the_first_user_message_fold_into_a_leading_block() {
        // Given a resumed session that opens with tool work.
        let doc = doc_with(vec![
            tool_call("ls"),
            tool_result("ls"),
            entry_of("user", "question"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the leading work folds, and the user message follows it.
        assert_eq!(turn_blocks(&html), 1);
        let block_end = turn_block_end(&html);
        let user = position_of(&html, "question");
        assert!(block_end < user);
    }

    #[rstest::rstest]
    fn a_turn_with_no_steps_renders_no_disclosure() {
        // Given a plain question and answer.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then nothing folds.
        assert_eq!(turn_blocks(&html), 0);
    }

    #[rstest::rstest]
    fn folded_entries_keep_the_anchor_of_their_document_index() {
        // Given a turn with a skipped empty assistant before a tool call.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            entry_of("assistant", ""),
            tool_call("ls"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then each entry's anchor equals its index, the skipped one included.
        assert!(html.contains("id=\"entry-0\""));
        assert!(html.contains("id=\"entry-2\""));
        assert!(html.contains("id=\"entry-3\""));
        assert!(!html.contains("id=\"entry-1\""));
    }

    #[rstest::rstest]
    fn steps_inside_the_turn_block_keep_their_own_disclosures() {
        // Given a turn with two tool calls.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            tool_call("rg"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let html = render_html(&doc);

        // Then each step is still its own nested disclosure.
        assert_eq!(html.matches("<details><summary>").count(), 2);
    }

    #[rstest::rstest]
    fn a_footnote_body_shares_the_line_with_its_number() {
        // Given a report with one footnote.
        let doc = doc_with(vec![entry_of(
            "assistant",
            "Claim[^1].\n\n[^1]: [First](https://example.com/1) — a note",
        )]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the definition holds no paragraph: its body follows the number.
        let definition = html
            .split("<div class=\"footnote-definition\"")
            .nth(1)
            .and_then(|rest| rest.split("</div>").next())
            .expect("a footnote definition");
        assert!(!definition.contains("<p>"));
        assert!(definition.contains("<sup class=\"footnote-definition-label\">1</sup><a href=\"https://example.com/1\">First</a>"));
    }

    #[rstest::rstest]
    fn a_list_inside_a_footnote_keeps_its_paragraphs() {
        // Given a footnote whose body is a list.
        let doc = doc_with(vec![entry_of(
            "assistant",
            "Claim[^1].\n\n[^1]: the sources\n  - one\n  - two",
        )]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the list is a list, not a run-on line.
        let definition = html
            .split("<div class=\"footnote-definition\"")
            .nth(1)
            .and_then(|rest| rest.split("</div>").next())
            .expect("a footnote definition");
        assert!(definition.contains("<ul>"));
        assert!(definition.contains("<li>one</li>"));
    }

    #[rstest::rstest]
    fn an_ordinary_paragraph_is_unchanged_by_the_footnote_rule() {
        // Given prose with no footnotes.
        let doc = doc_with(vec![entry_of("assistant", "first\n\nsecond")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then its two paragraphs are still two paragraphs.
        assert_eq!(html.matches("<p>").count(), 2);
    }

    #[rstest::rstest]
    fn each_header_field_is_its_own_row() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then every field is a term and value on a row of its own.
        for term in [
            "model",
            "working directory",
            "created",
            "updated",
            "entries",
        ] {
            assert!(
                html.contains(&format!("<div><dt>{term}</dt><dd>")),
                "field {term:?} is not its own row"
            );
        }
        assert_eq!(html.matches("<dl class=\"meta\"><div>").count(), 1);
    }

    #[rstest::rstest]
    fn the_header_term_carries_a_colon_from_the_stylesheet() {
        // Given any document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let html = render_html(&doc);

        // Then the colon after each term comes from the stylesheet, so the
        // markup holds the bare term.
        assert!(html.contains(".meta dt::after { content: ':'; }"));
        assert!(!html.contains("<dt>model:</dt>"));
    }
}
