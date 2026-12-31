//! The boot list: every slice activation, in one place, in order.
//!
//! This is the file to read to answer "what runs at launch, and in what
//! order". Each entry is one activation call. Adding a slice is one line
//! here.
//!
//! # The three blocks
//!
//! **Block 0 — the cell catalog.** Every slice cell in the workspace is
//! registered by one function, [`jinn_cell_catalog::register_all_cells`].
//! It runs before any slice activates, because every activation below
//! resolves its own cell by slot key — a slice that activated against an
//! unregistered cell would render nothing and panic.
//!
//! **Block 1 — producers.** These three register cells that later
//! activations resolve by slot key. They run first so a consumer can
//! never observe a missing cell.
//!
//! **Block 2 — independents.** Nothing below provides a value another
//! activation reads. Order within the block is free, subject only to the
//! constraints called out inline.
//!
//! # The ordering constraints that are behavioural
//!
//! Six orderings are load-bearing rather than cosmetic:
//!
//! 0. The cell catalog runs before every activation. Not an optimisation:
//!    it is the precondition for the whole list.
//! 1. The dashboard is first, always. Its canvas actor is subscribed to
//!    the actor-census schema, and `subscribe` is the readiness point —
//!    any actor spawned before it would be missing from the census
//!    entirely.
//! 2. Provider-selection precedes boot. Boot's provider-init actor
//!    writes the disk-loaded cache through the cell minted here.
//! 3. MCP-coordinator precedes the `EnvironmentLoaded` publish. That
//!    publish seeds the welcome session, which may publish
//!    `McpEnablementChanged` immediately, and the coordinator's
//!    subscription must already exist.
//! 4. Turn-dispatch, inference, and context-curation precede the
//!    session-actor spawn: those actors' subscriptions must exist before
//!    any dispatch, stream, or `HistoryAppended`.
//! 5. `AllActorsSpawned` is published only after every subscription
//!    above exists, or the readiness signal races the wiring it means to
//!    certify.

use crate::bootstrap::Ctx;

/// Everything the boot list hands back to the `build` sequence.
pub struct Activated {
    /// The boot trio's handles: the env-init ask target and the
    /// main-thread readiness receiver.
    pub boot: jinn_boot::BootHandles,
    /// The discord slice's parked gateway channels and validated config.
    pub discord: jinn_discord::ActivatedDiscord,
}

/// Activates every slice, in boot order.
///
/// Split from the surrounding `build` sequence so the wiring is one
/// readable function rather than one interleaved with state setup and
/// the startup tail.
///
/// # Errors
///
/// Returns an error if a fallible slice activation fails. Callers abort
/// launch: a slice that cannot register its cell is a broken wiring, not
/// a degraded mode to run in.
/// ── Block 1: producers ───────────────────────────────────────────
///
/// These three register cells that later activations read by slot key.
/// They run before the consumers in `activate_all` resolve their cells.
fn activate_producer_slices(ctx: &mut Ctx<'_>) {
    // provides: provider_state_slot
    //   consumed by: jinn_boot (provider-init) below, which reads it from
    //   the registry rather than receiving it from this call
    // provides: provider_picker_slot, endpoint_picker_slot
    //   consumed by: this slice's own pickers, wired just below
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    jinn_provider_selection::activate(&mut ctx.host(), &services_snapshot, state_snapshot);

    // The provider slice's four pickers. `activate` registered their
    // cells; the menus attach their overlay and key rows here. Without
    // these the keys resolve to nothing.
    jinn_provider_selection::activate_picker(&mut ctx.host());
    jinn_provider_selection::activate_decision_picker(&mut ctx.host());
    let provider_picker_cell = ctx.cell::<jinn_provider_selection_msg::ProviderPickerState>(
        &jinn_provider_selection_msg::provider_picker_slot(),
    );
    jinn_provider_selection::activate_provider_picker(&mut ctx.host(), &provider_picker_cell);
    let endpoint_picker_cell = ctx
        .cell::<jinn_provider_selection_msg::endpoint::EndpointPickerState>(
            &jinn_provider_selection_msg::endpoint_picker_slot(),
        );
    jinn_provider_selection::activate_endpoint_picker(&mut ctx.host(), &endpoint_picker_cell);

    // provides: token_cache_slot
    //   consumed by: jinn_session_turn (accumulation gate) and
    //   jinn_context_curation (prune workers), both below
    let state_snapshot = ctx.state().clone();
    jinn_token_count::activate(&mut ctx.host(), state_snapshot);

    // provides: session_picker_slot
    //   consumed by: jinn_session_lifecycle, which attaches the picker's
    //   overlay and keys against the cell this mints
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    jinn_session_store::activate(&mut ctx.host(), &services_snapshot, state_snapshot);
}

