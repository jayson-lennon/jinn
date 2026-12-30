//! `POST /run` — one provider request, answered when its turn ends.
//!
//! The run is a session: built from the request's profile, inserted without
//! becoming active, dispatched as one user turn, awaited through a one-shot
//! `TurnCompleted` listener, answered with the last history entry's text,
//! and archived. The session stays the primitive so the whole stack hangs
//! off it — tools, skills, stream rules, MCP actors (spawned on
//! `SessionCreated`), persistence, the sidebar, the Archive.
//!
//! Units, by module:
//!
//! - [`build_session`] — request → `ChatSessionState`: the requested
//!   filters replace the configured defaults, the four session-tree tools
//!   are withheld, the model resolves, the persona validates.
//! - [`dispatch`] — insert (never active), listener before publication,
//!   `SessionCreated`, discovery settle, `EnqueueUserMessage`.
//! - [`await_turn`] — the bounded wait; a deadline cancels the turn and
//!   reads whatever the session had produced.
//! - [`handle_run`] — the composition: build → dispatch → await →
//!   response → archive.
//!
//! The one rule the module exists to keep: the state write guard never
//! crosses an await, and the archive is published only after the reply is
//! built.

use std::collections::BTreeSet;

use marked_path::MarkedPathAccess as _;
use std::time::Duration;

use jinn_chat_input_msg::EnqueueUserMessage;
use jinn_core_types::ModelSelection;
use jinn_core_types::NameFilter;
use jinn_core_types::chat_entry::ChatEntry;
use jinn_core_types::{DEFAULT_SYSTEM_TEMPLATE, SessionProfile};
use jinn_inference_msg::CancelTurn;
use jinn_kernel::ChatEntryKind;
use jinn_kernel::Services;
use jinn_kernel::State;
use jinn_kernel::common::provider_resolution::registry_model_name_resolver;
use jinn_persona_msg::Personas;
use jinn_provider_selection_msg::FetchOpenRouterEndpoints;
use jinn_remote_msg::RunOutcome;
use jinn_remote_msg::RunRequest;
use jinn_remote_msg::RunResponse;
use jinn_remote_msg::apply_withheld;
use jinn_session_lifecycle_msg::SessionCreated;
use jinn_session_msg::TurnOutcome;
use jinn_session_state::ChatSessionState;
use jinn_session_store_msg::ArchiveSession;
use jinn_slices::TypedCell;
use jinn_slices::bus::BusService;
use marked_path::Absolute;
use marked_path::MarkedPathBuf;
use unicode_segmentation::UnicodeSegmentation;
use wherror::Error;

use crate::run_listener_actor::RunCompletionListenerActor;
use crate::run_listener_actor::RunCompletionListenerDeps;
use crate::settle::await_discovery_settlement;

/// How long the `/endpoints` route waits for the catalog fetch actor's
/// answer before reporting the lookup as failed.
const ENDPOINT_REPLY_BUDGET: Duration = Duration::from_secs(30);

/// Asks the catalog fetch actor for one model's routing endpoints and
/// waits for the event that answers it.
///
/// A one-shot tap on `OpenRouterEndpointsFetched` is subscribed before
/// the ask so the reply cannot race the subscription. The event
/// broadcasts, so the tap is a reader alongside the market's and the
/// endpoint picker's — never a competitor for a routed command. A
/// failed fetch publishes nothing, so the wait is bounded; the timeout
/// is the failure the route reports.
async fn ask_catalog_for_endpoints(bus: &BusService, model: &str) -> Result<Vec<String>, String> {
    let reply = crate::endpoint_reply::EndpointReply::spawn(bus, model);
    bus.publish(FetchOpenRouterEndpoints {
        model_id: model.to_owned(),
    })
    .await;
    let fetched = match tokio::time::timeout(ENDPOINT_REPLY_BUDGET, reply).await {
        Ok(Ok(fetched)) => fetched,
        Ok(Err(_dropped)) => return Err("the catalog fetch actor is gone".to_owned()),
        Err(_elapsed) => {
            return Err(format!("`{model}`'s endpoints did not arrive in time"));
        }
    };
    fetched
        .result
        .map(|endpoints| endpoints.into_iter().map(|endpoint| endpoint.tag).collect())
}

