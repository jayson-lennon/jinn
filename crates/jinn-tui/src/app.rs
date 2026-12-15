//! Main application state and per-frame rendering.

mod builder;
mod signals;

use std::mem;

use crossterm::event::{MouseButton, MouseEventKind};
use derive_more::Debug;
use jinn_kernel::AppCore;
use jinn_kernel::AppUiRegistry;
use jinn_kernel::IntentHandler;
use jinn_kernel::{FocusScope, KernelIntent};
use ratatui::Frame;
use ratatui_which_key::{CrosstermKeymapExt as _, WhichKeyState};

use crate::clipboard_writer;
use crate::config::TuiConfig;
use crate::msg::Msg;
use crate::render;
use crate::scope::Scope;
use crate::selection::{SelectableRects, SelectionState};
use crate::suspend::{Suspend, SuspendAction};
use crate::{AppStatus, MsgHandler};

pub use builder::TuiAppBuilder;

/// Type alias for the which-key state parameterized for jinn.
pub type WhichKeyInstance =
    WhichKeyState<jinn_kernel::KeyEvent, Scope, KernelIntent, crate::keymap::KeyCategory>;

/// Top-level application state and event loop.
#[derive(Debug)]
pub struct TuiApp {
    /// Application core (state, message channel).
    pub core: AppCore,
    /// Runtime services.
    #[debug(skip)]
    pub services: jinn_kernel::Services,
    /// UI element registry.
    pub ui_registry: AppUiRegistry,
    /// Message channel for the event loop.
    pub events: MsgHandler,
    /// Which-key keybinding system state.
    #[debug(skip)]
    pub which_key: WhichKeyInstance,
    /// Deferred suspend action queue (e.g., for external editor).
    pub suspend: Suspend,
    /// Background event thread. Set by [`run`](crate::run::run).
    #[debug(skip)]
    pub event_thread: Option<crate::msg::handler::EventThreadGuard>,
    /// Current application lifecycle status.
    pub status: AppStatus,
    /// Mouse text selection state.
    pub selection: SelectionState,
    /// Selectable screen regions, rebuilt each frame during rendering.
    pub selectable_rects: SelectableRects,
    /// Set to `true` when a selection is finalized and the selected text
    /// should be copied to the system clipboard during the next render.
    pub pending_clipboard: bool,
    /// The clipboard writer both copy paths delegate to (signal drain and
    /// selection flush). Production holds the arboard writer; tests swap
    /// in a fake-backed writer to observe writes and hints deterministically.
    pub clipboard_writer: clipboard_writer::ClipboardWriter,
    /// TUI configuration (mouse capture, etc.).
    pub config: TuiConfig,
}

impl TuiApp {
    /// Create a test builder with sensible defaults.
    pub fn test_builder() -> builder::TuiAppBuilder {
        builder::TuiAppBuilder::default()
    }

