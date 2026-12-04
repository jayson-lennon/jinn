//! System-templates rescan actor tests.
//!
//! Every test drives the real bus through `TestHarness`: the actor is
//! spawned the way composition spawns it, `ResourcesChanged` is published
//! the way the config-watch slice publishes it, and the assertion reads what
//! the session actor's own `SystemTemplatesLoaded` handler consumes.
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test module, panics are acceptable"
)]
use std::time::Duration;

use jinn_boot_msg::ResourcesChanged;
use jinn_kernel::Services;
use jinn_slices::route::BusMessage;
use jinn_system_templates_msg::SystemTemplatesLoaded;
use jinn_testutil::bus_harness::Recorder;
use jinn_testutil::bus_harness::TestHarness;
use jinn_testutil::temp::tempdir;
use marked_path::MarkedPathAccess as _;

use crate::rescan_actor::SystemTemplatesRescanActor;

/// The bus round-trip budget.
const SETTLE_BUDGET: Duration = Duration::from_millis(2_000);

/// A harness with the actor spawned over a temp templates dir.
struct RescanFixture {
    harness: TestHarness,
    services: Services,
    /// The dir the actor's services resolve to.
    templates_dir: marked_path::MarkedPathBuf<marked_path::Absolute>,
    _temp: jinn_testutil::temp::JinnTempDir,
}

impl RescanFixture {
    async fn new() -> Self {
        let temp = tempdir();
        let harness = TestHarness::new().await;
        let services = jinn_kernel::TestServices::builder()
            .paths(jinn_kernel::common::app_paths::AppPaths::new_in(
                &temp.path.as_marked_path(),
            ))
            .with_bus(harness.bus())
            .build();
        let templates_dir = services.paths.system_templates_dir();
        Self {
            harness,
            services,
            templates_dir,
            _temp: temp,
        }
    }

    /// Spawns the rescan actor the way composition does.
    fn spawn_actor(&self) {
        SystemTemplatesRescanActor::spawn(self.harness.system(), self.services.clone());
    }

    async fn recorder_of<M>(&self) -> Recorder<M>
    where
        M: BusMessage
            + trouper::schema::Schema
            + serde::Serialize
            + serde::de::DeserializeOwned
            + Clone
            + Send
            + Sync
            + trouper::envelope::PayloadValue
            + 'static,
    {
        self.harness.spawn_recorder::<M>().await
    }

    /// Writes one template file into the watched dir, with frontmatter
    /// naming it `name`.
    fn write_template(&self, name: &str, body: &str) {
        std::fs::create_dir_all(self.templates_dir.as_path()).expect("templates dir creates");
        std::fs::write(
            self.templates_dir
                .join(format!("{name}.j2"))
                .expect("name join keeps the base absolute"),
            format!("+++\nname = \"{name}\"\ndescription = \"{name}\"\n+++\n{body}"),
        )
        .expect("template file writes");
    }
}

#[rstest::rstest]
#[tokio::test]
async fn a_resources_changed_event_republishes_the_scanned_catalog() {
    // Given a templates dir holding one file and a spawned rescan actor.
    let fixture = RescanFixture::new().await;
    let loaded = fixture.recorder_of::<SystemTemplatesLoaded>().await;
    fixture.write_template("_mine", "{{ persona }}");
    fixture.spawn_actor();

    // When ResourcesChanged lands (published by the config-watch slice).
    fixture.harness.publish(ResourcesChanged).await;

    // Then the actor republishes SystemTemplatesLoaded with the fresh scan.
    let events = jinn_testutil::wait::await_messages(&loaded, 1, SETTLE_BUDGET).await;
    assert_eq!(events.len(), 1, "the rescan republished the catalog");
    let event = events.first().expect("the republished catalog event");
    assert_eq!(event.error, None);
    let [template] = <Vec<jinn_system_templates_msg::SystemTemplate> as TryInto<
        [jinn_system_templates_msg::SystemTemplate; 1],
    >>::try_into(event.templates.clone())
    .expect("one template file was scanned");
    assert_eq!(template.name, "_mine");
}

#[rstest::rstest]
#[tokio::test]
async fn a_template_added_after_boot_appears_in_the_republished_catalog() {
    // Given a spawned rescan actor over an empty dir.
    let fixture = RescanFixture::new().await;
    let loaded = fixture.recorder_of::<SystemTemplatesLoaded>().await;
    fixture.spawn_actor();

    // When a template is written to disk and a resource change lands.
    fixture.write_template("_added_later", "{{ cwd }}");
    fixture.harness.publish(ResourcesChanged).await;

    // Then the republished catalog carries it — no restart needed.
    let events = jinn_testutil::wait::await_messages(&loaded, 1, SETTLE_BUDGET).await;
    let event = events.first().expect("the republished catalog event");
    let names: Vec<&str> = event.templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["_added_later"],
        "the new template rides the rescan"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_self_editing_template_added_to_disk_is_detected_on_rescan() {
    // Given a spawned rescan actor over an empty dir.
    let fixture = RescanFixture::new().await;
    let loaded = fixture.recorder_of::<SystemTemplatesLoaded>().await;
    fixture.spawn_actor();

    // When a template that renders the self-edit slot appears and the
    // resource change lands.
    fixture.write_template("_edits", "{% if self_edit %}{{ self_edit }}{% endif %}");
    fixture.harness.publish(ResourcesChanged).await;

    // Then the rescanned entry is flagged self-editing — detection runs on
    // the rescan, not only at boot.
    let events = jinn_testutil::wait::await_messages(&loaded, 1, SETTLE_BUDGET).await;
    let event = events.first().expect("the republished catalog event");
    let template = event
        .templates
        .iter()
        .find(|t| t.name == "_edits")
        .expect("the new template rides the rescan");
    assert!(
        template.self_edit,
        "the self-edit slot renders, so self_edit is set"
    );
}
