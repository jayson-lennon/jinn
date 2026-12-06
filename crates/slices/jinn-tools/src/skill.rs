//! Skill built-in tool - loads a skill's content into the conversation context
//! as a pinned ToolResult that the model sees inline at load time and on every
//! subsequent turn (the entry is pinned with `PinPosition::Relative`, which
//! survives compaction).

use crate::tool_types::ToolContext;
use crate::tool_types::unprefixed_failure;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult, ToolResultPinPosition};
use jinn_skills::frontmatter::strip_frontmatter;
use jinn_skills_msg::Skill;
use jinn_skills_msg::loaded_body::loaded_skill_body;

use super::BoxedToolFuture;

/// Returns the tool definition for the `skill` built-in tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "skill".to_owned(),
        description: "Load a skill's content by name. The skill body is returned in this tool result and pinned in the conversation history for the rest of the conversation; a skill that is already loaded returns \"already loaded\" rather than reloading."
            .to_owned(),
        prompt_snippet: None,
        prompt_guidelines: vec![
            "The following skills provide specialized instructions for specific tasks.".to_owned(),
            "Use the skill tool to load a skill's file when the task matches its description.".to_owned(),
            "Skills marked loaded='true' are already in context as a pinned tool result — do not call the skill tool for them.".to_owned(),
            "Skills bundle reference materials in spec-standard scripts/, references/, and assets/ directories beside SKILL.md. Each skill's <base_dir> holds that directory's absolute path; resolve any relative path in a skill body against it.".to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "The name of the skill to load (from the available skills list)"
                }
            },
            "required": ["name"]
        }),
        server_tool_type: None,
    }
}

/// Why a skill could not be resolved from the session's discovered set.
///
/// Variants carry everything the model needs in their message: the tool
/// boundary renders a failure as tool-result prose, and a `Report`'s
/// `Display` prints only the outermost context.
#[derive(Debug, wherror::Error)]
pub enum SkillResolveError {
    /// No application state in the tool context.
    #[error("cannot resolve skill '{name}': no state available")]
    NoState {
        /// The requested skill's name.
        name: String,
    },
    /// No session id in the tool context.
    #[error("cannot resolve skill '{name}': no session in context")]
    NoSession {
        /// The requested skill's name.
        name: String,
    },
    /// The calling session is absent from state.
    #[error("cannot resolve skill '{name}': session not found")]
    SessionNotFound {
        /// The requested skill's name.
        name: String,
    },
    /// The skill exists somewhere but this session never discovered it.
    #[error(
        "skill '{name}' was not discovered for this session. It may have been \
             removed or never scanned."
    )]
    NotDiscovered {
        /// The requested skill's name.
        name: String,
    },
}

/// Resolves a skill from the session's discovered set.
///
/// This avoids re-deriving the path from the global skills dir, which would
/// break for project-local skills.
///
/// # Errors
///
/// Returns [`SkillResolveError`] when state/session is unavailable or the
/// skill was not discovered for this session.
fn resolve_skill(
    ctx: &ToolContext,
    name: &str,
) -> Result<Skill, error_stack::Report<SkillResolveError>> {
    use error_stack::IntoReport as _;

    let name = name.to_owned();
    let Some(state) = ctx.state.as_ref() else {
        return Err(SkillResolveError::NoState { name }.into_report());
    };
    let Some(session_id) = ctx.session_id.as_ref() else {
        return Err(SkillResolveError::NoSession { name }.into_report());
    };
    let guard = state.read();
    let Some(session) = guard.session.get(session_id) else {
        return Err(SkillResolveError::SessionNotFound { name }.into_report());
    };
    session
        .discovered_skills()
        .iter()
        .find(|s| s.name == name)
        .cloned()
        .ok_or_else(|| SkillResolveError::NotDiscovered { name }.into_report())
}