/// ── Block 2: independents ───────────────────────────────────────
///
/// Nothing here provides a value another activation reads. Order is free
/// within the block, subject to the constraints noted inline.
///
/// # Errors
///
/// Returns an error if a fallible independent activation fails.
async fn activate_independent_slices(ctx: &mut Ctx<'_>) -> Result<(), ActivateError> {
    // MUST BE FIRST in this block: the census subscription must exist
    // before any other actor spawns. See constraint 1.
    jinn_dashboard::activate(&mut ctx.host())?;

    jinn_scope_focus::activate(&mut ctx.host());
    jinn_chat_log_view::activate(&mut ctx.host());
    // The cwd slice spawns the suggestion actor behind its popup's ghost
    // (same publish-path shape as the chat input's lister below): the
    // subscription must exist before the popup can mint a request, and no
    // scope is reachable until the interactive tail — early enough.
    let services_snapshot = ctx.services().clone();
    jinn_cwd::activate(
        &mut ctx.host(),
        jinn_kernel::common::actor_deps::ActorDeps {
            services: services_snapshot,
        },
    );
    jinn_status_bar::activate(&mut ctx.host());
    jinn_quake_bar::activate(&mut ctx.host());
    // The work-time monitor folds `WorkStateChanged`, which the session actor
    // and the turn coordinator both publish. Ordering is not
    // load-bearing against the two below — they are below — but it must
    // precede the first dispatch, or the opening edge of the first turn is
    // published to no subscriber and that turn is unmeasured.
    jinn_work_time::activate(&mut ctx.host());
    let services_snapshot = ctx.services().clone();
    jinn_citations::activate(&mut ctx.host(), services_snapshot.clone());
    jinn_skills::activate(&mut ctx.host());
    jinn_project::activate(&mut ctx.host());
    // The profile picker reads `jinn.toml` and the active session at open
    // and at each keypress; it owns no actor and subscribes to nothing, so
    // its position carries no ordering constraint. It publishes the model,
    // template, and MCP commands the slices below already handle.
    jinn_profiles::activate(&mut ctx.host());
    // The model-market popup resolves both of its cells from the catalog
    // (registered in Block 0), so nothing here reads what it provides —
    // an independent. Its two actors spawn here too (they read nothing
    // this block mints), and the ordering constraint is one-sided: the
    // subscriptions must exist before anything can open the popup. The
    // popup's only entry is `<leader>so`, bound in the Normal scope, and
    // no scope is reachable until the interactive tail after this block —
    // so spawning here is early enough; anything below that published
    // `FetchModels` would race it.
    jinn_model_market::activate(&mut ctx.host());
    let services_snapshot = ctx.services().clone();
    jinn_model_market::activate_actors(&services_snapshot).await;
    // The workflows picker repaints from `WorkflowsLoaded`, which the
    // session-init discovery worker (activated below) publishes; its
    // subscription must exist first, and nothing below resolves a
    // workflows cell it does not already have from the catalog.
    jinn_workflows::activate(&mut ctx.host());
    // The stream-rule picker lists the assembled ruleset — the same one the
    // matcher enforces — by reading it through the preferences path captured
    // here, and writes through the same path at confirm; its cell came from
    // the catalog. The confirm itself only publishes: the persist actor the
    // activation spawns does the writing (off the key thread) and then asks
    // for the matcher refresh, so the config layer rides along now.
    let prefs_snapshot = ctx.services().paths.preferences_path();
    let config_snapshot = ctx.services().config.clone();
    jinn_stream_rule_picker::activate(&mut ctx.host(), &prefs_snapshot, config_snapshot);
    let state_snapshot = ctx.state().clone();
    jinn_sidebar::activate(&mut ctx.host(), state_snapshot);
    let state_snapshot = ctx.state().clone();
    let services_snapshot = ctx.services().clone();
    // The export actor reads a session the store holds but live state does
    // not (an archived chat), so it takes the store as well as the state.
    jinn_export::activate(&mut ctx.host(), state_snapshot, services_snapshot);
    let state_snapshot = ctx.state().clone();
    let services_snapshot = ctx.services().clone();
    jinn_watchdog::activate(&mut ctx.host(), &state_snapshot, services_snapshot);
    // The bot trigger actor subscribes to `TurnCompleted`. Ordering
    // against turn-dispatch/inference below is not load-bearing: a bot
    // fires on a completed turn, and no turn can complete before dispatch
    // exists, so the trigger actor cannot miss anything by spawning first.
    let state_snapshot = ctx.state().clone();
    let services_snapshot = ctx.services().clone();
    jinn_bot::activate(&mut ctx.host(), state_snapshot, services_snapshot);
    let state_snapshot = ctx.state().clone();
    let services_snapshot = ctx.services().clone();
    let handoff_prompt = ctx.handoff_prompt().to_owned();
    jinn_turn_coordinator::activate(
        &mut ctx.host(),
        state_snapshot,
        services_snapshot,
        handoff_prompt,
    );
    let state_snapshot = ctx.state().clone();
    let services_snapshot = ctx.services().clone();
    jinn_inference::activate(&mut ctx.host(), state_snapshot, services_snapshot.clone());
    // The stream-rules matcher must be installed before the first stream runs,
    // so a turn dispatched after boot is already guarded. Installing it after
    // inference's activation is fine — inference only *resolves* the matcher
    // when a stream starts, not at spawn — but it must precede any dispatch,
    // which the boot tail guarantees. The same activation also spawns the
    // matcher-refresh actor, whose subscription must exist before the picker
    // can confirm a toggle; no confirm can happen before any slice is
    // interactive, so boot order covers it.
    let config_snapshot = ctx.services().config.clone();
    let prefs_snapshot = ctx.services().paths.preferences_path();
    // Can fail the launch: a stream rule's `project` glob that cannot anchor
    // to a working directory (or that the glob engine rejects) would install
    // a matcher that silently never fires the rule, so a bad glob is a boot
    // error, not a warn-and-skip.
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    jinn_stream_rules::activate(
        &mut ctx.host(),
        &config_snapshot,
        &prefs_snapshot,
        &services_snapshot,
        state_snapshot,
    )
    .map_err(ActivateError::StreamRules)?;
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    jinn_session_init::activate(&services_snapshot, state_snapshot)?;

    // The term slice installs its overlay and key rows; its tab-mirrors
    // cell came from the catalog. The interactive-term coordinator that
    // owns the PTYs is spawned below with the MCP coordinator, since both
    // share that lifecycle shape.
    let state_snapshot = ctx.state().clone();
    jinn_term::activate(ctx.services_mut(), &state_snapshot);

    // Tools has no per-activation work: its registry cell came from the
    // catalog. The orchestrator spawn (below) and the picker (next) both
    // read that cell.
    let state_snapshot = ctx.state().clone();
    jinn_tools::activate(ctx.services_mut(), &state_snapshot);

    // The theme slice scans the theme directories and writes the result
    // through the cell the catalog registered; its picker is registered by
    // the same slice, after discovery.
    let services_snapshot = ctx.services().clone();
    jinn_theme_slice::activate(
        &mut ctx.host(),
        &services_snapshot.paths.themes_dir().as_marked_path(),
    );
    jinn_theme_slice::activate_picker(&mut ctx.host());

    // The persona slice scans the persona directories and writes the
    // result through the cell the catalog registered; its picker is
    // registered by the same slice, after discovery. The scanned set is
    // resolved from the personas cell at the `PersonasLoaded` publish,
    // once every actor is spawned.
    let services_snapshot = ctx.services().clone();
    jinn_persona::activate(&mut ctx.host(), &services_snapshot.paths.personas_dir());
    jinn_persona::activate_picker(&mut ctx.host());
    // The persona rescan actor listens for live persona-directory
    // changes and republishes `PersonasLoaded` — the session actor's
    // handler then rewrites the catalog cell and every live session's
    // stored persona. Spawned here, beside the slice it extends, while
    // its publish path is proven (activation publishes through the
    // same event after every subscriber is up).
    jinn_persona::persona_rescan_actor::PersonaRescanActor::spawn(
        &services_snapshot.trouper_system,
        services_snapshot.clone(),
    );
    // The theme rescan actor is the theme twin of the persona one:
    // re-runs the directory scan and re-seeds the shared catalog's
    // theme-entries cell on a resource change. Spawned beside the
    // slice it extends, for the same publish-path reason.
    jinn_theme_slice::theme_rescan_actor::ThemeRescanActor::spawn(
        &services_snapshot.trouper_system,
        services_snapshot.clone(),
    );

    // The chat input spawns the directory-lister actor behind `@path`.
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    jinn_chat_input::activate(
        &mut ctx.host(),
        jinn_kernel::common::actor_deps::ActorDeps {
            services: services_snapshot,
        },
        &state_snapshot,
    );

    // The preferences slice spawns the two persistence actors, which must
    // subscribe before the startup tail can publish `UpdateAppState`.
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    let trouper_system = services_snapshot.trouper_system.clone();
    jinn_preferences::activate(
        &mut ctx.host(),
        &trouper_system,
        services_snapshot,
        state_snapshot,
    );
    Ok(())
}