/// How long the server waits, after publishing a cancel at the deadline,
/// for the resulting terminal `TurnCompleted` so the partial text is
/// readable. Past this the last entry is read as-is.
const CANCEL_GRACE: Duration = Duration::from_secs(10);

/// How long the run's discovery (context files, skills, templates, MCP)
/// has to settle before the prompt dispatches — the production value.
/// Only delays, never fails.
pub(crate) const SETTLE_BUDGET: Duration = Duration::from_secs(15);

/// The fallback title when the prompt's first line clips to nothing.
const UNTITLED: &str = "remote run";

/// Why a `POST /run` was refused before a session was built.
#[derive(Debug, Error)]
#[error(debug)]
pub enum RunError {
    /// The request carried no prompt text.
    EmptyPrompt,
    /// Nothing names the model: the request named none, the calling
    /// session (when there is one) has no model of its own, and the
    /// instance has no seed model.
    NoModel,
    /// The request named a model as an empty string. Distinct from naming
    /// none: an explicit blank is a client bug, not a request to inherit.
    EmptyModel,
    /// The model is neither an expanded `provider/model` id nor a
    /// configured alias.
    UnknownModel(String),
    /// The persona name is not in the scanned catalog.
    UnknownPersona(String),
    /// The named persona carries no `<compaction>` block, so a run on it
    /// would fall back to the shipped handoff prompt. A run has no user
    /// watching to catch that downgrade, so it is refused.
    PersonaWithoutCompactionBlock(String),
    /// An `[mcp.<name>]` server of this name is not configured.
    UnknownMcp(String),
    /// The `endpoint` knob names a tag that is not among the model's
    /// routing tags. The sentence lists the known ones.
    UnknownEndpoint {
        tag: String,
        model: String,
        known: Vec<String>,
    },
    /// The model's provider has no endpoints to route through, so the
    /// `endpoint` knob cannot be honored.
    NoEndpoints { model: String },
    /// The model's endpoint list could not be read. Never a silent fall
    /// to the seed: the caller asked for a route.
    EndpointLookup { model: String, why: String },
    /// `timeout_secs` exceeds the ceiling.
    BadTimeout(u64),
    /// The `cwd` knob is not usable: not absolute, or not an existing
    /// directory. The sentence names the path and which.
    BadCwd { path: String, reason: String },
}

impl RunError {
    /// The HTTP status this refusal maps to. Every refusal is a client
    /// error: the request named something the instance does not have.
    #[must_use]
    pub const fn status(&self) -> u16 {
        400
    }

    /// The error sentence the JSON body carries.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::EmptyPrompt => "prompt must not be empty".to_owned(),
            Self::EmptyModel => "`model` is empty: name a model or omit the field".to_owned(),
            Self::NoModel => "no model to run on: the request names none, the calling session has none, and no model is seeded".to_owned(),
            Self::UnknownModel(model) => format!(
                "unknown model `{model}`: not an expanded provider/model id and not a configured alias"
            ),
            Self::UnknownPersona(persona) => format!("unknown persona `{persona}`"),
            Self::PersonaWithoutCompactionBlock(persona) => format!(
                "persona `{persona}` carries no <compaction> block: a run refuses a persona that would fall back to the shipped handoff prompt"
            ),
            Self::UnknownMcp(name) => format!("no [mcp.{name}] server is configured"),
            Self::UnknownEndpoint { tag, model, known } => format!(
                "endpoint `{tag}` is not one of `{model}`'s endpoints; known: {}",
                known.join(", ")
            ),
            Self::NoEndpoints { model } => {
                format!("`{model}`'s provider has no endpoints to route through")
            }
            Self::EndpointLookup { model, why } => {
                format!("could not list `{model}`'s endpoints: {why}")
            }
            Self::BadTimeout(secs) => format!(
                "timeout_secs {secs} exceeds the ceiling of {}",
                jinn_remote_msg::MAX_RUN_TIMEOUT_SECS
            ),
            Self::BadCwd { path, reason } => {
                format!("cwd `{path}` is not usable: {reason}")
            }
        }
    }
}

