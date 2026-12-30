# Models & Providers

jinn talks to OpenRouter, to any OpenAI-compatible API, and to the OpenAI
Responses API. A provider that is only an address is an `openai-compat`
block in `providers.toml` with its `base_url`; adding one is one more
block, nothing more. The active model is chosen per session at runtime.

## Switch the session's model

1. Press `<leader>sm` (normal mode) to open the model picker.
2. Filter by typing, `<up>`/`<down>` to select, `<enter>` to confirm.
3. `<c-r>` refreshes the model list from the provider; pick up newly
   released models mid-session. The press refetches everything at once —
   the models.dev reference file and every provider's listing — so the
   new models land with their input modalities already resolved. A table
   summarizing what each provider returned lands in the chat.
4. `<Tab>` multi-selects. Combine models from any mix of providers into an
   **alloy**, a composite "model" the session routes through. `<c-a>`
   toggles alloy mode. Alloys round-trip through config and session
   persistence; they're stored like any other model selection.

The choice persists with the session. The last-selected model is remembered
across launches.

To switch the model together with the persona, system template, tools,
skills, and MCP servers in one go, save them as a **session profile** and
load it onto any session — `pickers-and-search.md` → [Session profile](pickers-and-search.md).

## The OpenRouter model market

`<leader>so` opens a searchable table of OpenRouter's catalog with per-model
pricing and performance columns. ECI (Epoch Capabilities Index, from Epoch
AI — a snapshot bundled at build time) and VALS (Vals Index, from Vals AI —
fetched live on open and cached on disk) are the performance columns. `l`/`h`
cycle the sort column, `s` reverses it. On a table row `<enter>` drills into
the model's detail page, and `<c-enter>` switches the session to it and seeds
it for new sessions. In detail mode `<enter>` switches the session to the
model and routes it through the highlighted endpoint, and `<c-enter>` also
seeds the model and that endpoint. The MODEL column leads with the same two
markers as the model picker — `★` on the seed model, `●` on the one this
session uses — and the detail page's title carries them beside the model's
name. `m` toggles the pricing mix, `O` opens the highlighted model's
openrouter.ai page in your OS default browser (in detail mode it opens the
drilled-in model's page), `<c-r>` refetches everything — the model
catalog (every provider's listing, so a model the refetch newly finds is
ready to use at once and is in the model picker too, with no second
refresh) and the benchmark scores — and `?` shows the help card.

### In the web UI

The title bar's model chip → **OpenRouter Model Market** opens the same
catalog in the browser, as a two-density table: two lines per row in
portrait (name + PROJ, then IN/M, OUT/M, CACH/M, ECI, VALS in fixed
columns), one line on a wide screen. The header is the sort control (tap
to sort, tap again to reverse; PROJ ascending by default), **mix** toggles
the fixed vs the session tree's measured mix, **⟳** refreshes, and a row's
detail page carries its endpoints, a ⧉ popout to the model's openrouter.ai
page, and **Use this model** — which switches the session to the model and
seeds the highlighted endpoint for new sessions. See [Web UI](webui.md).

## Reasoning effort

`<leader>sr` opens the reasoning-effort picker for models that support it.
Levels are none/minimal/low/medium/high/xhigh/max-style, depending on the
model.

## Decision models

A **decision model** answers typed questions with calibrated probabilities
instead of prose — yes/no, pick-one, on-a-scale — in one forward pass. It is
a model kind of its own, beside the chat model, which writes prose. When a
call names no `model`, the one that answers is resolved in this order: the **session's**
decision model when the session has one, else the **seed** (`decision_model`
in `state.toml`, which persists across restarts). `<leader>sd` sets either —
`<enter>` the session's, `<c-enter>` the seed and the session's. The picker
lists every decision model discovery found on OpenRouter — `<c-r>`
refreshes the list in place, which is how a cache that predates the feature
fills. With no session value and no seed, a call that names none raises with
the help sentence naming `<leader>sd`. Scripts make the call
through `jinn.llm.decide`; the chat model makes it through the `decide`
tool. See `lua.md`.

## Seed and session

Every picker that chooses a value a session uses — model, persona,
reasoning effort, decision model, and OpenRouter endpoint — has two keys and
two markers, under one rule:

- **`<enter>`** sets the **session** value: this conversation's own choice.
- **`<c-enter>`** sets the session value *and* the **seed**: the value every
  new session starts from. `<c-enter>` is the only key that moves the seed.

A session uses its own session value when it has one, otherwise the seed. So a
per-session tweak on `<enter>` never leaks into the next session you start, and
`<c-enter>` is how you change what the next session starts with.

Each row leads with two markers: a `★` on the seed and a `●` on the value this
session uses — a row can carry both. The status line names both (`Seed:` and
`Session:`). "Pin" is a different thing in jinn: a pinned message is kept in
context.

| Picker             | Key            | `<enter>` sets                  | `<c-enter>` also seeds                    |
| --- | --- | --- | --- |
| Model              | `<leader>sm`   | this session's model            | `last_model` in `state.toml`              |
| Persona            | `<leader>se`   | this session's persona          | `persona_name` in `state.toml`            |
| Reasoning effort   | `<leader>sr`   | this session's effort           | `reasoning_effort` in `state.toml`        |
| Decision model     | `<leader>sd`   | this session's decision model   | `decision_model` in `state.toml`          |
| Endpoint           | `<leader>sE`   | this session's route            | the model's `[[endpoint_defaults]]` row   |

## OpenRouter endpoint routing

OpenRouter serves each model through multiple upstream **endpoints** (routing
tags) with different pricing and uptime. Routing through one endpoint improves
prefix-cache hits, and you can set that at either of two scopes:

- **The model's seed** — a per-model endpoint that every new session starts from.
- **The session's route** — this conversation's choice, which wins over the
  seed for this session only.

A session's route belongs to the model it was chosen on. Switch the session
to another model and it follows that model's seed, as though it had never
chosen; switch back and the route is in effect again. A session holds one
route: choosing one on a second model replaces the first.

On the "Default (auto-route)" row, `<enter>` clears the session's route so it
follows the seed again, and `<c-enter>` clears both.

1. Select an OpenRouter-served single model.
2. `<leader>sE` opens the endpoint picker; `<c-r>` fetches/refreshes the
   endpoint list for that model (listings are cached in memory for the
   session's lifetime).
3. Move to an endpoint and press `<enter>` or `<c-enter>`.

Each row leads with the two markers: a `★` on the model's seeded endpoint and a
`●` on the endpoint this session routes through. The same markers lead each
endpoint row of the model market's detail mode, where both keys also switch the
session to that model.

A seed is **per-model**, and a session route is per-conversation: a
`POST /run` can route through any of the model's endpoints for one request with
its `endpoint` knob, and a Lua script can set a session's route —
`jinn remote endpoints <model>` lists them. `<c-enter>` writes a
`[[endpoint_defaults]]` row into `providers.toml`, so the seed applies to that
model in every new session; the block is hand-editable, and a model absent from
it auto-routes. A session's route persists with the session. `providers.toml`
edits apply when the next stream opens, so a hand-edit of this row reaches every
session using that model from its next request. A seed or route set in a picker
takes effect on the session's next request too.

Scope rules: a seed applies only to a **single (non-alloy) model served via
OpenRouter**; alloys and every other backend keep their usual auto-routing.

## Provider configuration (`providers.toml`)

Lives at `~/.config/jinn/providers.toml` (API keys, base URLs, model
catalogs). Providers are map-keyed tables: list them in any order;
duplicate names are rejected. Three backends exist:

- `backend = "openrouter"` — OpenRouter. Knows its own address, sends
  jinn's attribution headers, and carries endpoint routing, decision
  models, and web search.
- `backend = "openai-compat"` — any OpenAI-compatible API. The adapter has
  no address of its own, so the block **must** name `base_url`.
- `backend = "openai-api"` — OpenAI's Responses API on an API key. OpenAI's
  address is the default; name `base_url` only for another vendor that
  serves the same wire. The models are discovered from the account, so
  the block needs no `models` list.
- `backend = "openai-sub"` — OpenAI's Responses API on your ChatGPT
  subscription. Run `jinn auth login openai` once; the block's `account`
  line names which signed-in account it uses. The models are discovered
  from the account. The subscription route rejects some request fields
  (`temperature`, `top_p`, `max_output_tokens`, and the like), so a block
  whose `extra_body` names one fails to load.

A file written by an older jinn still loads: the backend names it shipped
(`zai`, `ollama`, `lmstudio`, `openai`, `deepseek`, and the rest) are read
as `openai-compat` at the address they used to carry. A block whose
`backend` is anything else — `anthropic` and `google` included, which have
no adapter now — is skipped, named in a startup notice in the chat, and the
rest of the file loads. A session still on one of its models errors on send
until you pick a model.

### Add a provider

One block, with the provider's address. The table name is the first part
of every model id (`acme/model-v2`):

```toml
[providers.acme]
backend = "openai-compat"
base_url = "https://api.acme.example/v1"
api_key_env = "ACME_API_KEY"
models = ["model-v2", "model-v2-mini"]
```

The Responses API on an API key takes its key from an environment variable:

```toml
[providers.openai]
backend = "openai-api"
api_key_env = "OPENAI_API_KEY"
```

On your ChatGPT subscription it takes a sign-in instead of a key:

```toml
[providers.chatgpt]
backend = "openai-sub"
account = "me@example.com"
```

### Sign in with ChatGPT

`jinn auth login openai` opens your browser at OpenAI's "Sign in with
ChatGPT" page; once you allow jinn, the terminal prints who you signed in
as and the `account = "…"` line to paste into the block above. The account
is saved under its email address; pass `--label work` to name it
something else. `--no-browser` prints the URL instead of opening it, for
a machine with no desktop. The sign-in is saved in jinn's data directory
(`0600`) and refreshed silently, so you run the command once per machine
and again only if the sign-in lapses. `jinn auth list` shows the saved
accounts. `jinn auth logout openai` removes one and says how the revoke
went: "Signed out" when OpenAI accepted it; "OpenAI refused to revoke it"
with the error code when it did not, in which case the token may still
be live at OpenAI; or "could not be reached" when the request never
completed. The account is removed locally in every case. Signing in
again for an account that is already saved revokes the grant it replaces;
if OpenAI did not let that one go, the terminal says so in one line after
the "Signed in" line, and the sign-in itself still succeeded.

A send to an `openai-sub` model with no sign-in, or after the sign-in has
lapsed, is refused with an error entry naming the command; the block is
unavailable in the model picker until you have signed in. A sign-in is
not an API key: editing `providers.toml` does not clear it.

Reasoning models on this backend return a hidden reasoning item with each
tool call, which the API requires back on the next request. jinn stores it
with the tool call and replays it; no setting exposes it.

For a local server, drop `api_key_env` and set `requires_key = false` —
Ollama at `http://localhost:11434/v1` and LM Studio at
`http://localhost:1234/v1` ship as blocks in the default file. Vendor
request fields belong in an `[providers.<name>.extra_body]` table (ZAI's
`enable_thinking` ships that way), never in jinn's code. A provider whose
reasoning-effort vocabulary differs takes your own `reasoning` or
`reasoning_effort` key there, which jinn never overwrites.

Example shape:

```toml
[providers.openrouter]
# provider-level settings: api key env/name, base url, default model info...
```

Model metadata can be set per model in `[[providers.<name>.model_info]]`
tables (context length, input modalities, extra request body).
`input_modalities` names any of `text`, `image`, `video`, `audio`, `file`,
and the status bar shows one glyph per modality after the model name —
`<tiva>` is every one it shows. OpenRouter's `file` tag is accepted and
recorded but never shown: it says only that there are bytes, not what they
are, so it would tell you nothing. Precedence for model metadata: per-model config >
provider-block config > the OpenRouter listing's `architecture.input_modalities`
> models.dev > text-only. A model OpenRouter lists with image, video, or
audio input is usable for those inputs at once; nothing needs to be marked
by hand.

Every model listing and reference file refreshes itself: any `<c-r>` — in
the model picker, the decision picker, or the OpenRouter market — refetches
all of them unconditionally, and jinn also refetches any that is seven days
old or older (or never fetched) when you switch models, reload
`providers.toml`, or open the market. The models.dev reference file
(`~/.cache/jinn/models.dev.json`) follows the same rule. A failed fetch
keeps the standing file.

`providers.toml` stays hand-authored: discovered models are served from the
API-discovered cache, and the endpoint picker is the one automated writer;
it adds your `[[endpoint_defaults]]` row when you confirm a seed with
`<c-enter>` and deletes it when you seed auto-route. Everything else in the file is left alone,
comments included. **Edits apply when the next stream opens.** A whole-file
syntax error aborts launch (fail-fast, with a legible error); an edit made
while running is refused and the previous registry stays in effect.

See `configuration.md` for the full config-file map and the offer-to-edit
protocol.

## The web UI's model picker

The title bar's model chip opens the web UI's model picker: a filter bar
over rows the TUI picker's own builder made, a row click to switch, and a
**Refresh models** button that refetches every provider's listing and the
models.dev reference file — the same refresh as the TUI's `<c-r>` — and
reloads the picker when the last listing lands. Alloys and multi-select
are the TUI's. `webui.md` → [What it does](webui.md#what-it-does), the
**Model** entry.
