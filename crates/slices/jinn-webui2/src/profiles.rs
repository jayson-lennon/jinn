//! The profile picker's server side: the handlers behind its four client
//! messages.
//!
//! Parity source: the terminal's `<leader>sP` picker (`jinn-profiles`). A
//! save, a load, and a delete are the contract crate's own capture, apply,
//! and store — the same functions the picker's routes call — so the two
//! surfaces cannot drift. This module adds no rule of its own: it reads the
//! session and the tool registry off the state, hands them to those
//! functions, and publishes what the apply returns.
//!
//! A load publishes the model and template switches and the MCP set the
//! shared apply returns, then persists with `MarkSessionInteracted` — each a
//! typed publish on the bus, in the order the terminal's bridge delivers
//! them.
//!
//! Every handler answers with one `ProfileResult`: an empty message when the
//! request stood, otherwise the sentence saying why it did not, and the rows
//! as they stand. The refusal is carried there rather than as an `error`
//! frame because it belongs to the surface that asked — the name prompt
//! shows a save's — and that surface must be able to tell its own answer
//! from any other error on the page.

use std::collections::BTreeSet;

use jinn_kernel::common::actor_deps::BusPublish as _;
use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_profiles_msg::{ApplyRefusal, LoadMessages, capture, store};
use jinn_webui2_msg::{ProfileResultBody, ProfileRowBody, ProfileRowsBody, ServerMsg, TextRunBody};

use crate::{outbound::OutboundHandle, protocol::Reply};

/// The request names a profile result is stamped with.
const LOAD: &str = "load";
const SAVE: &str = "save";
const DELETE: &str = "delete";

/// What went wrong with a profile request, as the surface that asked
/// shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Refusal {
    /// The name was empty or whitespace, so there is nothing to save under.
    BlankName,
    /// The session's model is the no-provider placeholder, so it has no
    /// configuration worth saving.
    NoModel,
    /// No saved profile carries that name.
    Unknown(String),
    /// The entry is missing its model, persona, or system template.
    Incomplete(String),
    /// The saved profiles could not be read, so writing them back would
    /// replace them with nothing.
    Unreadable,
    /// The document could not be written.
    Unwritable,
}

impl Refusal {
    /// The sentence the surface shows.
    fn message(&self) -> String {
        match self {
            Self::BlankName => "the profile needs a name".to_owned(),
            Self::NoModel => "this session has no model to save — pick a model first".to_owned(),
            Self::Unknown(name) => format!("no saved profile named {name:?}"),
            Self::Incomplete(name) => {
                format!("profile {name:?} is missing its model, persona, or system template")
            }
            Self::Unreadable => {
                "the saved profiles in jinn.toml could not be read — nothing was written".to_owned()
            }
            Self::Unwritable => "jinn.toml could not be written — nothing was saved".to_owned(),
        }
    }
}

/// The profile picker's rows for a filter.
///
/// Every profile `jinn.toml` holds, in its own order, with the one the
/// active session was last loaded from marked. The filter is the shared
/// fuzzy one the other pickers use.
pub fn rows(out: &OutboundHandle, filter: &str) -> Reply {
    Reply::one(ServerMsg::ProfileRows(rows_body(out, filter)))
}

/// Loads the profile called `name` onto the active session.
///
/// The terminal picker's `<enter>`: the entry is looked up in the saved
/// list (the offered set is the accepted set), the shared apply writes the
/// session, and the commands it returns are published in order. A profile
/// missing one of its three keys is refused with nothing written — said,
/// where the terminal is silently a no-op, because the page has no log.
pub async fn load(out: &OutboundHandle, name: &str) -> Reply {
    let Some(entry) = store::read(out.config())
        .unwrap_or_default()
        .into_iter()
        .find(|entry| entry.name == name)
    else {
        return refused(out, LOAD, &Refusal::Unknown(name.to_owned()));
    };
    let Some(applied) = apply_entry(out, &entry) else {
        return refused(out, LOAD, &Refusal::Unknown(name.to_owned()));
    };
    let (messages, session_id, blockless) = match applied {
        Ok(applied) => applied,
        Err(refusal) => return refused(out, LOAD, &refusal),
    };
    out.publish(messages.model_switch).await;
    out.publish(messages.template_switch).await;
    out.publish(messages.mcp_enablement).await;
    out.publish(messages.persist).await;

    // A block-less persona's warning was appended to the history by the
    // apply, and nothing pushes an idle-time append to the page: the reply
    // is its only delivery path, as it is for the persona picker.
    let mut reply = stood(out, LOAD);
    if blockless {
        reply
            .frames
            .extend(crate::actions::last_n_upserts(out.state(), &session_id, 1));
    }
    reply
}

/// Saves the active session's settings as a profile called `name`.
///
/// The terminal picker's `<c-s>`: the session's settings are read from
/// memory, the entry is added to the saved list or replaces its namesake,
/// and the whole list is written back. A session on the no-provider
/// placeholder is refused, and an unreadable list is refused rather than
/// replaced.
pub fn save(out: &OutboundHandle, name: &str) -> Reply {
    let name = name.trim();
    if name.is_empty() {
        return refused(out, SAVE, &Refusal::BlankName);
    }
    let Some(mut carried) = store::read(out.config()) else {
        return refused(out, SAVE, &Refusal::Unreadable);
    };
    let entry = {
        let guard = out.state().read();
        let session = guard.session.active_session();
        if capture::refusal_for(session).is_some() {
            return refused(out, SAVE, &Refusal::NoModel);
        }
        let tool_names = guard.tool_registry().map_or_default(|registry| {
            registry
                .read()
                .tools_for_session(session.session_id())
                .into_iter()
                .map(|definition| definition.name)
                .collect::<BTreeSet<_>>()
        });
        let source = capture::CaptureSource {
            session,
            tool_names,
            skill_names: capture::skill_names_for(session),
        };
        let Ok(captured) = capture::capture(&source) else {
            return refused(out, SAVE, &Refusal::NoModel);
        };
        ProfileEntryConfig {
            name: name.to_owned(),
            ..captured
        }
    };
    carried.retain(|saved| saved.name != entry.name);
    carried.push(entry);
    if store::save(out.config(), &carried).is_err() {
        return refused(out, SAVE, &Refusal::Unwritable);
    }
    stood(out, SAVE)
}

