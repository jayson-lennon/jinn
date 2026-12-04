//! Tool prompt context builder - renders each tool's guidance in its own
//! labeled block, followed by the reserved-argument conventions.
//!
//! Each tool can carry [`prompt_guidelines`](jinn_core_types::ToolDefinition::prompt_guidelines):
//! behavioral rules about when and how to use it. This module renders every
//! tool that has them as one `<tool_guidance name="...">` block, so the
//! model never has to infer which tool a rule belongs to. A tool's contract —
//! what it does, what it returns, what each parameter means — rides in its
//! schema `description` in `tools[]` and is not repeated here;
//! [`prompt_snippet`](jinn_core_types::ToolDefinition::prompt_snippet) is not
//! rendered. The reserved arguments (`max_duration_secs`, `dump_to_path`)
//! belong to no single tool — the dispatcher peeks the first from every call
//! and the injector adds the second to every schema — so they stay in one
//! section of their own.

use std::collections::BTreeMap;

use jinn_core_types::ToolDefinition;

/// The one-line `dump_to_path` schema property injected into every mirrored
/// tool definition. Jinn cannot edit an MCP server's schema text, so the
/// reserved argument is added where jinn mirrors every definition — the one
/// chokepoint all schemas pass through. Compact on purpose: this line rides
/// on every published tool, so the heavy imperative wording lives in the
/// once-paid reserved-arguments block instead.
const DUMP_TO_PATH_PROPERTY: &str = "Optional — omit the field entirely unless you \
want this call's full result written to disk; the in-context response then becomes a \
short pointer + preview. It is not a flag and not a discard sink — either spelling is \
rejected before the tool runs.";

/// The built-in tools that do not honor `dump_to_path`, so its property is
/// withheld from their schemas rather than advertised and ignored.
///
/// The interactive-terminal tools are self-managed: the dispatcher runs them
/// bare, and the dump intercept lives only on the dispatcher-timed path. A
/// rendered screen is a few hundred tokens the model can write itself.
const DUMP_TO_PATH_EXEMPT_TOOLS: [&str; 3] = [
    "interactive_term",
    "interactive_term_send",
    "interactive_term_kill",
];

/// Adds the reserved `dump_to_path` property to a definition's schema.
///
/// Applied to *copies* at the mirror points (builtin announce, actor-provided
/// registration) — the stored definitions are the dispatch source of truth
/// and are never mutated in place. Definitions whose `parameters` is not a
/// JSON object pass through unchanged, as do the tools in
/// [`DUMP_TO_PATH_EXEMPT_TOOLS`], which ignore the argument.
#[must_use]
pub fn with_reserved_arguments(mut definition: ToolDefinition) -> ToolDefinition {
    if DUMP_TO_PATH_EXEMPT_TOOLS.contains(&definition.name.as_str()) {
        return definition;
    }
    let Some(properties) = definition
        .parameters
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return definition;
    };
    properties.insert(
        jinn_core_types::tool_types::DUMP_TO_PATH_ARG.to_owned(),
        serde_json::json!({ "type": "string", "description": DUMP_TO_PATH_PROPERTY }),
    );
    definition
}

/// Builds the tool context block for the system prompt.
///
/// One `<tool_guidance name="...">` block per tool with guidelines, in name
/// order, each body one guideline per line; then the reserved-argument
/// section. Returns `None` when no tool has guidelines — the reserved
/// section alone is not worth a block, matching the empty-catalog case.
#[must_use]
pub fn build_tool_context_block(tools: &BTreeMap<String, ToolDefinition>) -> Option<String> {
    let blocks: Vec<String> = tools
        .iter()
        .filter(|(_, td)| !td.prompt_guidelines.is_empty())
        .map(|(name, td)| tool_guidance_block(name, &td.prompt_guidelines))
        .collect();
    if blocks.is_empty() {
        return None;
    }

    let mut block = blocks.join("\n\n");
    block.push_str("\n\n");
    block.push_str(&reserved_arguments_block());
    Some(block)
}

/// The reserved-argument conventions as their own block: a heading and one
/// bullet per argument, trailing newline included. The same bytes the full
/// tool context appends after its guidance blocks, so a caller that renders
/// guidance elsewhere still emits the footer exactly as the full block would.
#[must_use]
pub fn reserved_arguments_block() -> String {
    let mut block = String::from("Reserved tool-call arguments:\n");
    for line in reserved_argument_lines() {
        let _ = std::fmt::Write::write_fmt(&mut block, format_args!("- {line}\n"));
    }
    block
}