/// ── The system-level actors ─────────────────────────────────────
///
/// Spawned last: they consume cells the blocks above minted and
/// subscribe to events those actors emit.
///
/// # Errors
///
/// Returns an error if a fallible system-level activation fails.
/// Activates the system-templates slice: the catalog cell every prompt
/// renders through, its picker, and the rescan actor that keeps both live.
/// Runs before the session actor spawns, since that actor resolves the cell.
///
/// # Errors
///
/// Returns an error when the cell catalog did not register either cell.
fn activate_system_templates(ctx: &mut Ctx<'_>) -> Result<(), ActivateError> {
    let services = ctx.services().clone();
    let templates_dir = services.paths.system_templates_dir();
    jinn_system_templates::activate(&mut ctx.host(), &templates_dir)
        .map_err(ActivateError::SystemTemplates)?;
    jinn_system_templates::activate_picker(&mut ctx.host())
        .map_err(ActivateError::SystemTemplates)?;
    let trouper_system = services.trouper_system.clone();
    jinn_system_templates::rescan_actor::SystemTemplatesRescanActor::spawn(
        &trouper_system,
        services,
    );
    Ok(())
}

async fn activate_system_actors(
    ctx: &mut Ctx<'_>,
) -> Result<(jinn_boot::BootHandles, jinn_discord::ActivatedDiscord), ActivateError> {
    // These five have no cells of their own, so they are spawned here
    // rather than inside their owning slice's activation. The order
    // between them is behavioural: see constraints 3 and 4.

    // The boot trio. Receives the provider cell Block 1 minted — read
    // back from the registry by slot key, not handed over by the call
    // above.
    let provider_cell = ctx.cell::<jinn_provider_selection_msg::ProviderCell>(
        &jinn_provider_selection_msg::provider_state_slot(),
    );
    let boot = jinn_boot::install_actors(
        &ctx.services().trouper_system,
        ctx.state().clone(),
        ctx.services(),
        provider_cell,
    );

    // Context assembly: the stateless service plus the context-size actor.
    jinn_context_assembly::install_actors(
        &ctx.services().trouper_system,
        ctx.state().clone(),
        ctx.services(),
    );

    // Context curation: the prune actor. MUST precede the session-actor
    // spawn — see constraint 4. The worker list is built from config at
    // the root because the config layer is the root's.
    let prune_workers = ctx.prune_workers();
    let (state, services) = (ctx.state().clone(), ctx.services().clone());
    jinn_context_curation::activate(&mut ctx.host(), prune_workers, state, services);

    // The session-turn reducer. MUST follow turn-dispatch, inference, and
    // context-curation — see constraint 4.
    jinn_session_turn::activate(&ctx.services().trouper_system, ctx.session_actor_deps());

    // The tool orchestrator. Spawned after the session actor (it consumes
    // `SessionClosed`) and before the MCP coordinator, so MCP tool
    // registrations land in a running orchestrator.
    jinn_tools::ToolOrchestratorActor::spawn(
        &ctx.services().trouper_system,
        jinn_tools::ToolOrchestratorActorDeps {
            deps: jinn_kernel::common::actor_deps::ActorDeps {
                services: ctx.services().clone(),
            },
            state: ctx.state().clone(),
            services: ctx.services().clone(),
            builtin_filter: None,
        },
    );

    // The MCP coordinator. Its cell is registered first so no status or
    // log event can arrive before there is a writer — see constraint 3.
    let mcp_runtime = jinn_mcp_slice::activate_runtime(&ctx.services().slices);
    let mcp_coordinator_path = jinn_mcp_slice::coordinator::McpCoordinatorActor::spawn(
        &ctx.services().trouper_system,
        jinn_mcp_slice::coordinator::McpCoordinatorActorDeps {
            deps: jinn_kernel::common::actor_deps::ActorDeps {
                services: ctx.services().clone(),
            },
            state: ctx.state().clone(),
            runtime: mcp_runtime,
        },
    )
    .await;
    let _ = ctx
        .services()
        .mcp_coordinator
        .set(jinn_mcp_slice::mcp_coordinator_handle(
            ctx.services().trouper_system.clone(),
            mcp_coordinator_path,
        ));

    // The interactive-term coordinator: owns PTY sessions across tool
    // calls. Same lifecycle shape as the MCP coordinator.
    let term_controls = jinn_term_msg::TermControls::default();
    let (term_coordinator_path, _controls) =
        jinn_term::interactive_term_actor::InteractiveTermActor::spawn(
            &ctx.services().trouper_system,
            jinn_term::interactive_term_actor::InteractiveTermActorDeps {
                bus: ctx.services().bus.clone(),
                controls: term_controls.clone(),
                state: ctx.state().clone(),
                config: ctx.services().config.clone(),
                // The shell the pty children run through — the current
                // resolution off the services container (a live reload
                // may have swapped it).
                shell: ctx
                    .services()
                    .shells
                    .read()
                    .bash()
                    .map_or_else(|_| "bash".to_owned(), |shell| shell.program().to_owned()),
            },
        )
        .await;
    let _ = ctx.services().interactive_term.set(std::sync::Arc::new(
        crate::actor_wiring::ActorTermHandle::new(
            ctx.services().trouper_system.clone(),
            term_coordinator_path,
            ctx.services().config.clone(),
        ),
    ));
    let _ = jinn_term_msg::TERM_CONTROLS.set(term_controls);

    install_maintenance_actors(ctx);

    activate_auxiliary_slices(ctx, boot).await
}
/// ── Maintenance actors ──────────────────────────────────────────
///
/// The search-index reindexer, the session pruner, and the session
/// lifecycle slice: background maintenance that must exist before the
/// first turn can run, but that nothing above reads.
fn install_maintenance_actors(ctx: &mut Ctx<'_>) {
    // The search-index maintenance actor: a message-driven reindex state
    // machine. The dashboard learns it exists from the runtime's spawn
    // announcement, not from a publish here.
    let _search_index = jinn_session_store::search_index_actor::SearchIndexActor::spawn(
        &ctx.services().trouper_system,
        jinn_session_store::search_index_actor::SearchIndexActorDeps {
            deps: jinn_kernel::common::actor_deps::ActorDeps {
                services: ctx.services().clone(),
            },
            interval: jinn_session_store::search_index_actor::REINDEX_INTERVAL,
            batch: jinn_session_store::search_index_actor::REINDEX_BATCH,
        },
    );

    // The session prune actor: drains stale session trees in short
    // transactions (sessions idle past the configured
    // `[maintenance]` retention; no section configured = never delete) —
    // one session per tick every two seconds while work is queued, an
    // hourly sweep once drained — handing the freed pages back to the
    // filesystem each tick, and publishing drain progress to its
    // `session-prune` dashboard row. Consumes nothing — its writes land in
    // the store and the bus; no cell, no routes.
    let _session_prune = jinn_session_store::session_prune_actor::SessionPruneActor::spawn(
        &ctx.services().trouper_system,
        jinn_session_store::session_prune_actor::SessionPruneActorDeps {
            deps: jinn_kernel::common::actor_deps::ActorDeps {
                services: ctx.services().clone(),
            },
            initial_delay: jinn_session_store::session_prune_actor::INITIAL_DELAY,
            sweep_interval: jinn_session_store::session_prune_actor::SWEEP_INTERVAL,
            drain_interval: jinn_session_store::session_prune_actor::DRAIN_INTERVAL,
            batch: jinn_session_store::session_prune_actor::PRUNE_BATCH,
        },
    );

    // Session lifecycle: the arg-input overlay plus the actor that runs
    // setup and teardown. The session picker's cell was minted by
    // `jinn_session_store::activate` in Block 1.
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    // The shell scripted commands run under (bash semantics; see
    // `jinn_common::shell`), the current resolution.
    let shell = services_snapshot
        .shells
        .read()
        .bash()
        .map_or_else(|_| "bash".to_owned(), |shell| shell.program().to_owned());
    jinn_session_lifecycle::activate(
        &mut ctx.host(),
        &services_snapshot,
        state_snapshot,
        jinn_session_lifecycle_msg::BuiltinRegistry::new(),
        shell,
    );
    jinn_session_lifecycle::activate_picker(&mut ctx.host());
}