/// What every `/run` step needs: the live state, the config layer, the
/// services (provider registry, paths, actor system), the persona
/// catalog, and the bus.
///
/// A struct rather than five parameters because `build_session`,
/// `dispatch`, and `await_turn` all take the same set — adding a
/// capability to the run is a one-field change.
#[derive(Clone)]
pub struct RunCtx {
    /// The live session registry.
    pub state: State,
    /// The configuration layer — `[tools]`, `[skills]`, `[mcp.*]`.
    pub config: jinn_config::ConfigLayer,
    /// The services container — the provider registry for model and
    /// endpoint resolution, the paths for the run's home, the actor
    /// system for the listener.
    pub services: Services,
    /// The scanned persona catalog a request's persona name validates
    /// against.
    pub personas: TypedCell<Personas>,
    /// The message fabric.
    pub bus: BusService,
    /// How long discovery may settle before the prompt dispatches. The
    /// production value is [`SETTLE_BUDGET`]; a test shortens it because
    /// its fabric has no discovery workers to answer.
    pub settle_budget: Duration,
    /// Test seam: answers `endpoint_tags` without the bus.
    /// `None` in production, which asks the model catalog fetch actor.
    pub endpoint_lister: Option<EndpointLister>,
}

/// A fixed answer to "which routing tags can `model` be sent through",
/// injected by a test in place of the provider's live list. `Err` is the
/// lookup-failure shape, so a test can exercise the 400 that names it.
pub type EndpointLister = std::sync::Arc<dyn Fn(&str) -> Result<Vec<String>, String> + Send + Sync>;

/// The run's built session and the facts dispatch needs from it.
pub(crate) struct BuiltRun {
    /// The session, ready to insert.
    pub session: ChatSessionState,
    /// The prompt, validated non-empty.
    pub prompt: String,
}

/// Builds the run's session from the request: the requested filters
/// replace the configured defaults, the withheld list is applied, the
/// model resolves through the registry, the persona validates against
/// the catalog, and the MCP names against `[mcp.*]`.
///
/// Every refusal happens before anything is written, so a refused
/// request leaves no session behind.
///
/// `caller` is the session that launched the request, read from the
/// `X-Jinn-Session` header when a jinn session ran the script. The run is
/// `Automated` either way — the kind names what made it — and the caller
/// becomes its `parent_session` when one is known: provenance only, since
/// nothing wires an automated session's completion back to its parent.
///
/// # Errors
///
/// Returns [`RunError`] for every refusal; the caller maps it to the
/// HTTP error response.
pub(crate) async fn build_session(
    ctx: &RunCtx,
    request: &RunRequest,
    caller: Option<jinn_core_types::SessionId>,
) -> Result<BuiltRun, RunError> {
    validate(request)?;
    let profile = build_profile(ctx, request, caller.as_ref()).await?;
    // Resolved before any session exists, so a bad knob costs nothing.
    let cwd = resolve_cwd(ctx, request, caller.as_ref())?;
    let session = {
        let mut session = ChatSessionState::new_with_profile(profile);
        session.set_enabled_mcp_servers(resolve_mcp(ctx, request)?);
        stamp_environment(ctx, &mut session, cwd);
        // The run opts out of environment discovery unless a knob asks
        // for one of its two halves; set before SessionCreated, since
        // the supervisor scans once on that event.
        session.set_skip_environment_discovery(!request.wants_environment_discovery());
        // The run owns its prompt: date and cwd are harness chrome the
        // caller never asked for, and a bare run assembles an empty one.
        session.set_bare_system_prompt(true);
        // The knob is a selector: `Some(tag)` routes every turn of this run
        // through that tag; absent, the run takes the calling session's own
        // route when it chose one for the run's model, and otherwise follows
        // the model's seed.
        let inherited = inherit_endpoint(ctx, caller.as_ref(), &session.profile().model);
        session.set_endpoint_override(request.endpoint.clone().or(inherited));
        session.set_origin(jinn_session_msg::SessionOrigin::Automated);
        if let Some(parent) = caller {
            session.set_parent_session(parent);
        }
        session.set_title(title_from_prompt(&request.prompt));
        // Without the mark `is_persistable()` gates every save and the
        // turn would run but never reach disk — the tell_session invariant.
        session.mark_interacted();
        session
    };
    Ok(BuiltRun {
        session,
        prompt: request.prompt.clone(),
    })
}