/// One tool's guidelines wrapped in their `<tool_guidance>` block.
///
/// The single definition of a tool block's shape, so a prompt that renders
/// one tool's guidance in isolation emits exactly what the full tool context
/// would have emitted for it.
#[must_use]
pub fn tool_guidance_block(name: &str, guidelines: &[String]) -> String {
    format!(
        "<tool_guidance name=\"{name}\">\n{}\n</tool_guidance>",
        guidelines.join("\n")
    )
}

/// The reserved-argument conventions, one bullet per argument.
fn reserved_argument_lines() -> [&'static str; 2] {
    [
        "max_duration_secs: per-call timeout override in seconds; 0 disables the timeout. \
         Not accepted by the interactive_term tools; they run until killed.",
        "dump_to_path: HEAVILY OPTIONAL — omit the field entirely unless you deliberately \
         want this one call's ENTIRE tool result written to a file on disk. Do not set it \
         habitually, as a boolean flag, or as a discard sink: setting it replaces the \
         in-context result with a pointer stub, so the full text leaves your context \
         (deliberate dumps only). Omitting keeps the full result in context — that is the \
         right choice for almost every call. When you do dump: pass a real path (relative \
         paths resolve against the working directory; parent directories are created \
         automatically) and read or grep the file on demand. Never /dev/null, /dev/zero, \
         nul, null, or none — those are rejected before the tool runs, because dumping \
         there silently destroys your own tool output. Either pass in a path or omit the \
         field entirely; true/false spellings are rejected the same way.",
    ]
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
    use std::collections::BTreeMap;

    use super::*;

    fn test_tool(name: &str, snippet: Option<&str>, guidelines: Vec<&str>) -> ToolDefinition {
        ToolDefinition {
            name: name.to_owned(),
            description: format!("{name} tool"),
            parameters: serde_json::json!({"type": "object"}),
            prompt_snippet: snippet.map(str::to_owned),
            prompt_guidelines: guidelines.into_iter().map(str::to_owned).collect(),
            server_tool_type: None,
        }
    }

    /// Two tools with guidelines and one without — the shape that decides
    /// who gets a block.
    fn catalog_tools() -> BTreeMap<String, ToolDefinition> {
        BTreeMap::from([
            (
                "bash".to_owned(),
                test_tool(
                    "bash",
                    Some("Run shell commands"),
                    vec![
                        "Set a timeout for long commands.",
                        "Retry with a larger timeout.",
                    ],
                ),
            ),
            (
                "read".to_owned(),
                test_tool("read", Some("Read a file"), vec!["Read before editing."]),
            ),
            (
                "spawn_subagent".to_owned(),
                test_tool("spawn_subagent", Some("Delegate a task"), vec![]),
            ),
        ])
    }

    #[rstest::rstest]
    fn tool_guidance_block_wraps_each_guideline_on_its_own_line() {
        // Given a tool name and two guidelines.
        // When rendering the block.
        let block = tool_guidance_block("bash", &["first".to_owned(), "second".to_owned()]);

        // Then it is the wrapper with the guidelines joined by newlines.
        assert_eq!(
            block,
            "<tool_guidance name=\"bash\">\nfirst\nsecond\n</tool_guidance>"
        );
    }

    #[rstest::rstest]
    fn one_block_per_tool_with_guidelines() {
        // Given two tools with guidelines and one without.
        // When building the block.
        let block = build_tool_context_block(&catalog_tools()).expect("tools have guidelines");

        // Then exactly the two guided tools get a block, by name.
        assert_eq!(block.matches("<tool_guidance name=\"").count(), 2);
        assert!(block.contains("<tool_guidance name=\"bash\">"));
        assert!(block.contains("<tool_guidance name=\"read\">"));
        assert!(!block.contains("spawn_subagent"));
    }

    #[rstest::rstest]
    fn guidelines_render_one_per_line_inside_the_block() {
        // Given a tool with two guidelines.
        let tools = catalog_tools();

        // When building the block.
        let block = build_tool_context_block(&tools).expect("tools have guidelines");

        // Then the body is exactly the two lines between the tags.
        assert!(
            block.contains(
                "<tool_guidance name=\"bash\">\nSet a timeout for long commands.\nRetry with a larger timeout.\n</tool_guidance>"
            ),
            "got:\n{block}"
        );
    }

    #[rstest::rstest]
    fn no_available_tools_list() {
        // Given tools that all carry a snippet.
        // When building the block.
        let block = build_tool_context_block(&catalog_tools()).expect("tools have guidelines");

        // Then no snippet is rendered anywhere.
        assert!(!block.contains("Available tools"));
        assert!(!block.contains("Run shell commands"));
        assert!(!block.contains("Read a file"));
    }

    #[rstest::rstest]
    fn reserved_section_is_byte_identical() {
        // Given any tools with guidelines.
        // When building the block.
        let block = build_tool_context_block(&catalog_tools()).expect("tools have guidelines");

        // Then the reserved section is the header plus one bullet per line, exactly.
        let expected = {
            let mut expected = String::from("Reserved tool-call arguments:\n");
            for line in reserved_argument_lines() {
                let _ = std::fmt::Write::write_fmt(&mut expected, format_args!("- {line}\n"));
            }
            expected
        };
        assert!(block.ends_with(&expected), "got:\n{block}");
    }

    #[rstest::rstest]
    fn none_when_no_tool_has_guidelines() {
        // Given only tools without guidelines, as an MCP server's tools are.
        let tools = BTreeMap::from([(
            "mcp__stub__echo".to_owned(),
            test_tool("mcp__stub__echo", None, vec![]),
        )]);

        // When building the block.
        // Then there is no block at all.
        assert!(build_tool_context_block(&tools).is_none());
    }

    #[rstest::rstest]
    fn blocks_are_in_name_order() {
        // Given a map whose insertion order is not name order.
        let tools = BTreeMap::from([
            ("read".to_owned(), test_tool("read", None, vec!["r"])),
            ("edit".to_owned(), test_tool("edit", None, vec!["e"])),
            ("bash".to_owned(), test_tool("bash", None, vec!["b"])),
        ]);

        // When building the block.
        let block = build_tool_context_block(&tools).expect("tools have guidelines");

        // Then bash precedes edit precedes read.
        let b = block.find("<tool_guidance name=\"bash\">").expect("bash");
        let e = block.find("<tool_guidance name=\"edit\">").expect("edit");
        let r = block.find("<tool_guidance name=\"read\">").expect("read");
        assert!(b < e && e < r, "got:\n{block}");
    }

    #[rstest::rstest]
    fn multiline_guideline_renders_as_one_unit() {
        // Given one guideline that is itself a multi-line block.
        let tools = BTreeMap::from([(
            "skill".to_owned(),
            test_tool(
                "skill",
                None,
                vec!["<available_skills>\n  <skill>\n</skill>\n</available_skills>"],
            ),
        )]);

        // When building the block.
        let block = build_tool_context_block(&tools).expect("tools have guidelines");

        // Then it appears verbatim inside the block, unbulleted.
        assert!(
            block.contains(
                "<tool_guidance name=\"skill\">\n<available_skills>\n  <skill>\n</skill>\n</available_skills>\n</tool_guidance>"
            ),
            "got:\n{block}"
        );
    }

    #[rstest::rstest]
    fn tool_block_is_stable_across_repeated_builds() {
        // Given one catalog.
        let tools = catalog_tools();

        // When building twice.
        // Then the bytes match.
        assert_eq!(
            build_tool_context_block(&tools),
            build_tool_context_block(&tools)
        );
    }

    #[rstest::rstest]
    fn block_carries_the_reserved_arguments_section() {
        // Given a tool with a snippet.
        let tools = catalog_tools();

        // When building the block.
        let block = build_tool_context_block(&tools).expect("should produce a block");

        // Then the reserved-arguments section names both reserved arguments
        // and their conventions: the omit-first contract, the heavy
        // imperative warning against habitual or discard-sink use, and the
        // parent-creation promise.
        assert!(block.contains("Reserved tool-call arguments:"));
        assert!(block.contains("max_duration_secs"));
        assert!(block.contains("dump_to_path"));
        assert!(block.contains("HEAVILY OPTIONAL"), "{block}");
        assert!(
            block.contains("omit the field entirely unless you deliberately"),
            "{block}"
        );
        assert!(block.contains("discard sink"), "{block}");
        assert!(block.contains("/dev/null"), "{block}");
        assert!(block.contains("parent directories are created automatically"));
        assert!(
            !block.contains("dump_to_disk"),
            "old spelling must be gone: {block}"
        );
    }

    #[rstest::rstest]
    fn reserved_arguments_block_names_interactive_term_exception() {
        // Given a tool with a snippet.
        let tools = catalog_tools();

        // When building the block.
        let block = build_tool_context_block(&tools).expect("should produce a block");

        // Then the max_duration_secs line carries the interactive-terminal
        // exception, so the global advertisement matches the refusal.
        assert!(
            block.contains("Not accepted by the interactive_term tools; they run until killed."),
            "{block}"
        );
    }

    #[rstest::rstest]
    fn with_reserved_arguments_adds_the_property() {
        // Given a definition whose schema carries a properties object (the
        // shape every real tool schema has).
        let mut definition = test_tool("bash", Some("Run commands"), vec![]);
        definition.parameters = serde_json::json!({
            "type": "object",
            "properties": { "command": { "type": "string" } }
        });

        // When applying the reserved-argument mapper.
        let mapped = super::with_reserved_arguments(definition);

        // Then the schema carries the dump_to_path property alongside the
        // tool's own, described as a path with the contract spelled out.
        let properties = mapped.parameters.get("properties").expect("properties");
        let property = properties
            .get("dump_to_path")
            .expect("dump_to_path property present");
        assert_eq!(
            property.get("type").and_then(|t| t.as_str()),
            Some("string")
        );
        let description = property
            .get("description")
            .and_then(|d| d.as_str())
            .expect("property description");
        assert!(description.contains("Optional"), "{description}");
        assert!(description.contains("omit"), "{description}");
        assert!(description.contains("discard sink"), "{description}");
        assert!(properties.get("command").is_some(), "own property kept");
    }

    /// A definition with a real `properties` object, the shape every real
    /// tool schema has — `with_reserved_arguments` passes non-object schemas
    /// through untouched, so a bare `test_tool` could not observe the stamp.
    fn object_schema_tool(name: &str) -> ToolDefinition {
        let mut definition = test_tool(name, Some("tool"), vec![]);
        definition.parameters = serde_json::json!({
            "type": "object",
            "properties": { "command": { "type": "string" } }
        });
        definition
    }

    #[rstest::rstest]
    #[case("interactive_term")]
    #[case("interactive_term_send")]
    #[case("interactive_term_kill")]
    fn with_reserved_arguments_skips_interactive_term_tools(#[case] name: &str) {
        // Given a definition named for an interactive-terminal tool, which
        // ignores the dump argument and so must not advertise it.
        let definition = object_schema_tool(name);

        // When applying the reserved-argument mapper.
        let mapped = super::with_reserved_arguments(definition);

        // Then the schema keeps its own property but carries no dump_to_path.
        let properties = mapped.parameters.get("properties").expect("properties");
        assert!(properties.get("command").is_some(), "own property kept");
        assert!(
            properties.get("dump_to_path").is_none(),
            "{name} must not advertise dump_to_path"
        );
    }

    #[rstest::rstest]
    fn with_reserved_arguments_still_stamps_a_non_exempt_tool() {
        // Given a definition for a tool that honors the dump argument.
        let definition = object_schema_tool("bash");

        // When applying the mapper.
        let mapped = super::with_reserved_arguments(definition);

        // Then the stamp is still applied.
        assert!(
            mapped
                .parameters
                .get("properties")
                .is_some_and(|p| p.get("dump_to_path").is_some()),
            "bash must still carry dump_to_path"
        );
    }

    #[rstest::rstest]
    fn with_reserved_arguments_leaves_the_stored_definition_untouched() {
        // Given a definition with an object schema.
        let definition = test_tool("bash", Some("Run commands"), vec![]);

        // When applying the mapper to a clone (the mirror points pass copies).
        let _ = super::with_reserved_arguments(definition.clone());

        // Then the original schema is unchanged — the mapper is a copy
        // transform, never an in-place mutation.
        assert!(
            definition
                .parameters
                .get("properties")
                .and_then(|p| p.get("dump_to_path"))
                .is_none()
        );
    }

    #[rstest::rstest]
    fn with_reserved_arguments_tolerates_non_object_schemas() {
        // Given definitions whose parameters are not objects with properties.
        let mut array_schema = test_tool("odd", None, vec![]);
        array_schema.parameters = serde_json::json!({"type": "array"});
        let mut bare_schema = test_tool("bare", None, vec![]);
        bare_schema.parameters = serde_json::json!({});

        // When applying the mapper to each.
        let mapped_array = super::with_reserved_arguments(array_schema);
        let mapped_bare = super::with_reserved_arguments(bare_schema);

        // Then both pass through without a panic and without a property.
        assert!(
            mapped_array
                .parameters
                .get("properties")
                .and_then(|p| p.get("dump_to_path"))
                .is_none()
        );
        assert!(
            mapped_bare
                .parameters
                .get("properties")
                .and_then(|p| p.get("dump_to_path"))
                .is_none()
        );
    }
}
