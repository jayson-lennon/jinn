//! `decide` — the chat model's way to ask a decision model.
//!
//! Where the Luau capability `jinn.llm.decide` and the `POST /decide` route
//! serve scripts and curl, this tool is what a model calls mid-turn when it
//! wants a calibrated verdict instead of guessing one: "is this a bug?",
//! "which team owns this?", "how urgent is this on a three-level scale?".
//! One call carries any mix of the three question kinds.
//!
//! The answers come back as **plain text, one line per question** — a
//! probability to two decimals, a chosen option, a level's name — because
//! a model reads lines, not a JSON blob. A question the provider refuses
//! reads `refused`, never a number.
//!
//! **A question need not state its kind.** When a question carries no
//! `type`, it is inferred from the shape of `criteria` — so a model that
//! forgets the tag is still answered. A question that cannot be read fails
//! with serde's own reason, naming the question's key, so the model is told
//! which question to fix and why rather than a fixed sentence to retry
//! against blind.
//!
//! The tool reaches the wire through the [`DecisionHandle`] the
//! orchestrator resolves from `Services.decision` at dispatch. It holds no
//! key, no client, and no registry of its own. With no model named and
//! none picked, the result is the one help sentence that names
//! `<leader>sd` — a fact the model can act on, not an error it cannot.

use std::collections::BTreeMap;

use jinn_core_types::QuestionMap;
use jinn_core_types::decision::DecisionQuestion;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};

use super::BoxedToolFuture;
use super::tool_types::{ToolContext, unprefixed_failure};

/// The tool's name, as the model spells it in a tool call.
pub const TOOL_NAME: &str = "decide";

/// What the tool does and when to reach for it, as the model reads it.
const DESCRIPTION_PROSE: &str = "Asks a decision model typed questions about a piece of state \
    and returns calibrated probabilities instead of prose. Three question kinds: `noul` (a \
    yes/no predicate — answers the probability it is true), `choice` (pick one of the named \
    options — answers the pick and each option's probability), and `score` (a position on an \
    ordered scale — answers the level and the score). Ask when you want a grounded verdict \
    rather than guessing: is this a bug, which team owns this, how urgent is this. One call \
    carries any mix of questions; each answer comes back on its own line, keyed by the \
    question you wrote. A question the provider refuses reads `refused`.";

/// One worked example per question kind, as the model should write it.
/// Shown in the tool's description and repeated in its guidelines, so the
/// shape is on both surfaces a model reads before calling.
const EXAMPLES: &str = "Examples — noul: {\"is_bug\": {\"type\": \"noul\", \"instructions\": \
    \"Is this a bug?\", \"criteria\": {\"true\": \"it describes broken behaviour\", \"false\": \
    \"it works as designed\"}}}; choice: {\"team\": {\"type\": \"choice\", \"instructions\": \
    \"Which team owns this?\", \"criteria\": {\"billing\": \"money issues\", \"support\": \
    \"how-to questions\"}}}; score: {\"urgency\": {\"type\": \"score\", \"instructions\": \
    \"How urgent is this?\", \"criteria\": [\"can wait\", \"this week\", \"now\"]}}. The \
    `type` may be left out: it is read from the shape of `criteria`.";

/// The description the model is shown: the prose, then the examples.
fn description() -> String {
    let mut description = String::with_capacity(DESCRIPTION_PROSE.len() + 1 + EXAMPLES.len());
    description.push_str(DESCRIPTION_PROSE);
    description.push(' ');
    description.push_str(EXAMPLES);
    description
}

/// The argument shape the model is shown: the state, the questions, and an
/// optional model that overrides the picked one.
#[derive(Debug, serde::Deserialize)]
struct Arguments {
    /// The state the questions are about: a string, an object, or an array.
    state: serde_json::Value,
    /// The questions, keyed by the name the answers are keyed by.
    questions: QuestionMap,
    /// A decision model in `provider/model` form. `None` uses the picked
    /// decision model.
    #[serde(default)]
    model: Option<String>,
}