/// The request-level refusals that need no state: empty prompt, empty
/// model, an over-ceiling timeout.
fn validate(request: &RunRequest) -> Result<(), RunError> {
    if request.prompt.trim().is_empty() {
        return Err(RunError::EmptyPrompt);
    }
    if request
        .model
        .as_deref()
        .is_some_and(|model| model.trim().is_empty())
    {
        return Err(RunError::EmptyModel);
    }
    if let Some(secs) = request.timeout_secs
        && secs > jinn_remote_msg::MAX_RUN_TIMEOUT_SECS
    {
        return Err(RunError::BadTimeout(secs));
    }
    Ok(())
}

/// The session profile, every knob read from the request alone: the
/// filters default to allow-nothing, the persona to the shipped empty
/// one, the effort to none. Nothing is inherited.
async fn build_profile(
    ctx: &RunCtx,
    request: &RunRequest,
    caller: Option<&jinn_core_types::SessionId>,
) -> Result<SessionProfile, RunError> {
    let tool_filter = apply_withheld(request.tools.clone().unwrap_or_else(NameFilter::none));
    let skill_filter = Some(request.skills.clone().unwrap_or_else(NameFilter::none));
    let model = resolve_model(ctx, request, caller).await?;
    let persona_name = resolve_persona(ctx, request)?;
    Ok(SessionProfile::new(
        model,
        persona_name,
        Some(tool_filter),
        skill_filter,
        request.reasoning_effort,
        DEFAULT_SYSTEM_TEMPLATE.to_owned(),
    ))
}

/// The model a run uses, resolved in order: the request's `model`, the
/// calling session's own model, the instance's seed model. The caller is
/// read through its `X-Jinn-Session` id; an alloy caller resolves to the
/// one member it would use next, since a one-shot run is one model. The
/// resolved name then goes through the registry exactly as a named one
/// would, so an inherited model is validated, not trusted. The `endpoint`
/// knob follows the same ladder: the request's tag, else the caller's own
/// route when the run lands on the caller's model, else the model's seed.
/// Only a request-named tag is validated against the model's endpoints: the
/// caller's own route is one it is already running on.
async fn resolve_model(
    ctx: &RunCtx,
    request: &RunRequest,
    caller: Option<&jinn_core_types::SessionId>,
) -> Result<ModelSelection, RunError> {
    let name = request
        .model
        .clone()
        .or_else(|| inherit_model(ctx, caller))
        .ok_or(RunError::NoModel)?;
    let name = name.trim();
    let resolved = registry_model_name_resolver(&ctx.services.provider_registry)
        .resolve(name)
        .ok_or_else(|| RunError::UnknownModel(name.to_owned()))?;
    validate_endpoint(ctx, &resolved, request.endpoint.as_deref()).await?;
    Ok(ModelSelection::Single(resolved))
}

/// The calling session's model, else the instance's seed model.
fn inherit_model(ctx: &RunCtx, caller: Option<&jinn_core_types::SessionId>) -> Option<String> {
    let guard = ctx.state.read();
    caller
        .and_then(|id| guard.session.get(id))
        .and_then(|session| session.profile().model.last_model())
        .or_else(|| {
            guard
                .frontend
                .app_state
                .last_model
                .as_ref()
                .and_then(ModelSelection::last_model)
        })
        .map(ToOwned::to_owned)
}