/// ── The remaining auxiliaries ───────────────────────────────────
///
/// Pickers, dormant servers (canvas, remote, applets), discord,
/// dictation, and the config watcher that must be last. Each comment
/// names the constraint its position satisfies.
///
/// # Errors
///
/// Returns an error if a fallible auxiliary activation fails.
/// Binds the loopback control surface at launch.
///
/// The registry entry (pid, port, cwd) must exist before any `jinn remote`
/// client can discover this instance, so the listener comes up eagerly,
/// not lazily like canvas. Consumes nothing — delivery publishes the
/// existing chat-input schemas; `/sessions` reads state at request time.
///
/// # Errors
///
/// Returns an error when the remote slice fails to activate.
async fn activate_remote(ctx: &mut Ctx<'_>) -> Result<(), ActivateError> {
    let config_snapshot = ctx.services().config.clone();
    let services_snapshot = ctx.services().clone();
    let bus_snapshot = ctx.services().bus.clone();
    let state_snapshot = ctx.state().clone();
    let registry_path = ctx.services().paths.remote_instances_path();
    jinn_remote::activate(
        &mut ctx.host(),
        &config_snapshot,
        &services_snapshot,
        bus_snapshot,
        state_snapshot,
        registry_path,
    )
    .await?;
    Ok(())
}