/// The tool's definition, advertised to the chat model.
#[must_use]
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: TOOL_NAME.to_owned(),
        description: description(),
        prompt_snippet: None,
        prompt_guidelines: vec![EXAMPLES.to_owned()],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "state": {
                    "type": ["string", "object", "array"],
                    "description": "The state the questions are about — a message, a ticket, a diff, any JSON value. Passed to the model verbatim."
                },
                "questions": {
                    "type": "object",
                    "description": "The questions, each keyed by the name you want the answer keyed by.",
                    "additionalProperties": {
                        "oneOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "type": { "const": "noul" },
                                    "instructions": { "type": "string", "description": "The yes/no predicate to judge." },
                                    "criteria": {
                                        "type": "object",
                                        "properties": {
                                            "true": { "type": "string" },
                                            "false": { "type": "string" }
                                        },
                                        "required": ["true", "false"],
                                        "description": "Optional: what true and false each mean."
                                    }
                                },
                                "required": ["type", "instructions"]
                            },
                            {
                                "type": "object",
                                "properties": {
                                    "type": { "const": "choice" },
                                    "instructions": { "type": "string", "description": "What to decide." },
                                    "criteria": {
                                        "type": "object",
                                        "additionalProperties": { "type": "string" },
                                        "description": "The options, each keyed by its name with a description."
                                    }
                                },
                                "required": ["type", "instructions", "criteria"]
                            },
                            {
                                "type": "object",
                                "properties": {
                                    "type": { "const": "score" },
                                    "instructions": { "type": "string", "description": "What to rate." },
                                    "criteria": {
                                        "type": "array",
                                        "items": { "type": "string" },
                                        "description": "The levels, lowest first."
                                    }
                                },
                                "required": ["type", "instructions", "criteria"]
                            }
                        ]
                    }
                },
                "model": {
                    "type": "string",
                    "description": "A decision model in provider/model form, e.g. openrouter/typesafe/jev-1.14. Omit to use the picked decision model."
                }
            },
            "required": ["state", "questions"]
        }),
        server_tool_type: None,
    }
}

/// Runs the tool: parse, resolve, ask, record, render.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    Box::pin(async move {
        let args = match parse_arguments(&call) {
            Ok(args) => args,
            Err(reason) => {
                return unprefixed_failure(&call, format!("failed to parse arguments: {reason}"));
            }
        };
        let Some(handle) = ctx.decision.as_ref() else {
            return unprefixed_failure(&call, "decision models are not available in this instance");
        };
        let picked = picked_decision_model(&ctx);
        let questions: BTreeMap<String, DecisionQuestion> = args.questions.into();
        let started = std::time::Instant::now();
        let outcome = match handle
            .decide(
                args.model.as_deref(),
                picked.as_deref(),
                &args.state,
                &questions,
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(report) => {
                return unprefixed_failure(
                    &call,
                    jinn_kernel::common::decision_resolution::sentence(&report),
                );
            }
        };
        // A finished call leaves a node under the chat session, linked to
        // the `ToolCall` entry the orchestrator recorded for this call — so
        // the user can open it and see what was asked, answered, and cost.
        // A failed call leaves none: there is no reply to record.
        handle
            .record(
                &jinn_core_types::DecisionCall {
                    state: args.state,
                    questions,
                    answers: outcome.reply.answers.clone(),
                    served_model: outcome.reply.model.clone(),
                    resolved_model: Some(outcome.resolved.id),
                    usage: outcome.reply.usage,
                    source: jinn_core_types::DecisionCallSource::Tool,
                    elapsed: started.elapsed(),
                },
                ctx.session_id.clone(),
                Some(&call.id),
            )
            .await;
        ToolResult {
            tool_call_id: call.id,
            name: call.name,
            content: jinn_core_types::decision::render_answers(&outcome.reply.answers),
            success: true,
            full_content: None,
            truncation: None,
            pin_position: None,
            attachments: Vec::new(),
        }
    })
}

/// Parses the call's arguments, or serde's own reason when they do not
/// match the shape — a failed question is named by its key there.
fn parse_arguments(call: &ToolCall) -> Result<Arguments, String> {
    serde_json::from_str(&call.arguments).map_err(|error| error.to_string())
}