/// Executes the `skill` built-in tool.
///
/// Reads the skill's SKILL.md file, strips YAML frontmatter, and returns the
/// skill body wrapped in a `<skill>` XML element as the ToolResult content.
/// The ToolResult is pinned with `PinPosition::Relative` so it persists at its
/// original position in history through compaction.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    Box::pin(async move {
        let name = match parse_args(&call.arguments) {
            Ok(n) => n,
            Err(e) => return unprefixed_failure(&call, format!("failed to parse arguments: {e}")),
        };

        if name.is_empty() {
            return unprefixed_failure(&call, "skill name must not be empty");
        }

        // Reject skills the session's filter withholds.
        if let (Some(state), Some(session_id)) = (ctx.state.as_ref(), &ctx.session_id) {
            let guard = state.read();
            if let Some(session) = guard.session.get(session_id)
                && !session.is_skill_enabled(&name)
            {
                return unprefixed_failure(
                    &call,
                    // The message names the filter, not the picker: under an
                    // allow-mode filter there is no per-skill toggle to flip,
                    // so telling the model to open the picker would send it to
                    // a control that cannot change this outcome.
                    format!(
                        "skill '{name}' is withheld by this session's filter; \
                         it is not available, so do not retry it or look for an alias"
                    ),
                );
            }
        }

        // Idempotency: refuse to re-load if a pinned ToolResult for this skill already exists.
        if let (Some(state), Some(session_id)) = (ctx.state.as_ref(), &ctx.session_id) {
            let guard = state.read();
            if let Some(session) = guard.session.get(session_id)
                && session.loaded_skills().contains(&name)
            {
                return unprefixed_failure(
                    &call,
                    format!(
                        "skill '{name}' is already loaded; its content is in context as a pinned tool result"
                    ),
                );
            }
        }

        // Resolve the skill from the session's discovered set rather than
        // re-deriving it from the global dir. This makes project-local skills loadable
        // and fails clearly if the skill was not discovered for this session.
        let skill = match resolve_skill(&ctx, &name) {
            Ok(s) => s,
            Err(report) => {
                return unprefixed_failure(&call, report.to_string());
            }
        };

        match load_skill_result(&call.id, &call.name, &skill).await {
            Ok(result) => result,
            Err(report) => unprefixed_failure(&call, report.to_string()),
        }
    })
}

/// Why a resolved skill could not be loaded into history.
#[derive(Debug, wherror::Error)]
pub enum SkillLoadError {
    /// The skill's `SKILL.md` could not be read. The io error rides as an
    /// attachment, printed by the report's `Display`.
    #[error("failed to read skill '{path}'")]
    Read {
        /// The skill file's path, as the tool's failure has always quoted it.
        path: String,
    },
}

/// Reads a resolved skill and builds the `ToolResult` the `skill` tool
/// answers with: the frontmatter-stripped body wrapped in a `<skill>`
/// element, pinned so it survives compaction.
///
/// The one builder both callers share — the tool itself, and a
/// `user_prompt_submit` hook's `load_skills` reply — so a hook-loaded
/// skill lands in history in exactly the tool's shape.
///
/// # Errors
///
/// Returns [`SkillLoadError::Read`] when the skill's file cannot be read.
pub async fn load_skill_result(
    tool_call_id: &jinn_core_types::ToolCallId,
    tool_name: &str,
    skill: &Skill,
) -> Result<ToolResult, error_stack::Report<SkillLoadError>> {
    let path = skill.file_path.to_string();
    let content = tokio::fs::read_to_string(&skill.file_path)
        .await
        .map_err(|error| {
            error_stack::Report::new(SkillLoadError::Read { path })
                .attach(format!("read error: {error}"))
        })?;

    let body = strip_frontmatter(&content);
    let xml = loaded_skill_body(
        &skill.name,
        &skill.file_path.to_string(),
        &skill.base_dir.to_string(),
        &body,
    );

    Ok(ToolResult {
        tool_call_id: tool_call_id.clone(),
        name: tool_name.to_owned(),
        content: xml,
        success: true,
        full_content: None,
        truncation: None,
        pin_position: Some(ToolResultPinPosition::Relative),
        attachments: Vec::new(),
    })
}

fn parse_args(raw: &str) -> Result<String, serde_json::Error> {
    let v: serde_json::Value = serde_json::from_str(raw)?;
    let name = v
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    Ok(name)
}