/// The calling session's own endpoint route when it was chosen for `model`,
/// else none (the seed decides).
///
/// A route belongs to the model it was chosen on, so a run landing on the
/// caller's model takes it and a run naming another model does not: the
/// caller's route was never chosen for that one.
fn inherit_endpoint(
    ctx: &RunCtx,
    caller: Option<&jinn_core_types::SessionId>,
    model: &ModelSelection,
) -> Option<String> {
    let guard = ctx.state.read();
    caller
        .and_then(|id| guard.session.get(id))
        .and_then(ChatSessionState::held_endpoint_route)
        .filter(|route| route.serves(model))
        .map(|route| route.tag().to_owned())
}

/// The `endpoint` knob is a selector: absent means the model's seed, and
/// present means that tag. A present tag must be one of the model's
/// routing tags, read from the provider's live list — a routing tag is
/// OpenRouter's vocabulary, so there is nothing in config to check it
/// against. A lookup failure is a 400 naming the source, never a silent
/// fall to the seed: the caller asked for a route.
async fn validate_endpoint(
    ctx: &RunCtx,
    model: &str,
    endpoint: Option<&str>,
) -> Result<(), RunError> {
    let Some(tag) = endpoint else {
        return Ok(());
    };
    let known = ctx
        .endpoint_tags(model)
        .await
        .map_err(|why| RunError::EndpointLookup {
            model: model.to_owned(),
            why,
        })?;
    if known.is_empty() {
        return Err(RunError::NoEndpoints {
            model: model.to_owned(),
        });
    }
    if !known.iter().any(|known_tag| known_tag == tag) {
        return Err(RunError::UnknownEndpoint {
            tag: tag.to_owned(),
            model: model.to_owned(),
            known,
        });
    }
    Ok(())
}

/// The run's persona: the request's name if it is in the catalog, else
/// the shipped `empty` one. The empty persona must be in the catalog
/// like any other — it ships in `res/personas/`, so a catalog without
/// it is a broken install, refused here rather than silently swapped.
///
/// The persona must also carry a `<compaction>` block. A blockless one
/// would fall back to the shipped handoff prompt at compaction time — a
/// silent downgrade a run has no user watching to catch — so it is refused
/// by name.
fn resolve_persona(ctx: &RunCtx, request: &RunRequest) -> Result<String, RunError> {
    let name = request
        .persona
        .as_deref()
        .unwrap_or(jinn_remote_msg::EMPTY_PERSONA_NAME);
    let persona = ctx.personas.read().persona(name).cloned();
    match persona {
        Some(persona) if persona.handoff_prompt.is_empty() => {
            Err(RunError::PersonaWithoutCompactionBlock(name.to_owned()))
        }
        Some(_) => Ok(name.to_owned()),
        None => Err(RunError::UnknownPersona(name.to_owned())),
    }
}

/// The run's MCP servers: exactly the request's names, each validated
/// against `[mcp.*]`. An empty set enables none — the configured
/// auto-enabled servers are not a run's default.
fn resolve_mcp(ctx: &RunCtx, request: &RunRequest) -> Result<BTreeSet<String>, RunError> {
    if request.mcp.is_empty() {
        return Ok(BTreeSet::new());
    }
    let configured = ctx
        .config
        .read::<jinn_preferences_config::schemas::mcp::McpServersConfig>();
    let unknown = request
        .mcp
        .iter()
        .find(|name| !configured.0.contains_key(*name));
    match unknown {
        Some(name) => Err(RunError::UnknownMcp(name.to_owned())),
        None => Ok(request.mcp.clone()),
    }
}