/// The decision model a call that names none uses: the calling session's
/// own override when it has one, otherwise the seed.
///
/// Both live in the live app state, read under one guard. A context with no
/// session id, or one whose session is gone, resolves to the seed.
fn picked_decision_model(ctx: &ToolContext) -> Option<String> {
    let state = ctx.state.as_ref()?;
    let guard = state.read();
    ctx.session_id
        .as_ref()
        .and_then(|id| guard.session.get(id))
        .and_then(|session| session.decision_model_override())
        .map(ToOwned::to_owned)
        .or_else(|| guard.frontend.app_state.decision_model.clone())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "test assertions"
    )]
    use std::collections::BTreeMap;

    use jinn_core_types::decision::{DecisionAnswer, render_answers};

    fn one(key: &str, answer: DecisionAnswer) -> BTreeMap<String, DecisionAnswer> {
        BTreeMap::from([(key.to_owned(), answer)])
    }

    #[rstest::rstest]
    #[test]
    fn a_noul_renders_its_probability_to_two_decimals() {
        // Given one noul answer.
        let answers = one(
            "is_bug",
            DecisionAnswer::Noul {
                noul: 0.924_732_7,
                confidence: None,
            },
        );

        // When rendering.
        let text = render_answers(&answers);

        // Then the line carries the key and the rounded probability.
        assert_eq!(text, "is_bug: 0.92");
    }

    #[rstest::rstest]
    #[test]
    fn a_choice_renders_the_pick_and_each_option_highest_first() {
        // Given a choice answer with three options.
        let answers = one(
            "triage",
            DecisionAnswer::Choice {
                choice: "billing".to_owned(),
                probabilities: Some(BTreeMap::from([
                    ("frontend".to_owned(), 0.2214),
                    ("billing".to_owned(), 0.7367),
                    ("infra".to_owned(), 0.0419),
                ])),
                confidence: Some(0.61),
            },
        );

        // When rendering.
        let text = render_answers(&answers);

        // Then the pick leads and the options follow highest first.
        assert_eq!(
            text,
            "triage: billing (billing 0.74, frontend 0.22, infra 0.04)"
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_choice_without_probabilities_renders_the_pick_alone() {
        // Given a choice answer with no per-option probabilities.
        let answers = one(
            "triage",
            DecisionAnswer::Choice {
                choice: "billing".to_owned(),
                probabilities: None,
                confidence: None,
            },
        );

        // When rendering.
        let text = render_answers(&answers);

        // Then the line is the key and the pick.
        assert_eq!(text, "triage: billing");
    }

    #[rstest::rstest]
    #[test]
    fn a_score_renders_the_score_and_the_level_it_landed_on() {
        // Given a score answer with a four-level legend, landed on index 2.
        let answers = one(
            "severity",
            DecisionAnswer::Score {
                score: 2.1999,
                probabilities: None,
                legend: Some(BTreeMap::from([
                    ("0".to_owned(), "trivial".to_owned()),
                    ("1".to_owned(), "annoying".to_owned()),
                    ("2".to_owned(), "blocking".to_owned()),
                    ("3".to_owned(), "outage".to_owned()),
                ])),
                confidence: None,
            },
        );

        // When rendering.
        let text = render_answers(&answers);

        // Then the line names the rounded level beside the score.
        assert_eq!(text, "severity: 2.20 (blocking)");
    }

    #[rstest::rstest]
    #[test]
    fn a_score_without_a_legend_renders_the_score_alone() {
        // Given a score answer the provider sent no legend for.
        let answers = one(
            "severity",
            DecisionAnswer::Score {
                score: 1.0,
                probabilities: None,
                legend: None,
                confidence: None,
            },
        );

        // When rendering.
        let text = render_answers(&answers);

        // Then the line is the key and the score.
        assert_eq!(text, "severity: 1.00");
    }

    #[rstest::rstest]
    #[test]
    fn a_refusal_renders_refused_and_no_digit() {
        // Given a refused question.
        let answers = one("is_bug", DecisionAnswer::Refusal);

        // When rendering.
        let text = render_answers(&answers);

        // Then the line says refused.
        assert_eq!(text, "is_bug: refused");
        // And carries no digit.
        assert!(!text.contains(['0', '1', '2', '3', '4', '5', '6', '7', '8', '9']));
    }

    #[rstest::rstest]
    #[test]
    fn the_answers_render_one_per_line_in_key_order() {
        // Given three answers keyed out of order.
        let answers = BTreeMap::from([
            (
                "zebra".to_owned(),
                DecisionAnswer::Noul {
                    noul: 0.1,
                    confidence: None,
                },
            ),
            (
                "alpha".to_owned(),
                DecisionAnswer::Noul {
                    noul: 0.2,
                    confidence: None,
                },
            ),
        ]);

        // When rendering.
        let text = render_answers(&answers);

        // Then there is one line per answer, sorted by key.
        assert_eq!(text, "alpha: 0.20\nzebra: 0.10");
    }

    #[rstest::rstest]
    #[test]
    fn a_score_rounding_past_the_top_level_renders_without_a_level_name() {
        // Given a score of 2.6 over a three-level legend, whose top index
        // is 2 — 2.6 rounds to 3, which the legend does not have.
        let answers = one(
            "urgency",
            DecisionAnswer::Score {
                score: 2.6,
                probabilities: None,
                legend: Some(BTreeMap::from([
                    ("0".to_owned(), "low".to_owned()),
                    ("1".to_owned(), "medium".to_owned()),
                    ("2".to_owned(), "high".to_owned()),
                ])),
                confidence: None,
            },
        );

        // When rendering it.
        let line = render_answers(&answers);

        // Then no level is named rather than a wrong one.
        assert_eq!(line, "urgency: 2.60");
    }

    #[rstest::rstest]
    #[test]
    fn a_score_past_the_legend_renders_without_a_level_name() {
        // Given a score of 3.4 over a legend whose top index is 3.
        let answers = one(
            "urgency",
            DecisionAnswer::Score {
                score: 3.4,
                probabilities: None,
                legend: Some(BTreeMap::from([
                    ("0".to_owned(), "low".to_owned()),
                    ("1".to_owned(), "medium".to_owned()),
                    ("2".to_owned(), "high".to_owned()),
                    ("3".to_owned(), "max".to_owned()),
                ])),
                confidence: None,
            },
        );

        // When rendering it.
        let line = render_answers(&answers);

        // Then the rounded index 3 is found and named.
        assert_eq!(line, "urgency: 3.40 (max)");
    }
}
