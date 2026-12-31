//! The quake bar actor — the log writer on trouper.
//!
//! A [`ServiceActor`] (stateless side-effectful fold, no journaling).
//! It subscribes to `SubmitQuakeBarCommand` broadcasts and appends
//! each to the slice cell's log. The cell handle cannot ride the
//! runtime's JSON start args, so it is injected through the builder's
//! [`init_with`](trouper::builder::ServiceBuilder::init_with)
//! override.

use trouper::actor::ActorPath;
use trouper::actor::{MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

use jinn_slices::TypedCell;

use crate::command::SubmitQuakeBarCommand;
use jinn_quake_bar_msg::QuakeBarState;

/// The quake bar actor on the actor runtime.
///
/// The single consumer of [`SubmitQuakeBarCommand`]; the only writer
/// of the log field of the slice cell.
pub struct QuakeBarActor {
    /// The slice cell (the one write handle, shared by clone).
    cell: TypedCell<QuakeBarState>,
}

impl ServiceActor for QuakeBarActor {
    // Never invoked: the spawn helper injects the cell via `init_with`,
    // and the trait-required signature has nothing to await.
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        async {}.await;
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec).attach(
                "QuakeBarActor is spawned via init_with; start requires the typed cell",
            ),
        )
    }
}

impl MsgHandler<SubmitQuakeBarCommand> for QuakeBarActor {
    async fn handle(&mut self, msg: &SubmitQuakeBarCommand, _ctx: &mut MsgCtx<'_>) {
        self.apply_submit(msg);
    }
}

impl QuakeBarActor {
    /// Spawns the actor at `quake-bar` and subscribes it to the
    /// quake-bar topic.
    ///
    /// A successful [`ActorSystem::subscribe`] is the ordering guarantee:
    /// the topic cursor is registered, so every later publish reaches
    /// the actor's inbox.
    /// # Panics
    ///
    /// Panics if the topic subscription fails — a broken actor system;
    /// the activation ordering relies on the cursor being registered.
    pub fn spawn(system: &ActorSystem, cell: &TypedCell<QuakeBarState>) -> ActorPath {
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(ActorPath::new("quake-bar"))
            .init_with({
                let cell = cell.clone();
                move || Box::pin(async move { Ok(Self { cell }) })
            })
            .handles::<SubmitQuakeBarCommand>()
            .start()
    }

    /// Appends the submitted text to the command log.
    fn apply_submit(&self, msg: &SubmitQuakeBarCommand) {
        self.cell.update(|s| s.log.push(msg.text.clone()));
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

    use crate::command::SubmitQuakeBarCommand;
    use jinn_quake_bar_msg::QuakeBarState;
    use jinn_quake_bar_msg::quake_bar_slot;
    use jinn_slices::Slices;

    use super::QuakeBarActor;

    /// Polls `check` until it passes or the bounded retry budget runs out.

    #[rstest::rstest]
    #[test]
    fn submit_command_appends_text_to_log() {
        // Given a quake bar actor over its slice cell.
        let slices = Slices::new();
        let cell = slices
            .register(quake_bar_slot(), QuakeBarState::default())
            .expect("fresh registry");
        let actor = QuakeBarActor { cell: cell.clone() };

        // When applying a SubmitQuakeBarCommand.
        actor.apply_submit(&SubmitQuakeBarCommand {
            text: "hello".to_owned(),
        });

        // Then the text appears in the command log.
        let guard = cell.read();
        assert_eq!(guard.log.len(), 1);
        assert_eq!(guard.log.visible_lines(5), &["hello".to_owned()]);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn topic_published_submit_command_reaches_cell_log_through_fabric() {
        // Given a fabric with the quake bar actor subscribed.
        let fabric = jinn_testutil::TestFabric::new();
        let slices = Slices::new();
        let cell = slices
            .register(quake_bar_slot(), QuakeBarState::default())
            .expect("fresh registry");
        QuakeBarActor::spawn(fabric.system(), &cell);

        // When a SubmitQuakeBarCommand envelope lands on the topic.
        fabric
            .send_to_topic(SubmitQuakeBarCommand {
                text: "hello".to_owned(),
            })
            .await;

        // Then the command reaches the cell log through the fabric.
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(2), || {
            cell.read().log.len() == 1
        })
        .await;
        let guard = cell.read();
        assert_eq!(guard.log.visible_lines(5), &["hello".to_owned()]);
    }
}