/// Stamps the run's resolved cwd and the app paths' home. The cwd is
/// whichever of knob, parent session, or process cwd [`resolve_cwd`]
/// chose; this only writes it.
fn stamp_environment(ctx: &RunCtx, session: &mut ChatSessionState, cwd: MarkedPathBuf<Absolute>) {
    session.set_cwd(cwd);
    session.set_home(ctx.services.paths.home_dir().clone());
}

/// The process cwd as a marked absolute path, or the app home when the
/// process has no readable cwd.
fn process_cwd() -> MarkedPathBuf<Absolute> {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| MarkedPathBuf::<Absolute>::new(cwd).ok())
        .unwrap_or_else(|| jinn_kernel::AppPaths::default().home_dir().clone())
}

/// The `cwd` knob as a marked absolute path. The relative-path rule is
/// the marked-path constructor's own — it refuses anything but an
/// absolute path, so the rule has one source — and existence is one
/// `is_dir`, which covers a missing directory, a file, and a dangling
/// symlink alike. A knob the script asked for by name is refused loudly
/// when it is wrong; a silently-substituted cwd would send `AGENTS.md`
/// discovery and `read` looking in the wrong place.
fn validate_cwd_knob(raw: &str) -> Result<MarkedPathBuf<Absolute>, RunError> {
    let path = MarkedPathBuf::<Absolute>::new(std::path::Path::new(raw)).map_err(|error| {
        RunError::BadCwd {
            path: raw.to_owned(),
            // The marked-path error's own sentence — "path is not
            // absolute" for the relative case, the I/O sentence otherwise.
            reason: error.to_string(),
        }
    })?;
    if !path.as_path().is_dir() {
        return Err(RunError::BadCwd {
            path: raw.to_owned(),
            reason: "no such directory".to_owned(),
        });
    }
    Ok(path)
}

/// The parent session's cwd, read at request time and trusted as-is; the
/// instance's own when the parent names no loaded session.
///
/// `try_session`, never `session`: a hand-set header may name a session
/// that is not loaded, and `session` would panic the instance. Unknown
/// means "no parent", which is the process cwd.
fn parent_cwd(ctx: &RunCtx, parent: &jinn_core_types::SessionId) -> MarkedPathBuf<Absolute> {
    let cwd = ctx
        .state
        .read()
        .try_session(parent)
        .map(|session| session.cwd().clone());
    cwd.unwrap_or_else(process_cwd)
}

/// Where the run is rooted, in priority order: the `cwd` knob when given;
/// else the parent session's cwd, read from the session at request time
/// and trusted as-is; else the instance's own working directory.
///
/// # Errors
///
/// Only the knob can fail — [`RunError::BadCwd`] when it is not an
/// absolute path to an existing directory. The two defaults never fail.
fn resolve_cwd(
    ctx: &RunCtx,
    request: &RunRequest,
    caller: Option<&jinn_core_types::SessionId>,
) -> Result<MarkedPathBuf<Absolute>, RunError> {
    match (&request.cwd, caller) {
        (Some(raw), _) => validate_cwd_knob(raw),
        (None, Some(parent)) => Ok(parent_cwd(ctx, parent)),
        (None, None) => Ok(process_cwd()),
    }
}

/// The title from the prompt's first line, clipped to 40 graphemes so a
/// long first line does not become a one-thousand-column sidebar row.
fn title_from_prompt(prompt: &str) -> String {
    prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(
            || UNTITLED.to_owned(),
            |line| line.graphemes(true).take(40).collect(),
        )
}

