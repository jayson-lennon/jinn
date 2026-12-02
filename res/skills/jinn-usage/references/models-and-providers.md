# Models & Providers

jinn talks to Anthropic, Google, and any OpenAI-compatible API (including
OpenRouter). Providers and models are declared in `providers.toml`; the
active model is chosen per session at runtime.

## Switch the session's model

1. Press `<leader>sm` (normal mode) to open the model picker.
2. Filter by typing, `<up>`/`<down>` to select, `<enter>` to confirm.
3. `<c-r>` refreshes the model list from the provider; pick up newly
   released models mid-session.
4. `<Tab>` multi-selects. Combine models from any mix of providers into an
   **alloy**, a composite "model" the session routes through. `<c-a>`
   toggles alloy mode. Alloys round-trip through config and session
   persistence; they're stored like any other model selection.

The choice persists with the session. The last-selected model is remembered
across launches.

## The OpenRouter model market

`<leader>so` opens a searchable table of OpenRouter's catalog with per-model
pricing and performance columns. ECI (Epoch Capabilities Index, from Epoch
AI — a snapshot bundled at build time) and VALS (Vals Index, from Vals AI —
fetched live on open and cached on disk) are the performance columns. `l`/`h`
cycle the sort column, `s` reverses it, `<enter>` switches the session to the
highlighted model (in detail mode it also routes the session through the
highlighted endpoint; `<c-enter>` pins that endpoint as the model's default as
well), `m`
toggles the pricing mix, `O` opens the highlighted model's openrouter.ai page
in your OS default browser (in detail mode it opens the pinned model's page),
`<c-r>` refetches everything, `?` shows the help card.

### In the web UI

The title bar's model chip → **OpenRouter Model Market** opens the same
catalog in the browser, as a two-density table: two lines per row in
portrait (name + PROJ, then IN/M, OUT/M, CACH/M, ECI, VALS in fixed
columns), one line on a wide screen. The header is the sort control (tap
to sort, tap again to reverse; PROJ ascending by default), **mix** toggles
the fixed vs the session tree's measured mix, **⟳** refreshes, and a row's
detail page carries its endpoints, a ⧉ popout to the model's openrouter.ai
page, and **Use this model** — which pins the highlighted endpoint the same
way the TUI's detail-mode `<enter>` does. See [Web UI](webui.md).

## Reasoning effort

`<leader>sr` opens the reasoning-effort picker for models that support it.
Levels are none/minimal/low/medium/high/xhigh/max-style, depending on the
model.

## Decision models

A **decision model** answers typed questions with calibrated probabilities
instead of prose — yes/no, pick-one, on-a-scale — in one forward pass. It is
a model kind beside the chat model, not a chat model: it cannot complete a
prompt, and a chat model cannot return a probability. `<leader>sd` picks
the one `jinn.llm.decide` and the `decide` tool use when a call names no
model, and the pick persists in `state.toml` across restarts. The picker
lists every decision model discovery found on OpenRouter — `<c-r>`
refreshes the list in place, which is how a cache that predates the feature
fills — and the chat model picker (`<leader>sm`) and the model market
(`<leader>so`) never list one. With no model picked, a call that names none
raises with the help sentence naming `<leader>sd`. Scripts make the call
through `jinn.llm.decide`; the chat model makes it through the `decide`
tool. See `luau.md`.

## OpenRouter endpoint routing

OpenRouter serves each model through multiple upstream **endpoints** (routing
tags) with different pricing and uptime. Routing through one endpoint improves
prefix-cache hits, and you can set that at either of two scopes:

- **The model's pin** — a per-model default that applies in every session.
- **The session's route** — this conversation's choice, which wins over the
  pin for this session only.

Both pickers follow one rule: `<enter>` sets the session's route, `<c-enter>`
sets the pin *and* routes the session through the same endpoint. On the
"Default (auto-route)" row, `<enter>` clears the session's route so it follows
the pin again, and `<c-enter>` clears both.

1. Select an OpenRouter-served single model.
2. `<leader>sE` opens the endpoint picker; `<c-r>` fetches/refreshes the
   endpoint list for that model (listings are cached in memory for the
   session's lifetime).
3. Move to an endpoint and press `<enter>` or `<c-enter>`.

Each row leads with two markers: a `★` on the model's pinned default and a `●`
on the endpoint this session routes through — so a row can carry both at once.
The picker's status line names both too (`Routing:` for the pin, `Session:` for
the route). The same markers lead each endpoint row of the model market's
detail mode, where both keys also switch the session to that model.

A pin is a **per-model default**, and a session route is per-conversation: a
`POST /run` can route through any of the model's endpoints for one request with
its `endpoint` knob, and a Luau script can set a session's route —
`jinn remote endpoints <model>` lists them. `<c-enter>` writes a
`[[endpoint_defaults]]` row into `providers.toml`, so the pin applies to that
model in every session, including sessions you create later; the block is
hand-editable, and a model absent from it auto-routes. A session's route
persists with the session. `providers.toml` edits apply when the next stream
opens, so a hand-edit of this row reaches every session using that model from
its next request. A pin or route set in a picker takes effect on the session's
next request too.

Scope rules: a pin applies only to a **single (non-alloy) model served via
OpenRouter**; alloys and every other backend keep their usual auto-routing.

## Provider configuration (`providers.toml`)

Lives at `~/.config/jinn/providers.toml` (API keys, base URLs, model
catalogs). Providers are map-keyed tables: list them in any order;
duplicate names are rejected. Example shape:

```toml
[providers.openrouter]
# provider-level settings: api key env/name, base url, default model info...
```

Model metadata can be set per model in `[[providers.<name>.model_info]]`
tables (context length, image support, extra request body). Precedence for
model metadata: per-model config > provider-block config > API-discovered
cache > models.dev.

`providers.toml` stays hand-authored: discovered models are served from the
API-discovered cache, and the endpoint picker is the one automated writer;
it adds your `[[endpoint_defaults]]` row when you confirm a pin and deletes
it when you choose auto-route. Everything else in the file is left alone,
comments included. **Edits apply when the next stream opens.** A whole-file
syntax error aborts launch (fail-fast, with a legible error); an edit made
while running is refused and the previous registry stays in effect.

See `configuration.md` for the full config-file map and the offer-to-edit
protocol.

## The web UI's model picker

The title bar's model chip opens the web UI's model picker: a filter bar
over rows the TUI picker's own builder made, a row click to switch, and a
**Refresh models** button that reruns discovery. Alloys and multi-select
are the TUI's. `webui.md` → [What it does](webui.md#what-it-does), the
**Model** entry.