/// Binds the web UI.
///
/// It reads the provider cell and the store and publishes on the bus, so
/// it activates after the producers those depend on. Its bind is
/// fail-fast: a port it cannot take stops launch where the cause is visible.
///
/// # Errors
///
/// Returns an error when the `[webui]` section is unreadable or its bind
/// is taken.
/// Installs the two HTTP listeners that serve the user — the remote
/// control surface and the web UI — with the slate between them.
///
/// Order is behavioural in one place: the slate activates before the web
/// UI because the web UI's `/slate/` routes read the registry the slate
/// actor writes, and the origin slot the web UI fills on bind is the one
/// the slate actor reads on serve. Remote first only because it binds
/// its own port fail-fast, like the web UI does.
async fn activate_listeners(ctx: &mut Ctx<'_>) -> Result<(), ActivateError> {
    activate_canvas(ctx)?;
    activate_remote(ctx).await?;
    let slate_origin = activate_slate(ctx);
    activate_webui2(ctx, &slate_origin).await
}

/// Installs the canvas slice: its dormant serving actor, and the
/// tool-facing handle in the kernel's Services slot.
///
/// Dormant means no listener, no watcher, no filesystem work here —
/// nothing starts until the first `canvas` tool call — so ordering
/// carries no behavioural weight beyond the actor's spawn announcement
/// reaching the dashboard (which any position after Block 0 satisfies).
/// The Tools slice resolves no canvas value; the `canvas` tool reads the
/// handle at dispatch time, long after this returns.
fn activate_canvas(ctx: &mut Ctx<'_>) -> Result<(), ActivateError> {
    let config_snapshot = ctx.services().config.clone();
    let bus_snapshot = ctx.services().bus.clone();
    let canvas_slot = ctx.services().canvas_server.clone();
    jinn_canvas::activate(
        &mut ctx.host(),
        &config_snapshot,
        bus_snapshot,
        &move |handle| {
            let _ = canvas_slot.set(handle);
        },
    )?;
    Ok(())
}