/// Inserts the session without making it active, spawns the completion
/// listener, publishes `SessionCreated`, waits for discovery to settle,
/// and dispatches the prompt.
///
/// Insertion precedes publication: every later writer looks the session
/// up by id, and a miss would `get_or_create` a bare session over the
/// real one. The listener precedes publication too: its subscription
/// must exist before any phase change can fire.
///
/// Returns the receiver the caller awaits for the terminal outcome.
pub(crate) async fn dispatch(
    ctx: &RunCtx,
    run: BuiltRun,
) -> (
    jinn_core_types::SessionId,
    tokio::sync::oneshot::Receiver<TurnOutcome>,
) {
    let session_id = run.session.session_id().clone();
    let cwd = run.session.cwd().clone();
    let expected_servers = run.session.enabled_mcp_servers().clone();
    ctx.state
        .with_session(|view| view.session.map().insert(run.session));

    let (completion, receiver) = tokio::sync::oneshot::channel();
    RunCompletionListenerActor::spawn(RunCompletionListenerDeps {
        system: ctx.services.trouper_system.clone(),
        bus: ctx.bus.clone(),
        run_id: session_id.clone(),
        completion,
    });

    ctx.bus
        .publish(SessionCreated {
            session_id: session_id.clone(),
            cwd,
        })
        .await;
    await_discovery_settlement(
        &ctx.services.trouper_system,
        &session_id,
        &expected_servers,
        ctx.settle_budget,
    )
    .await;
    ctx.bus
        .publish(EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user(run.prompt),
            human_typed: false,
        })
        .await;
    (session_id, receiver)
}

/// How the wait ended: the turn's own terminal outcome, or the deadline
/// with whatever the session had produced.
pub(crate) enum Awaited {
    /// The turn ended on its own.
    Completed(TurnOutcome),
    /// The deadline elapsed; the turn was cancelled and the grace
    /// waited. The session's last entry is whatever the run had.
    TimedOut,
    /// The completion listener died without signalling.
    ListenerGone,
}

/// Waits for the run's terminal `TurnCompleted`, up to the request's
/// deadline. At the deadline the turn is cancelled — `false` for the
/// drain flag, since a deadline stop is not ESC-ESC — and a bounded
/// grace follows so the cancel's own settle can be read.
pub(crate) async fn await_turn(
    ctx: &RunCtx,
    session_id: &jinn_core_types::SessionId,
    mut receiver: tokio::sync::oneshot::Receiver<TurnOutcome>,
    timeout: Duration,
) -> Awaited {
    match tokio::time::timeout(timeout, &mut receiver).await {
        Ok(Ok(outcome)) => Awaited::Completed(outcome),
        Ok(Err(_)) => Awaited::ListenerGone,
        Err(_) => {
            ctx.bus
                .publish(CancelTurn {
                    session_id: session_id.clone(),
                    drain_buffers_to_input: false,
                    turn: ctx.services.live_turn_token(session_id),
                })
                .await;
            // The cancel's own settle is the terminal `TurnCompleted` this
            // receiver was already waiting for; give it a bounded chance so
            // the last entry is the settled one, then read whatever is there.
            let _ = tokio::time::timeout(CANCEL_GRACE, receiver).await;
            Awaited::TimedOut
        }
    }
}

/// The outcome as the reply reports it, from the history when the turn
/// ended by a deadline or a lost listener (both read as the session
/// says it ended) and from the event otherwise.
fn outcome_for(awaited: &Awaited, last: Option<&ChatEntry>) -> RunOutcome {
    match awaited {
        Awaited::Completed(TurnOutcome::Succeeded) => RunOutcome::Succeeded,
        Awaited::Completed(TurnOutcome::Error) => RunOutcome::Error,
        Awaited::Completed(TurnOutcome::Canceled) => RunOutcome::Canceled,
        Awaited::Completed(TurnOutcome::RuleIntercepted | TurnOutcome::LoopRetried) => {
            // The listener forwards only terminal outcomes, so this arm
            // is the type-level echo of that rule, not a reachable path.
            RunOutcome::Canceled
        }
        Awaited::TimedOut | Awaited::ListenerGone => match last {
            Some(entry) if matches!(entry.kind, ChatEntryKind::Error(_)) => RunOutcome::Error,
            _ => RunOutcome::Canceled,
        },
    }
}