    /// Processes a single message.
    pub fn handle_msg(&mut self, msg: Msg) {
        match msg {
            // A frame is owed. Nothing to handle here: the main loop draws,
            // and the frame itself runs the one liveness check that used to
            // ride the periodic tick (see `render::render`).
            Msg::Redraw => {}
            Msg::Input(event) => {
                // Sync scope from state before processing key.
                // This ensures the which-key scope matches the actual scope stack,
                // which is important when the initial scope differs from Normal
                // (e.g., app starts in Input mode).
                {
                    let state = self.core.state.read();
                    let scope = scope_for_focus(&state.frontend.scope());
                    drop(state);
                    self.which_key.set_scope(scope);
                }
                match event {
                    crossterm::event::Event::Key(key) => {
                        if key.kind != crossterm::event::KeyEventKind::Press {
                            return;
                        }
                        let Some(protocol_key) = crate::convert::from_crossterm(key) else {
                            tracing::debug!(
                                crossterm_code = ?key.code,
                                crossterm_mods = ?key.modifiers,
                                "key converted to None"
                            );
                            return;
                        };
                        tracing::trace!(
                            key = ?protocol_key.key,
                            mods = ?protocol_key.modifiers,
                            scope = ?self.which_key.scope(),
                            "key event received"
                        );

                        let intent_opt = crate::keymap_gen::handle_key_with_shift_fallback(
                            &mut self.which_key,
                            protocol_key,
                        );
                        let Some(intent) = intent_opt else {
                            // The key fed the which-key sequence instead of
                            // resolving to an intent, so the handler never
                            // saw it and could not dismiss the prompt itself.
                            self.dismiss_prompt_for_unresolved_key();
                            return;
                        };

                        self.route_intent(intent);
                    }
                    crossterm::event::Event::Mouse(mouse) => {
                        // Pointer motion changes nothing, so it writes
                        // nothing either — not even the prompt dismissal
                        // below. The poll loop drops it before it gets here;
                        // this is the same rule for any other caller, so the
                        // app is a no-op on motion whoever hands it in.
                        if matches!(mouse.kind, MouseEventKind::Moved) {
                            return;
                        }
                        // Selection handling - intercept before keymap
                        // (only when mouse capture is enabled).
                        if self.config.mouse_selection && self.handle_selection_mouse(mouse) {
                            return; // consumed by selection
                        }
                        // Fall through to keymap for scroll, etc.
                        let scope = self.which_key.scope().clone();
                        let intent_opt = self
                            .which_key
                            .keymap()
                            .mouse_handler()
                            .and_then(|h| h(mouse, &scope));
                        let Some(intent) = intent_opt else {
                            // The event resolved to no intent — the same gap a
                            // key that feeds the which-key sequence leaves.
                            self.dismiss_prompt_for_unresolved_key();
                            return;
                        };
                        self.route_intent(intent);
                    }
                    crossterm::event::Event::Paste(text) => {
                        // A bracketed paste carries bytes and nothing else:
                        // which surface claims it is the kernel's call, made
                        // against the focused scope. The scope named here is
                        // a placeholder the kernel's paste branch replaces,
                        // so this platform layer names no slice.
                        self.route_intent(jinn_kernel::KernelIntent::Dynamic(
                            jinn_slices::DynamicIntent::with_bytes(
                                jinn_chat_input_msg::chat_input_scope(),
                                jinn_chat_input_msg::PASTE_TEXT_ACTION,
                                "paste text",
                                text.into_bytes(),
                            ),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Handles mouse events for text selection. Returns `true` if the event was consumed.
    fn handle_selection_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(bounds) = self
                    .selectable_rects
                    .find_for_position(mouse.column, mouse.row)
                {
                    self.selection = SelectionState::start_drag(mouse.column, mouse.row, bounds);
                    return true;
                }
                false
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.selection.is_active() {
                    self.selection =
                        mem::take(&mut self.selection).update_focus(mouse.column, mouse.row);
                    return true;
                }
                false
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.selection.is_active() {
                    self.selection = mem::take(&mut self.selection).finalize();
                    self.pending_clipboard = true;
                    return true;
                }
                false
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if self.selection.is_active() {
                    self.selection = mem::take(&mut self.selection).cancel();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Dismisses a confirmation prompt that an input consumed before it
    /// became an intent.
    ///
    /// Most keystrokes resolve to an intent, and [`IntentHandler::handle`]
    /// dismisses every armed prompt on its own. These mint none: opening a
    /// which-key sequence returns a branch, continuing one matches a nested
    /// branch, and a key that matches nothing pending closes the popup — all
    /// of which return `None`. The event loop returns on that `None`, so the
    /// handler never runs and a prompt armed beforehand would sit on screen
    /// advertising a confirmation the user has moved on from.
    ///
    /// The mouse arm reaches this too, for an event no scope binds — a
    /// scroll where nothing scrolls. Every event that arrives here is the
    /// user acting on the terminal, so this dismisses unconditionally.
    /// Pointer motion never reaches it: it is the one input that is never
    /// the user acting on jinn, so the poll loop drops it and the mouse arm
    /// returns before this.
    pub(super) fn dismiss_prompt_for_unresolved_key(&self) {
        self.core.state.write().frontend.cancel_stream_prompt = false;
    }

    /// Routes an intent through the [`IntentHandler`] and handles TUI signals.
    ///
    /// 1. Acquires the state write lock and calls [`IntentHandler::handle`].
    /// 2. Collects TUI signals, commands, and mode from the result.
    /// 3. Drops the write lock.
    /// 4. Sends commands to the core channel.
    /// 5. Handles TUI signals (which-key toggle, editor, pinned pane, etc.).
    /// 6. Updates the keymap scope based on the new mode.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "public entry point consumed inside via IntentHandler::handle"
    )]
    pub fn route_intent(&mut self, intent: KernelIntent) {
        // Step 1-3: Handle intent, collect results, release lock.
        let (messages, signals) = {
            let mut state = self.core.state.write();

            let result = IntentHandler::handle(
                &intent,
                &mut state,
                &self.services.slices,
                &self.services.key_routes,
                &self.services.config,
            );

            // Cancel selection when mode changes away from Picker.
            if matches!(intent, KernelIntent::NormalEscape) {
                self.selection = mem::take(&mut self.selection).cancel();
            }

            // Collect signals before releasing lock.
            let signals = signals::TuiSignalsSnapshot::from_state(&state);
            (result.messages, signals)
        };

        // Send bus closures via bridge.
        for closure in messages {
            let _ = self.core.bridge.send(closure);
        }

        // Step 6: Handle TUI signals.
        if signals.toggle_whichkey {
            self.which_key.toggle();
        }
        if signals.edit_requested {
            let initial_content = self
                .core
                .state
                .read()
                .active_session()
                .with_input(|i| i.text().to_owned(), String::new);
            self.suspend.request(SuspendAction::Edit {
                initial_content,
                on_result: Box::new(|result| result),
            });
        }
        if let Some(root) = signals.change_cwd_requested {
            let search_root = match root {
                jinn_kernel::protocol::CwdRoot::Session => {
                    self.core.state.read().active_session().cwd().to_owned()
                }
                jinn_kernel::protocol::CwdRoot::Home => {
                    jinn_kernel::AppPaths::default().home_dir().clone()
                }
            };
            self.suspend
                .request(SuspendAction::ChangeCwd { search_root });
        }
        if let Some(request) = signals.yank_text {
            // The writer owns the clipboard: it writes on a detached
            // thread and raises the copied/could-not-copy hint from that
            // thread, only after the write resolves.
            self.clipboard_writer
                .write_async(request, &self.services.slices);
        }

        // Step 6: Update scope based on new focus.
        let state_read = self.core.state.read();
        let new_scope = scope_for_focus(&state_read.frontend.scope());
        drop(state_read);
        self.which_key.set_scope(new_scope.clone());
    }

    /// Renders the application for a single frame.
    pub fn render(&mut self, frame: &mut Frame<'_>) {
        render::render(self, frame);
    }
}

/// Returns the keymap scope corresponding to the given focus scope.
pub fn scope_for_focus(focus: &jinn_slices::FocusScope) -> Scope {
    match focus {
        // A `Picker` focus scope is a legacy name that no longer resolves:
        // every picker pushes a dynamic slice scope instead. Normal is the
        // honest fallback for a saved scope that predates the migration.
        // A saved scope predating the picker migration. Kept as an explicit
        // fallback rather than deleted: persisted sessions still name it.
        #[expect(
            clippy::match_same_arms,
            reason = "the Input arm below has the same body by design; see the comment"
        )]
        FocusScope::Picker { .. } => Scope::Normal,
        FocusScope::Input => Scope::Input,
        // Dynamic slice scopes pass their identity through unchanged.
        FocusScope::Dynamic(id) => Scope::Dynamic(id.clone()),

        FocusScope::Normal => Scope::Normal,
    }
}