/// Installs the slate slice: its actor, the tool's serve handle, and the
/// registry the web UI's `/slate/` routes read.
///
/// Dormant like canvas — nothing is served until the first `slate` tool
/// call. The returned slot receives the web UI's origin once that
/// listener has bound; a serve before then is refused with a sentence
/// naming the fix, never answered with a URL nothing listens on.
fn activate_slate(ctx: &mut Ctx<'_>) -> std::sync::Arc<std::sync::OnceLock<String>> {
    let handle_slot = ctx.services().slate_server.clone();
    let registry_slot = ctx.services().slate_registry.clone();
    let state_snapshot = ctx.state().clone();
    jinn_slate::activate(
        &mut ctx.host(),
        &state_snapshot,
        &move |handle| {
            let _ = handle_slot.set(handle);
        },
        &move |registry| {
            let _ = registry_slot.set(std::sync::Arc::new(registry));
        },
    )
}

async fn activate_webui2(
    ctx: &mut Ctx<'_>,
    slate_origin: &std::sync::OnceLock<String>,
) -> Result<(), ActivateError> {
    let config_snapshot = ctx.services().config.clone();
    let bus_snapshot = ctx.services().bus.clone();
    let state_snapshot = ctx.state().clone();
    let services_snapshot = ctx.services().clone();
    jinn_webui2::activate(
        &mut ctx.host(),
        &config_snapshot,
        bus_snapshot,
        state_snapshot,
        &services_snapshot,
        slate_origin,
    )
    .await?;
    Ok(())
}