// #[cfg(test)]
#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        clippy::string_slice,
        reason = "test code"
    )]
    use super::*;
    use jinn_core_types::{NameFilter, SessionId};
    use jinn_kernel::common::app_state::AppState;
    use jinn_kernel::common::state::State;
    use marked_path::{Absolute, MarkedPathBuf};

    /// A context whose cwd is a real, existing scratch directory owned by the
    /// calling test.
    fn test_ctx(cwd: &MarkedPathBuf<Absolute>) -> ToolContext {
        ToolContext {
            turn: crate::tool_types::test_turn(),
            cwd: cwd.clone(),
            config: jinn_config::testutil::config_layer(""),
            shells: jinn_common::shell::ShellsService::default(),
            timeout: None,
            state: None,
            session_id: None,
            remote_port: None,
            app_paths: jinn_kernel::common::app_paths::AppPaths::default(),
            bus: None,
            max_output_lines: None,
            max_output_bytes: None,

            dispatched_at: jiff::Timestamp::now(),
            mcp_coordinator: None,
            canvas_server: None,
            interactive_term: None,
            decision: None,
            task_spawns: None,
            session_store: None,
            trouper_system: None,
            model_name_resolver: None,
        }
    }

    /// Builds a `skill` call for the named skill.
    fn skill_call(name: &str) -> ToolCall {
        ToolCall {
            id: "call_1".into(),
            name: "skill".into(),
            arguments: serde_json::json!({ "name": name }).to_string(),
        }
    }

    /// A session created in the store, its id, a context bound to it, and the
    /// scratch directory backing the context's cwd. The directory is returned
    /// so the caller keeps it alive: it is deleted on drop.
    fn session_ctx() -> (State, SessionId, ToolContext, jinn_testutil::JinnTempDir) {
        let dir = jinn_testutil::tempdir();
        let state = State::new(AppState::default());
        let session_id = SessionId::new();
        {
            let mut guard = state.write();
            guard.session_mut_or_create(&session_id);
        }
        let ctx = ToolContext {
            state: Some(state.clone()),
            session_id: Some(session_id.clone()),
            ..test_ctx(&dir.path)
        };
        (state, session_id, ctx, dir)
    }

    /// A temp dir holding a project-local `<name>/SKILL.md`, the session
    /// that discovered it, and a context bound to that session. The skill's
    /// `base_dir`/`file_path` live OUTSIDE any global skills dir.
    fn project_skill(
        name: &str,
        description: &str,
        body: &str,
    ) -> (jinn_testutil::JinnTempDir, State, SessionId, ToolContext) {
        let (state, session_id, ctx, tmp) = session_ctx();
        let skill_dir = tmp
            .path
            .join_all([".agents", "skills", name])
            .expect("temp root joins a bare name");
        std::fs::create_dir_all(&skill_dir).expect("create skill dir");
        let skill_file = skill_dir
            .join("SKILL.md")
            .expect("temp root joins a bare name");
        std::fs::write(
            &skill_file,
            format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n"),
        )
        .expect("write skill");

        {
            let mut guard = state.write();
            let session = guard.session_mut_or_create(&session_id);
            session.set_discovered_skills(vec![jinn_skills_msg::Skill {
                name: name.to_owned(),
                description: description.to_owned(),
                body: String::new(),
                file_path: skill_file,
                base_dir: skill_dir,
                source: jinn_skills_msg::SkillSource::Project {
                    dir: tmp.path.clone(),
                },
            }]);
        }
        (tmp, state, session_id, ctx)
    }

    /// Pushes a pinned successful `skill` ToolResult naming `skill_name`, so
    /// the session reads as already having that skill loaded. `location` is
    /// interpolated into the seeded XML; the idempotency check matches on the
    /// skill name only.
    fn seed_loaded_skill(
        state: &State,
        session_id: &SessionId,
        skill_name: &str,
        location: &MarkedPathBuf<Absolute>,
    ) {
        use jinn_kernel::protocol::ToolResultStatus;
        use jinn_kernel::protocol::{ChatEntry, PinPosition};

        let mut guard = state.write();
        let session = guard.session_mut_or_create(session_id);
        let location = location.to_string();
        let seeded_xml =
            format!("<skill name=\"{skill_name}\" location=\"{location}\">\nbody\n</skill>");
        let mut entry = ChatEntry::tool_result(
            "seeded_call_id",
            "skill",
            seeded_xml,
            ToolResultStatus::Success,
        );
        entry.pin_position = Some(PinPosition::Relative);
        session.push_entry(entry);
    }

    #[rstest::rstest]
    fn definition_has_correct_name() {
        // Given the skill tool definition.
        let def = definition();

        // When reading the definition's name.
        // Then the name is "skill".
        assert_eq!(def.name, "skill");
    }

    #[rstest::rstest]
    fn definition_requires_name_parameter() {
        // Given the skill tool definition.
        let def = definition();

        // When reading the schema's required list.
        // Then the parameters require "name".
        let required = def
            .parameters
            .get("required")
            .expect("should have required");
        assert!(
            required
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("name"))
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_error_for_nonexistent_skill() {
        // Given a call for a skill that was never discovered for this session.
        let (_state, _session_id, ctx, _dir) = session_ctx();
        let call = skill_call("nonexistent-skill-xyz");

        // When executing.
        let result = execute(call, ctx).await;

        // Then the result indicates failure with a clear not-discovered message.
        assert!(!result.success);
        assert!(
            result.content.contains("was not discovered"),
            "should mention not-discovered, got: {}",
            result.content
        );
    }
    #[rstest::rstest]
    #[tokio::test]
    async fn execute_loads_project_local_skill_from_discovered_file_path() {
        // Given a project-local skill whose file_path is NOT under the global
        // skills dir. Pre-fix, execute() would re-derive the path from the global
        // dir and fail. Post-fix, it resolves from the session's discovered set.
        let (tmp, _state, _session_id, ctx) =
            project_skill("proj-skill", "a project skill", "project body");
        let skill_dir = tmp
            .path
            .join_all([".agents", "skills", "proj-skill"])
            .expect("temp root joins a bare name");
        let call = skill_call("proj-skill");

        // When executing.
        let result = execute(call, ctx).await;

        // Then the project-local skill loads successfully, reading from the
        // discovered file_path (outside the global dir).
        assert!(
            result.success,
            "project-local skill should load, got: {}",
            result.content
        );
        assert!(
            result.content.contains("project body"),
            "tool result should contain the project skill body, got: {}",
            &result.content[..result.content.len().min(120)]
        );
        assert!(
            result
                .content
                .contains(&format!("Base directory: {skill_dir}")),
            "tool result header should carry the project skill's base_dir, got: {}",
            &result.content[..result.content.len().min(200)]
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_result_header_carries_base_dir() {
        // Given a project-local skill seeded with a distinct base_dir.
        let (tmp, _state, _session_id, ctx) = project_skill("header-skill", "d", "body");
        let skill_dir = tmp
            .path
            .join_all([".agents", "skills", "header-skill"])
            .expect("temp root joins a bare name");
        let call = skill_call("header-skill");

        // When executing.
        let result = execute(call, ctx).await;

        // Then the successful result's Base directory header equals the seeded base_dir.
        assert!(
            result.success,
            "load should succeed, got: {}",
            result.content
        );
        assert!(
            result
                .content
                .contains(&format!("Base directory: {skill_dir}")),
            "header should carry the seeded base_dir verbatim, got: {}",
            result.content
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_error_on_empty_name() {
        // Given a call with empty name.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_1".into(),
            name: "skill".into(),
            arguments: serde_json::json!({"name": ""}).to_string(),
        };

        // When executing.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the result indicates failure.
        assert!(!result.success);
        assert!(result.content.contains("must not be empty"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_error_on_bad_json() {
        // Given a call with invalid JSON.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_1".into(),
            name: "skill".into(),
            arguments: "not json".to_owned(),
        };

        // When executing.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the result indicates failure.
        assert!(!result.success);
        assert!(result.content.contains("failed to parse arguments"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_skill_body_in_tool_result() {
        // Given a skill file in the real skills dir (best-effort).
        let (_state, _session_id, ctx, _dir) = session_ctx();
        let call = skill_call("phased-task-loop");

        // When executing.
        let result = execute(call, ctx).await;

        // Then if the skill exists, the tool result contains the body wrapped in <skill> XML, pinned Relative.
        if result.success {
            assert!(
                result
                    .content
                    .starts_with("<skill name=\"phased-task-loop\""),
                "tool result should contain the skill body in <skill> XML, got: {}",
                &result.content[..result.content.len().min(80)]
            );
            // And the Base directory header sits on the line immediately after
            // the opening <skill> tag, before the body.
            assert!(
                result.content.contains("\nBase directory: "),
                "header should follow the opening <skill> tag, got: {}",
                &result.content[..result.content.len().min(160)]
            );
            assert_eq!(
                result.pin_position,
                Some(ToolResultPinPosition::Relative),
                "tool result should be pinned Relative"
            );
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_already_loaded_for_duplicate_load() {
        // Given a session that already has a pinned ToolResult from the `skill` tool
        // for "phased-task-loop" (matches the body-in-ToolResult shape).
        let (state, session_id, ctx, dir) = session_ctx();
        seed_loaded_skill(&state, &session_id, "phased-task-loop", &dir.path);
        let call = skill_call("phased-task-loop");

        // When executing.
        let result = execute(call, ctx).await;

        // Then the result indicates failure with the "already loaded" message,
        // no new pin position, and no file is read.
        assert!(
            !result.success,
            "second load should fail when skill is already loaded"
        );
        assert!(
            result.content.contains("already loaded"),
            "tool result should mention already-loaded state, got: {}",
            result.content
        );
        assert_eq!(
            result.pin_position, None,
            "already-loaded rejection should not pin anything"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_loads_different_skill_when_other_already_loaded() {
        // Given a session that already has a pinned ToolResult for "rust-programming".
        let (state, session_id, ctx, dir) = session_ctx();
        seed_loaded_skill(&state, &session_id, "rust-programming", &dir.path);
        let call = skill_call("phased-task-loop");

        // When executing.
        let result = execute(call, ctx).await;

        // Then if the requested skill file exists, the load succeeds and returns
        // the body in <skill> XML with Relative pin (idempotency did not reject
        // because the name differs from the already-loaded skill).
        if result.success {
            assert!(
                result
                    .content
                    .starts_with("<skill name=\"phased-task-loop\""),
                "different-name load should succeed with body in <skill> XML, got: {}",
                &result.content[..result.content.len().min(80)]
            );
            assert_eq!(
                result.pin_position,
                Some(ToolResultPinPosition::Relative),
                "successful different-name load should pin Relative"
            );
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_error_for_a_withheld_skill() {
        use jinn_core_types::SessionId;
        use jinn_kernel::common::app_state::AppState;
        use jinn_kernel::common::state::State;

        // Given a session whose filter withholds "web-coder".
        let dir = jinn_testutil::tempdir();
        let state = State::new(AppState::default());
        let session_id = SessionId::new();
        {
            let mut guard = state.write();
            let session = guard.session_mut_or_create(&session_id);
            session.set_skill_filter(Some(NameFilter::deny(["web-coder".to_owned()])));
        }

        let call = ToolCall {
            id: "call_1".into(),
            name: "skill".into(),
            arguments: serde_json::json!({"name": "web-coder"}).to_string(),
        };

        let ctx = ToolContext {
            state: Some(state),
            session_id: Some(session_id),
            ..test_ctx(&dir.path)
        };

        // When executing.
        let result = execute(call, ctx).await;

        // Then the result fails, and says the filter withheld it.
        assert!(!result.success);
        assert!(
            result.content.contains("withheld"),
            "the refusal must name the filter as the reason; got: {:?}",
            result.content
        );
    }

    /// A message pointing at the skill picker would be wrong under an
    /// allow-mode filter: there is no per-skill toggle there that could change
    /// this outcome, so the model would be sent to a control that cannot help.
    #[rstest::rstest]
    #[tokio::test]
    async fn an_allow_filter_refusal_does_not_point_at_the_skill_picker() {
        use jinn_core_types::SessionId;
        use jinn_kernel::common::app_state::AppState;
        use jinn_kernel::common::state::State;

        // Given a session permitted one skill, not this one.
        let dir = jinn_testutil::tempdir();
        let state = State::new(AppState::default());
        let session_id = SessionId::new();
        {
            let mut guard = state.write();
            guard
                .session_mut_or_create(&session_id)
                .set_skill_filter(Some(NameFilter {
                    mode: jinn_core_types::FilterMode::Allow,
                    names: ["scream".to_owned()].into_iter().collect(),
                }));
        }

        let call = ToolCall {
            id: "call_1".into(),
            name: "skill".to_owned(),
            arguments: serde_json::json!({"name": "web-coder"}).to_string(),
        };

        let ctx = ToolContext {
            state: Some(state),
            session_id: Some(session_id),
            ..test_ctx(&dir.path)
        };

        // When executing.
        let result = execute(call, ctx).await;

        // Then the load is refused, and the message names no picker.
        assert!(!result.success);
        assert!(
            !result.content.contains("<leader>sk"),
            "an allow-mode refusal must not send the model to the picker; got: {:?}",
            result.content
        );
    }
}

#[cfg(test)]
mod guidance_tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    fn description() -> String {
        definition().description
    }

    #[rstest::rstest]
    fn description_is_the_contract() {
        // Given the tool's definition.
        // When reading the description.
        // Then none of the when-to-use rules live there.
        let d = description();
        for rule in ["Use this tool when", "Do not call this tool if"] {
            assert!(!d.contains(rule), "description still carries {rule:?}: {d}");
        }
    }

    #[rstest::rstest]
    fn guidelines_lead_with_the_intro() {
        // Given the tool's definition.
        // When reading the first guideline.
        // Then it is the "what skills are" sentence.
        let gs = definition().prompt_guidelines;
        let first = gs.first().expect("skill tool carries guidelines");
        assert!(
            first.starts_with("The following skills provide specialized instructions"),
            "{gs:?}"
        );
    }

    #[rstest::rstest]
    #[case("Use the skill tool to load a skill's file")]
    #[case("Skills marked loaded='true'")]
    #[case("<base_dir>")]
    fn guidelines_hold_each_intro_sentence(#[case] rule: &str) {
        // Given the tool's definition.
        // When reading the guidelines.
        // Then each intro sentence appears exactly once.
        let n = definition()
            .prompt_guidelines
            .iter()
            .filter(|g| g.contains(rule))
            .count();
        assert_eq!(n, 1, "{rule:?} appears {n} times");
    }
}
