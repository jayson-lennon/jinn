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
//! The tool reaches the wire through the [`DecisionHandle`] the
//! orchestrator resolves from `Services.decision` at dispatch. It holds no
//! key, no client, and no registry of its own. With no model named and
//! none picked, the result is the one help sentence that names
//! `<leader>sd` — a fact the model can act on, not an error it cannot.

use std::collections::BTreeMap;

use jinn_core_types::decision::{DecisionAnswer, DecisionQuestion};
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};

use super::BoxedToolFuture;
use super::tool_types::{ToolContext, unprefixed_failure};

/// The tool's name, as the model spells it in a tool call.
pub const TOOL_NAME: &str = "decide";

/// The argument shape the model is shown: the state, the questions, and an
/// optional model that overrides the picked one.
#[derive(Debug, serde::Deserialize)]
struct Arguments {
    /// The state the questions are about: a string, an object, or an array.
    state: serde_json::Value,
    /// The questions, keyed by the name the answers are keyed by.
    questions: BTreeMap<String, DecisionQuestion>,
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
        description: "Asks a decision model typed questions about a piece of state and returns \
            calibrated probabilities instead of prose. Three question kinds: `noul` (a yes/no \
            predicate — answers the probability it is true), `choice` (pick one of the named \
            options — answers the pick and each option's probability), and `score` (a position \
            on an ordered scale — answers the level and the score). Ask when you want a \
            grounded verdict rather than guessing: is this a bug, which team owns this, how \
            urgent is this. One call carries any mix of questions; each answer comes back on \
            its own line, keyed by the question you wrote. A question the provider refuses \
            reads `refused`."
            .to_owned(),
        prompt_snippet: None,
        prompt_guidelines: vec![],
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

/// Runs the tool: parse, resolve, ask, render.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    Box::pin(async move {
        let Some(args) = parse_arguments(&call) else {
            return unprefixed_failure(
                &call,
                "failed to parse arguments: expected `state` and `questions`",
            );
        };
        let Some(handle) = ctx.decision.as_ref() else {
            return unprefixed_failure(&call, "decision models are not available in this instance");
        };
        let picked = picked_decision_model(&ctx);
        let questions = args.questions;
        match handle
            .decide(
                args.model.as_deref(),
                picked.as_deref(),
                &args.state,
                &questions,
            )
            .await
        {
            Ok(reply) => ToolResult {
                tool_call_id: call.id,
                name: call.name,
                content: render(&reply.answers),
                success: true,
                full_content: None,
                truncation: None,
                pin_position: None,
                attachments: Vec::new(),
            },
            Err(report) => unprefixed_failure(
                &call,
                jinn_kernel::common::decision_resolution::sentence(&report),
            ),
        }
    })
}

/// Parses the call's arguments, or `None` when they do not match the shape.
fn parse_arguments(call: &ToolCall) -> Option<Arguments> {
    serde_json::from_str(&call.arguments).ok()
}

/// The picked decision model, read from the live app state when the
/// context carries one.
fn picked_decision_model(ctx: &ToolContext) -> Option<String> {
    let state = ctx.state.as_ref()?;
    let guard = state.read();
    guard.frontend.app_state.decision_model.clone()
}

/// Renders the answers as one line per question, in question-key order.
///
/// Every probability is two decimals. A `score` names the level it landed
/// on from the legend when the provider sends one. A refusal reads
/// `refused` and carries no digit.
#[must_use]
pub fn render(answers: &BTreeMap<String, DecisionAnswer>) -> String {
    answers
        .iter()
        .map(|(key, answer)| render_one(key, answer))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One question's answer as one line.
fn render_one(key: &str, answer: &DecisionAnswer) -> String {
    match answer {
        DecisionAnswer::Noul { noul, .. } => {
            format!("{key}: {noul:.2}")
        }
        DecisionAnswer::Choice {
            choice,
            probabilities,
            ..
        } => {
            let spread = probabilities.as_ref().map_or_default(render_spread);
            format!("{key}: {choice}{spread}")
        }
        DecisionAnswer::Score { score, legend, .. } => {
            let level = legend
                .as_ref()
                .and_then(|l| l.get(&score.round().to_string()))
                .map_or_else(String::new, |name| format!(" ({name})"));
            format!("{key}: {score:.2}{level}")
        }
        DecisionAnswer::Refusal => format!("{key}: refused"),
    }
}

/// The per-option probabilities as ` (a 0.74, b 0.22)`, highest first.
fn render_spread(probabilities: &BTreeMap<String, f64>) -> String {
    let mut rows: Vec<(&String, &f64)> = probabilities.iter().collect();
    rows.sort_by(|a, b| b.1.total_cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let body = rows
        .iter()
        .map(|(option, p)| format!("{option} {p:.2}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(" ({body})")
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

    use jinn_core_types::decision::DecisionAnswer;

    use super::{render, render_one};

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
        let text = render(&answers);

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
        let text = render(&answers);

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
        let text = render(&answers);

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
        let text = render(&answers);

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
        let text = render(&answers);

        // Then the line is the key and the score.
        assert_eq!(text, "severity: 1.00");
    }

    #[rstest::rstest]
    #[test]
    fn a_refusal_renders_refused_and_no_digit() {
        // Given a refused question.
        let answers = one("is_bug", DecisionAnswer::Refusal);

        // When rendering.
        let text = render(&answers);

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
        let text = render(&answers);

        // Then there is one line per answer, sorted by key.
        assert_eq!(text, "alpha: 0.20\nzebra: 0.10");
    }

    #[rstest::rstest]
    #[test]
    fn a_score_rounding_past_the_top_level_renders_without_a_level_name() {
        // Given a score of 2.6 over a three-level legend, whose top index
        // is 2 — 2.6 rounds to 3, which the legend does not have.
        let answer = DecisionAnswer::Score {
            score: 2.6,
            probabilities: None,
            legend: Some(BTreeMap::from([
                ("0".to_owned(), "low".to_owned()),
                ("1".to_owned(), "medium".to_owned()),
                ("2".to_owned(), "high".to_owned()),
            ])),
            confidence: None,
        };

        // When rendering it.
        let line = render_one("urgency", &answer);

        // Then no level is named rather than a wrong one.
        assert_eq!(line, "urgency: 2.60");
    }

    #[rstest::rstest]
    #[test]
    fn a_score_past_the_legend_renders_without_a_level_name() {
        // Given a score of 3.4 over a legend whose top index is 3.
        let answer = DecisionAnswer::Score {
            score: 3.4,
            probabilities: None,
            legend: Some(BTreeMap::from([
                ("0".to_owned(), "low".to_owned()),
                ("1".to_owned(), "medium".to_owned()),
                ("2".to_owned(), "high".to_owned()),
                ("3".to_owned(), "max".to_owned()),
            ])),
            confidence: None,
        };

        // When rendering it.
        let line = render_one("urgency", &answer);

        // Then the rounded index 3 is found and named.
        assert_eq!(line, "urgency: 3.40 (max)");
    }
}