async fn activate_auxiliary_slices(
    ctx: &mut Ctx<'_>,
    boot: jinn_boot::BootHandles,
) -> Result<(jinn_boot::BootHandles, jinn_discord::ActivatedDiscord), ActivateError> {
    // The session picker resolves its cell by slot key: `jinn_store` minted
    // it in Block 1, and the store actor publishes loaded rows into it.
    let session_picker_cell = ctx.cell::<jinn_session_store_msg::SessionPickerState>(
        &jinn_session_store_msg::session_picker_slot(),
    );
    jinn_session_store::activate_session_picker(&mut ctx.host(), &session_picker_cell);
    // The transcript-snapshot picker resolves its cell the same way. Its rows
    // come from the store actor on a published load, so it needs no cell
    // handed in — only the overlay and the `gs` opener wired to the scope.
    jinn_session_store::activate_transcript_snapshot_picker(&mut ctx.host());

    // The remaining picker registrations, grouped with the slices that
    // own them. Each one is separate from its slice's `activate` because
    // it mints a cell that activation seeds its rows from.
    jinn_tools::activate_picker(&mut ctx.host());
    jinn_mcp_slice::activate_picker(&mut ctx.host());

    // The layout worker pool and the actor that ends a session load once
    // the chat log has been measured. Spawned so their subscriptions are
    // live before the first session can be loaded.
    jinn_chat_log_view::kernel_element::install_layout_actors(
        &ctx.services().trouper_system,
        ctx.state().clone(),
    );

    // The canvas is a dormant server like remote and the web UI; its
    // activation travels with theirs.
    activate_listeners(ctx).await?;

    // The discord slice resolves `[discord]` (fail-fast on a malformed
    // section) and parks the gateway channels for the frontend spawn.
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    let discord = jinn_discord::activate(&mut ctx.host(), &services_snapshot, &state_snapshot)?;

    // The dictation slice is an independent: its cells came from the
    // catalog (Block 0), it reads `[dictation]` and the shared state
    // handle, registers the alt-i route row and the meter's render slot,
    // and spawns its lifecycle actor. Nothing below resolves a dictation
    // cell it does not already have; the row needs only the route table
    // composition folds after every activation.
    let config_snapshot = ctx.services().config.clone();
    let state_snapshot = ctx.state().clone();
    let services_snapshot = ctx.services().clone();
    jinn_dictation::activate(
        &mut ctx.host(),
        &state_snapshot,
        &services_snapshot,
        &config_snapshot,
    );

    // The applets slice: saved agent-built artifacts. Reads `[applets] bind`
    // (fatal when malformed — the bind itself is taken as configured),
    // spawns the dormant server actor and the store
    // actor, and wires the `<leader>sa` picker. Dormant like canvas: no
    // listener, no disk IO at activation — the store reads the catalog
    // on the picker's first open, and the server binds on the first
    // open. Nothing below resolves an applets cell, so this position only
    // has to follow Block 0's catalog registration.
    {
        let config_snapshot = ctx.services().config.clone();
        let bus_snapshot = ctx.services().bus.clone();
        let applets_dir = ctx.services().paths.applets_dir();
        // The kiosk profile dir rides with the applets dir: path
        // derivation is composition's job, so the slice never reads
        // AppPaths itself.
        let kiosk_profile_dir = ctx.services().paths.kiosk_profile_dir();
        jinn_applets::activate(
            &mut ctx.host(),
            &config_snapshot,
            &applets_dir,
            &kiosk_profile_dir,
            &bus_snapshot,
        )?;
    }

    // The config-watch slice: the file watcher that feeds the live
    // configuration layer. MUST BE LAST: it activates after every slice
    // whose re-resolution its events trigger (boot's provider actors,
    // the MCP coordinator, canvas/remote/applets binds, discord,
    // dictation), so a settle that lands during startup finds its
    // subscriber already spawned. Its signature ledger is seeded from
    // disk here, so nothing publishes for the launch-time state; a
    // watch-establishment failure degrades to a row note, never an
    // activation error.
    let services_snapshot = ctx.services().clone();
    let state_snapshot = ctx.state().clone();
    jinn_config_watch::activate(&mut ctx.host(), &services_snapshot, &state_snapshot)?;

    Ok((boot, discord))
}

/// Activates every slice, in boot order: the cell catalog, then the
/// producers, then the independents, then the system-level actors.
/// The order is behavioural — each block's comment names the constraint
/// that forces it.
///
/// # Errors
///
/// Returns an error if a fallible slice activation fails. Callers abort
/// launch: a slice that cannot register its cell is a broken wiring, not
/// a degraded mode to run in.
pub async fn activate_all(ctx: &mut Ctx<'_>) -> Result<Activated, ActivateError> {
    // ── Block 0: the cell catalog ────────────────────────────────────
    // Every slice cell, registered in one place. No slice registers its
    // own cell from `activate()` — the activations below all resolve
    // their handles from the registry by slot key, which is why this
    // must run before any of them. See constraint 0.
    jinn_cell_catalog::register_all_cells(&ctx.services().slices);

    // ── Block 1: producers ───────────────────────────────────────────
    // These three register cells that later activations read by slot key.
    // They run before the consumers below resolve their cells.
    activate_producer_slices(ctx);

    // ── Block 2: independents ───────────────────────────────────────
    // Nothing here provides a value another activation reads. Order is
    // free within the block, subject to the constraints noted inline.
    activate_independent_slices(ctx).await?;

    // The template catalog: every prompt renders through it, and the
    // system-level actors below resolve the cell, so it fills first.
    activate_system_templates(ctx)?;

    // ── The system-level actors ─────────────────────────────────────
    // Spawned last: they consume cells the blocks above minted and
    // subscribe to events those actors emit.
    let (boot, discord) = activate_system_actors(ctx).await?;

    Ok(Activated { boot, discord })
}

