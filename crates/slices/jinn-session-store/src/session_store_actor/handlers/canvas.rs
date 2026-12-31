//! The canvas binding: which HTML artifact a session's canvas page serves.
//!
//! The binding is a durable per-session value in the session's blob map —
//! written through this actor because it is the session map's only writer,
//! and persisted by the same whole-session save every other live mutation
//! rides. The `canvas` tool's actor asks for a binding to be set or cleared
//! here, and re-reads the blob when the session next becomes active, so a
//! page served once is served again without a second tool call.

use jinn_kernel::common::actor_deps::BusPublish;
use jinn_session_store_msg::{SESSION_CANVAS_BLOB_KEY, SessionCanvasChanged, SetSessionCanvas};

use crate::session_store_actor::SessionStoreActor;

impl SessionStoreActor {
    /// Applies one binding change: mirror it into the in-memory session
    /// when one exists, persist, and announce the change.
    ///
    /// A session not in the map has nothing to mirror into and nothing to
    /// persist — a binding for a session that is not loaded is dropped, and
    /// the announcement says so by not going out.
    pub(crate) async fn handle_set_session_canvas(&self, payload: &SetSessionCanvas) {
        let mirrored = self.state.with_session(|view| {
            let Some(session) = view.session.map().get_mut(&payload.session_id) else {
                return false;
            };
            let blobs = session.blobs_mut();
            match &payload.artifact {
                Some(artifact) => {
                    blobs.insert(
                        SESSION_CANVAS_BLOB_KEY.to_owned(),
                        serde_json::json!({ "artifact": artifact }),
                    );
                }
                None => {
                    blobs.remove(SESSION_CANVAS_BLOB_KEY);
                }
            }
            true
        });
        if !mirrored {
            return;
        }
        self.save_active_session(&payload.session_id).await;
        self.publish(SessionCanvasChanged {
            session_id: payload.session_id.clone(),
            artifact: payload.artifact.clone(),
        })
        .await;
    }
}