/// Deletes the profile called `name`.
///
/// The terminal picker's `<c-d>`, with no confirmation. The rest of the
/// list is carried through unchanged. A profile the active session names
/// stays named: the label is what was loaded, not what still exists.
pub fn delete(out: &OutboundHandle, name: &str) -> Reply {
    let Some(mut carried) = store::read(out.config()) else {
        return refused(out, DELETE, &Refusal::Unreadable);
    };
    let Some(index) = carried.iter().position(|saved| saved.name == name) else {
        return refused(out, DELETE, &Refusal::Unknown(name.to_owned()));
    };
    carried.remove(index);
    if store::delete(out.config(), &carried).is_err() {
        return refused(out, DELETE, &Refusal::Unwritable);
    }
    stood(out, DELETE)
}

/// Runs the shared apply for `entry` on the active session, and says
/// whether its persona carried a `<compaction>` block.
///
/// `None` when there is no active session. On a refused entry nothing has
/// been written; the refusal is the `Err` and the caller answers the page.
fn apply_entry(
    out: &OutboundHandle,
    entry: &ProfileEntryConfig,
) -> Option<Result<(LoadMessages, jinn_core_types::SessionId, bool), Refusal>> {
    let mut guard = out.state().write();
    let session_id = guard.session.active_session_id().clone();
    let persona = entry.persona_name.clone().unwrap_or_default();
    let blockless = out
        .personas_cell()
        .read()
        .persona(&persona)
        .is_some_and(|persona| persona.handoff_prompt.is_empty());
    let session = guard.session.get_mut(&session_id)?;
    Some(
        jinn_profiles_msg::apply::apply_to_active(session, entry, blockless)
            .map(|messages| (messages, session_id, blockless))
            .map_err(|refusal| refusal_for_profile(&refusal, &entry.name)),
    )
}

/// The picker's rows as they stand right now, in `filter`.
fn rows_body(out: &OutboundHandle, filter: &str) -> ProfileRowsBody {
    let entries = store::read(out.config()).unwrap_or_default();
    let active = out
        .state()
        .read()
        .session
        .active_session()
        .profile_name()
        .map(ToOwned::to_owned);
    ProfileRowsBody {
        filter: filter.to_owned(),
        rows: profile_row_bodies(&entries, active.as_deref(), filter),
    }
}

/// The answer to a request that stood: no message, and the rows that stand.
fn stood(out: &OutboundHandle, request: &str) -> Reply {
    answered(out, request, String::new())
}

/// The answer to a refused request: the reason, and the rows unchanged.
fn refused(out: &OutboundHandle, request: &str, refusal: &Refusal) -> Reply {
    answered(out, request, refusal.message())
}

/// The one answer builder: which request, its message, and the rows.
fn answered(out: &OutboundHandle, request: &str, message: String) -> Reply {
    let rows = rows_body(out, "");
    Reply::one(ServerMsg::ProfileResult(ProfileResultBody {
        request: request.to_owned(),
        message,
        filter: rows.filter,
        rows: rows.rows,
    }))
}

/// The shared apply's refusal as the page's, for the profile `name` that
/// was refused.
///
/// Every variant is named, so one added to the shared apply later fails to
/// build here until it has its sentence.
fn refusal_for_profile(refusal: &ApplyRefusal, name: &str) -> Refusal {
    match refusal {
        ApplyRefusal::Incomplete => Refusal::Incomplete(name.to_owned()),
    }
}

/// The saved profiles as wire rows, filtered by name.
fn profile_row_bodies(
    entries: &[ProfileEntryConfig],
    active: Option<&str>,
    filter: &str,
) -> Vec<ProfileRowBody> {
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    if filter.is_empty() {
        return names
            .into_iter()
            .map(|name| {
                profile_row(
                    name,
                    active,
                    vec![TextRunBody {
                        text: name.to_owned(),
                        matched: false,
                    }],
                )
            })
            .collect();
    }
    jinn_selection_widget::fuzzy_filter(&names, filter)
        .into_iter()
        .filter_map(|hit| {
            // A hit's index is into `names`, so a row is produced only for
            // one that is still there.
            let name = names.get(hit.index).copied()?;
            let segments = jinn_selection_widget::split_matched_runs(name, &hit.match_indices);
            let runs = segments
                .into_iter()
                .map(|run| TextRunBody {
                    text: run.text,
                    matched: run.matched,
                })
                .collect();
            Some(profile_row(name, active, runs))
        })
        .collect()
}

/// One profile's row.
fn profile_row(name: &str, active: Option<&str>, name_runs: Vec<TextRunBody>) -> ProfileRowBody {
    ProfileRowBody {
        name: name.to_owned(),
        is_active: active == Some(name),
        name_runs,
    }
}