/// A slice activation that could not complete.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub enum ActivateError {
    /// The dashboard's cell or view slot was already taken.
    #[error(debug)]
    Dashboard(#[from] jinn_dashboard::ActivationError),
    /// The session-init partition set failed to install.
    SessionInit(error_stack::Report<jinn_session_init::SliceActivateError>),
    /// The system-templates catalog or picker cell was not registered.
    /// Fatal: every prompt renders through that catalog, so launch stops
    /// where the cause is visible. The slice's report rides typed.
    SystemTemplates(error_stack::Report<jinn_system_templates::SystemTemplatesActivateError>),
    /// The discord section was present but malformed.
    #[error(debug)]
    Discord(#[from] jinn_config::ConfigSectionError),
    /// The `[canvas]` section failed to read or its bind did not parse.
    /// Fatal: every later `canvas` tool call would refuse with the same
    /// sentence, so launch stops where the cause is visible. The slice's
    /// report rides typed — context chain and source tree intact.
    Canvas(error_stack::Report<jinn_preferences_config::schemas::CanvasBindError>),
    /// The `[remote]` section failed to read, its bind did not parse or
    /// was not loopback, the port was taken, or the registry write
    /// failed. Fatal: an instance nothing can reach defeats the surface
    /// discovery model, so launch stops where the cause is visible. The
    /// slice's report rides typed.
    Remote(error_stack::Report<jinn_remote::RemoteActivationError>),
    /// The `[webui]` section failed to read, its bind did not parse, or
    /// the port was taken. Fatal with the same severity as remote: an
    /// instance whose browser surface cannot bind defeats the slice's
    /// whole purpose, so launch stops where the cause is visible. The
    /// slice's report rides typed.
    WebUi2(error_stack::Report<jinn_webui2::WebUi2ActivationError>),
    /// The `[applets]` section failed to read or its bind was malformed.
    /// Fatal with the same severity as canvas: every
    /// later picker open would refuse with the same sentence, so launch
    /// stops where the cause is visible. The slice's report rides typed.
    Applets(error_stack::Report<jinn_applets::AppletsActivateError>),
    /// The config-watch actor could not spawn (trouper registration
    /// failed). A watch failure is *not* this error — that degrades to a
    /// row note — but an actor that cannot register is a broken wiring.
    ConfigWatch(error_stack::Report<trouper::registry::RegistryError>),
    /// A producer slice's cell was absent when a consumer resolved it.
    ///
    /// The three producers in Block 1 register these cells, so a missing
    /// one means the boot list's ordering was violated — a wiring bug, not
    /// a runtime condition.
    #[error(debug)]
    MissingCell(&'static str),
    /// A stream rule's `project` glob could not anchor to a working
    /// directory, or the glob engine rejected it.
    ///
    /// Deliberately fatal: the glob would compile and then never fire, so
    /// the report names the rule, the pattern, and the fix, and the launch
    /// stops rather than arming a matcher that can never match.
    #[error(debug)]
    StreamRules(error_stack::Report<jinn_stream_rules::matcher::ProjectGlobError>),
}

// The typed-report variants convert via plain `From`, so every call
// site propagates with `?` and the slice's report rides verbatim —
// context chain, attachments, and source tree intact (never flattened
// into a rendered string, which a `{report:?}` smash would escape into
// literal `\u{1b}` soup at the final print). wherror's `#[from]`
// cannot generate these: its generated `source()` needs the field to
// implement `std::error::Error`, and error-stack's `Report<C>`
// deliberately does not (`StreamRules` above is the same shape).
impl From<error_stack::Report<jinn_session_init::SliceActivateError>> for ActivateError {
    fn from(report: error_stack::Report<jinn_session_init::SliceActivateError>) -> Self {
        Self::SessionInit(report)
    }
}

impl From<error_stack::Report<jinn_preferences_config::schemas::CanvasBindError>>
    for ActivateError
{
    fn from(
        report: error_stack::Report<jinn_preferences_config::schemas::CanvasBindError>,
    ) -> Self {
        Self::Canvas(report)
    }
}

impl From<error_stack::Report<jinn_remote::RemoteActivationError>> for ActivateError {
    fn from(report: error_stack::Report<jinn_remote::RemoteActivationError>) -> Self {
        Self::Remote(report)
    }
}

impl From<error_stack::Report<jinn_webui2::WebUi2ActivationError>> for ActivateError {
    fn from(report: error_stack::Report<jinn_webui2::WebUi2ActivationError>) -> Self {
        Self::WebUi2(report)
    }
}

impl From<error_stack::Report<jinn_applets::AppletsActivateError>> for ActivateError {
    fn from(report: error_stack::Report<jinn_applets::AppletsActivateError>) -> Self {
        Self::Applets(report)
    }
}

impl From<error_stack::Report<trouper::registry::RegistryError>> for ActivateError {
    fn from(report: error_stack::Report<trouper::registry::RegistryError>) -> Self {
        Self::ConfigWatch(report)
    }
}