/// The text as the reply reports it: the last entry's text, or the
/// sentence naming why there is none.
fn text_for(awaited: &Awaited, last: Option<&ChatEntry>) -> String {
    match (awaited, last) {
        (_, Some(entry)) => entry.text(),
        (Awaited::TimedOut, None) => "the run produced no text before its deadline".to_owned(),
        (Awaited::ListenerGone, None) => {
            "the run's completion listener terminated before the turn ended".to_owned()
        }
        (Awaited::Completed(_), None) => "the run ended with no history entry".to_owned(),
    }
}

/// The one composition site for `POST /run`: build → dispatch → await
/// → reply → archive.
///
/// The reply is built before the archive is published, so the archive
/// cannot race the read of the last entry.
///
/// # Errors
///
/// Returns [`RunError`] for every refusal before a session exists; the
/// caller maps it to the HTTP error response.
/// What `handle_run` hands the HTTP layer: the reply body, and whether
/// the run reached its deadline — the one fact the status code needs
/// that the body does not carry unambiguously (a cancel from a surface
/// the user was looking at is also `Canceled`, and is a completed turn).
pub(crate) struct RunReply {
    /// The reply body.
    pub response: RunResponse,
    /// The server's deadline elapsed and the turn was cancelled.
    pub timed_out: bool,
}

pub(crate) async fn handle_run(
    ctx: &RunCtx,
    request: &RunRequest,
    caller: Option<jinn_core_types::SessionId>,
) -> Result<RunReply, RunError> {
    let run = build_session(ctx, request, caller).await?;
    let (session_id, receiver) = dispatch(ctx, run).await;
    let awaited = await_turn(
        ctx,
        &session_id,
        receiver,
        Duration::from_secs(request.effective_timeout_secs()),
    )
    .await;
    let response = {
        let guard = ctx.state.read();
        let last = guard
            .session
            .get(&session_id)
            .and_then(|session| session.history().last().cloned());
        RunResponse {
            text: text_for(&awaited, last.as_ref()),
            outcome: outcome_for(&awaited, last.as_ref()),
            session_id: session_id.to_string(),
        }
    };
    ctx.bus
        .publish(ArchiveSession {
            session_id: session_id.clone(),
        })
        .await;
    Ok(RunReply {
        response,
        timed_out: matches!(awaited, Awaited::TimedOut),
    })
}

impl RunCtx {
    /// Assembles the context from its pieces.
    #[must_use]
    pub fn new(
        state: State,
        config: jinn_config::ConfigLayer,
        services: Services,
        personas: TypedCell<Personas>,
        bus: BusService,
    ) -> Self {
        Self {
            state,
            config,
            services,
            personas,
            bus,
            settle_budget: SETTLE_BUDGET,
            endpoint_lister: None,
        }
    }

    /// Answers "which routing tags can `model` be sent through" from the
    /// injected lister when a test set one, else by asking the model
    /// catalog fetch actor — the one owner of every OpenRouter fetch —
    /// and waiting for its event to name this model. Only OpenRouter
    /// has routing tags: a model on any other backend answers empty
    /// without an ask, the same rule the catalog actor skips blocks by.
    pub(crate) async fn endpoint_tags(&self, model: &str) -> Result<Vec<String>, String> {
        if let Some(lister) = &self.endpoint_lister {
            return lister(model);
        }
        let on_openrouter = self
            .services
            .provider_registry
            .get(&jinn_provider_config::ProviderId::new(model.to_owned()))
            .is_some_and(|row| row.backend == "openrouter");
        if !on_openrouter {
            return Ok(Vec::new());
        }
        ask_catalog_for_endpoints(&self.bus, model).await
    }

    /// A context whose discovery gate closes after `budget` — the test
    /// seam, since a test fabric has no discovery workers to settle it.
    #[must_use]
    pub fn with_settle_budget(mut self, budget: Duration) -> Self {
        self.settle_budget = budget;
        self
    }

    /// The same context over a re-read config layer — what a rebind
    /// hands the rebuilt server, so `/run` builds sessions from the
    /// config the user now has.
    #[must_use]
    pub fn with_config(mut self, config: jinn_config::ConfigLayer) -> Self {
        self.config = config;
        self
    }
}
