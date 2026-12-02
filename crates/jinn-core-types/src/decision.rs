//! Decision questions and answers — a decision model's typed vocabulary.
//!
//! A decision model answers typed questions with calibrated probabilities
//! instead of prose. The shape here is OpenRouter's Decisions API, spelled
//! verbatim (`noul`, `choice`, `score`, `refusal`) so a reader comparing
//! against the provider's docs finds the same words. Three question kinds
//! exist:
//!
//! - [`DecisionQuestion::Noul`] — a yes/no question; the answer is the
//!   probability that it holds.
//! - [`DecisionQuestion::Choice`] — pick one of a keyed set; the answer is the
//!   winning key and a probability per key.
//! - [`DecisionQuestion::Score`] — a place on an ordered scale; the answer is
//!   the expected level and a probability per level index.
//!
//! Every answer is keyed by the question the caller wrote, so a script reads
//! an answer back by the key it chose.
//!
//! **A refusal is never a number.** [`DecisionAnswer::Refusal`] is a unit
//! variant with no float field: the provider declined the question, so there
//! is no probability to read. A question key missing from a response decodes
//! to the same refusal. The only way to obtain a probability is to match a
//! numeric variant, which is what keeps "not answered" from being read as a
//! confident verdict.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The state a decision question is asked about: a plain string, or a JSON
/// object or array of related context, passed through to the model verbatim.
pub type DecisionState = serde_json::Value;

/// One typed question put to a decision model.
///
/// The wire shape is `type`-discriminated, matching OpenRouter's
/// `DecisionsNoulQuestion` / `DecisionsChoiceQuestion` / `DecisionsScoreQuestion`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionQuestion {
    /// A yes/no question. `noul` is the wire word for the probability that
    /// the answer is true; it is kept verbatim rather than translated.
    Noul {
        /// What to judge.
        instructions: String,
        /// Optional guidance for each outcome, keyed `"true"` / `"false"`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criteria: Option<NoulCriteria>,
    },
    /// Pick one option from a keyed set.
    Choice {
        /// What to decide.
        instructions: String,
        /// The options, keyed by the name the answer will use, each with a
        /// description.
        criteria: BTreeMap<String, String>,
    },
    /// Place the state on an ordered scale.
    Score {
        /// What to rate.
        instructions: String,
        /// The levels, lowest first. The answer's `score` is an index into
        /// this list.
        criteria: Vec<String>,
    },
}

/// The two outcome descriptions a `noul` question may carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoulCriteria {
    /// What counts as true.
    #[serde(rename = "true")]
    pub r#true: String,
    /// What counts as false.
    #[serde(rename = "false")]
    pub r#false: String,
}

/// One question's answer.
///
/// The wire shape is `type`-discriminated, matching OpenRouter's
/// `DecisionsNoulAnswer` / `DecisionsChoiceAnswer` / `DecisionsScoreAnswer` /
/// `DecisionsRefusalAnswer`. `confidence` is optional on every numeric arm
/// because the provider omits it; a decode that required it would fail on a
/// real response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionAnswer {
    /// The probability that the question holds, `0.0` to `1.0`.
    Noul {
        /// Probability of true.
        noul: f64,
        /// The model's confidence in that probability, when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    /// The winning option, with a probability per option when reported.
    Choice {
        /// The option key with the highest probability.
        choice: String,
        /// Probability per option key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probabilities: Option<BTreeMap<String, f64>>,
        /// The model's confidence in the winning pick, when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    /// The expected level, with a probability per level index when reported.
    Score {
        /// The expected score on `0..N-1`, where `N` is the number of levels.
        score: f64,
        /// Probability per level, keyed by the level's index as a string.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probabilities: Option<BTreeMap<String, f64>>,
        /// The level descriptions, keyed by index, when the provider echoes
        /// them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        legend: Option<BTreeMap<String, String>>,
        /// The model's confidence in the score, when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    /// The provider declined to answer this question. Carries no number:
    /// there is no probability to read, and none may be inferred.
    Refusal,
}

/// What one decision call consumed, as the provider reports it.
///
/// The values are OpenRouter's `usage` block, mapped by the wire (the
/// upstream cost sits under `cost_details` there). `cost` and
/// `upstream_cost` are optional because the provider may omit them. The
/// struct is deliberately not `Default` and is never filled with zeros: a
/// call whose usage is unknown carries `None` for the whole block, so "not
/// reported" can never be read as "free".
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionUsage {
    /// Tokens the request consumed.
    pub input_tokens: u32,
    /// Tokens the answer consumed.
    pub output_tokens: u32,
    /// The provider's charge for the call, in USD, when it reports one.
    pub cost: Option<f64>,
    /// The upstream inference cost, when the provider itemises it.
    pub upstream_cost: Option<f64>,
}

/// Which caller made a decision call — recorded on the node so a reader
/// knows what asked the question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionCallSource {
    /// A Luau script through `jinn.llm.decide`.
    Script,
    /// A bare `POST /decide` — a curl, or any HTTP client.
    Route,
    /// The chat model, through the `decide` tool.
    Tool,
}

/// One decision call, finished: what was asked, what answered, and what it
/// consumed. The value a node is seeded from, whichever caller made it.
#[derive(Debug, Clone)]
pub struct DecisionCall {
    /// The state the questions were about.
    pub state: DecisionState,
    /// The questions, keyed as the caller wrote them.
    pub questions: BTreeMap<String, DecisionQuestion>,
    /// One answer per question key. A key the provider declined or omitted
    /// is a [`DecisionAnswer::Refusal`].
    pub answers: BTreeMap<String, DecisionAnswer>,
    /// The model that served the call, as the provider reports it.
    pub served_model: String,
    /// The registry's `provider/model` id the call resolved to, when a
    /// model was resolved at all.
    pub resolved_model: Option<String>,
    /// What the call consumed; `None` when the provider reported no usage.
    pub usage: Option<DecisionUsage>,
    /// Which caller made the call.
    pub source: DecisionCallSource,
    /// Wall-clock time from asking to answering.
    pub elapsed: std::time::Duration,
}

/// Renders the answers as one line per question, in question-key order.
///
/// Every probability is two decimals. A `score` names the level it landed
/// on from the legend when the provider sends one. A refusal reads
/// `refused` and carries no digit.
#[must_use]
pub fn render_answers(answers: &BTreeMap<String, DecisionAnswer>) -> String {
    answers
        .iter()
        .map(|(key, answer)| render_answer(key, answer))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One question's answer as one line.
fn render_answer(key: &str, answer: &DecisionAnswer) -> String {
    match answer {
        DecisionAnswer::Noul { noul, .. } => {
            format!("{key}: {noul:.2}")
        }
        DecisionAnswer::Choice {
            choice,
            probabilities,
            ..
        } => {
            let spread = probabilities
                .as_ref()
                .map_or_else(String::new, render_spread);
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

/// Renders the call as the footer a node's reply carries: the model, the
/// latency, the tokens, and the cost — or `cost: unknown` when the
/// provider reported none.
#[must_use]
pub fn render_call_footer(call: &DecisionCall) -> String {
    let elapsed_ms = call.elapsed.as_millis();
    match &call.usage {
        Some(usage) => {
            let cost = usage
                .cost
                .map_or_else(|| "unknown".to_owned(), |c| format!("${c:.6}"));
            format!(
                "model: {} · {elapsed_ms} ms · {}→{} tokens · {cost}",
                call.served_model, usage.input_tokens, usage.output_tokens
            )
        }
        None => format!(
            "model: {} · {elapsed_ms} ms · usage not reported · cost: unknown",
            call.served_model
        ),
    }
}

impl DecisionAnswer {
    /// The wire word for this answer's kind: `noul`, `choice`, `score`, or
    /// `refusal` — the discriminator a client switches on.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            DecisionAnswer::Noul { .. } => "noul",
            DecisionAnswer::Choice { .. } => "choice",
            DecisionAnswer::Score { .. } => "score",
            DecisionAnswer::Refusal => "refusal",
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;
    use serde_json::json;

    #[rstest::rstest]
    fn noul_question_encodes_in_openrouters_shape() {
        // Given a noul question with criteria.
        let question = DecisionQuestion::Noul {
            instructions: "Is this a bug report?".to_owned(),
            criteria: Some(NoulCriteria {
                r#true: "It describes broken behaviour.".to_owned(),
                r#false: "It asks a question.".to_owned(),
            }),
        };

        // When encoding it.
        let value = serde_json::to_value(&question).expect("encode");

        // Then the body is the documented shape, discriminated by `type`.
        assert_eq!(
            value,
            json!({
                "type": "noul",
                "instructions": "Is this a bug report?",
                "criteria": {"true": "It describes broken behaviour.", "false": "It asks a question."}
            })
        );
    }

    #[rstest::rstest]
    fn noul_question_omits_an_absent_criteria() {
        // Given a noul question with no criteria.
        let question = DecisionQuestion::Noul {
            instructions: "Is this spam?".to_owned(),
            criteria: None,
        };

        // When encoding it.
        let value = serde_json::to_value(&question).expect("encode");

        // Then no `criteria` key is written.
        assert_eq!(
            value,
            json!({"type": "noul", "instructions": "Is this spam?"})
        );
    }

    #[rstest::rstest]
    fn choice_question_encodes_its_options_as_a_map() {
        // Given a choice question with two options.
        let question = DecisionQuestion::Choice {
            instructions: "Which team?".to_owned(),
            criteria: [
                ("billing".to_owned(), "Money issues.".to_owned()),
                ("support".to_owned(), "How-to questions.".to_owned()),
            ]
            .into_iter()
            .collect(),
        };

        // When encoding it.
        let value = serde_json::to_value(&question).expect("encode");

        // Then criteria is a map of option key to description.
        assert_eq!(
            value,
            json!({
                "type": "choice",
                "instructions": "Which team?",
                "criteria": {"billing": "Money issues.", "support": "How-to questions."}
            })
        );
    }

    #[rstest::rstest]
    fn score_question_encodes_its_levels_as_an_ordered_array() {
        // Given a score question with three levels.
        let question = DecisionQuestion::Score {
            instructions: "How urgent?".to_owned(),
            criteria: vec![
                "can wait".to_owned(),
                "this week".to_owned(),
                "now".to_owned(),
            ],
        };

        // When encoding it.
        let value = serde_json::to_value(&question).expect("encode");

        // Then criteria is the ordered array of level descriptions.
        assert_eq!(
            value,
            json!({
                "type": "score",
                "instructions": "How urgent?",
                "criteria": ["can wait", "this week", "now"]
            })
        );
    }

    #[rstest::rstest]
    fn a_noul_answer_decodes_with_its_probability_and_confidence() {
        // Given a noul answer the provider reported with a confidence.
        let raw = json!({"type": "noul", "noul": 0.96, "confidence": 0.9});

        // When decoding it.
        let answer: DecisionAnswer = serde_json::from_value(raw).expect("decode");

        // Then both numbers are read.
        assert_eq!(
            answer,
            DecisionAnswer::Noul {
                noul: 0.96,
                confidence: Some(0.9)
            }
        );
    }

    #[rstest::rstest]
    fn a_noul_answer_decodes_without_a_confidence() {
        // Given a noul answer with no confidence, as the API reference's
        // own example shows.
        let raw = json!({"type": "noul", "noul": 0.96});

        // When decoding it.
        let answer: DecisionAnswer = serde_json::from_value(raw).expect("decode");

        // Then it decodes, with the confidence absent.
        assert_eq!(
            answer,
            DecisionAnswer::Noul {
                noul: 0.96,
                confidence: None
            }
        );
    }

    #[rstest::rstest]
    fn a_choice_answer_decodes_with_its_pick_and_probabilities() {
        // Given a choice answer.
        let raw = json!({
            "type": "choice",
            "choice": "payments",
            "probabilities": {"account": 0.0, "payments": 0.84, "frontend": 0.16},
            "confidence": 0.75
        });

        // When decoding it.
        let answer: DecisionAnswer = serde_json::from_value(raw).expect("decode");

        // Then the pick, every probability, and the confidence are read.
        let DecisionAnswer::Choice {
            choice,
            probabilities,
            confidence,
        } = answer
        else {
            panic!("expected a choice answer");
        };
        assert_eq!(choice, "payments");
        assert_eq!(
            probabilities.expect("probabilities").get("payments"),
            Some(&0.84)
        );
        assert_eq!(confidence, Some(0.75));
    }

    #[rstest::rstest]
    fn a_choice_answer_decodes_when_probabilities_are_omitted() {
        // Given a choice answer carrying only the required `choice`.
        let raw = json!({"type": "choice", "choice": "billing"});

        // When decoding it.
        let answer: DecisionAnswer = serde_json::from_value(raw).expect("decode");

        // Then it decodes, with no probabilities and no confidence.
        assert_eq!(
            answer,
            DecisionAnswer::Choice {
                choice: "billing".to_owned(),
                probabilities: None,
                confidence: None
            }
        );
    }

    #[rstest::rstest]
    fn a_score_answer_decodes_with_its_score_probabilities_and_legend() {
        // Given a score answer in the documented shape.
        let raw = json!({
            "type": "score",
            "score": 1.99,
            "probabilities": {"0": 0.0, "1": 0.01, "2": 0.99},
            "legend": {"0": "can wait", "1": "this week", "2": "now"},
            "confidence": 0.99
        });

        // When decoding it.
        let answer: DecisionAnswer = serde_json::from_value(raw).expect("decode");

        // Then the score, the per-index probabilities, the legend, and the
        // confidence are all read.
        let DecisionAnswer::Score {
            score,
            probabilities,
            legend,
            confidence,
        } = answer
        else {
            panic!("expected a score answer");
        };
        assert_eq!(score, 1.99);
        assert_eq!(probabilities.expect("probabilities").get("2"), Some(&0.99));
        assert_eq!(
            legend.expect("legend").get("2").map(String::as_str),
            Some("now")
        );
        assert_eq!(confidence, Some(0.99));
    }

    #[rstest::rstest]
    fn a_score_answer_decodes_when_every_optional_field_is_omitted() {
        // Given a score answer carrying only the required `score`.
        let raw = json!({"type": "score", "score": 0.0});

        // When decoding it.
        let answer: DecisionAnswer = serde_json::from_value(raw).expect("decode");

        // Then it decodes, with every optional field absent.
        assert_eq!(
            answer,
            DecisionAnswer::Score {
                score: 0.0,
                probabilities: None,
                legend: None,
                confidence: None
            }
        );
    }

    #[rstest::rstest]
    fn a_refusal_answer_decodes_to_the_unit_refusal() {
        // Given a refusal answer, which carries only its type.
        let raw = json!({"type": "refusal"});

        // When decoding it.
        let answer: DecisionAnswer = serde_json::from_value(raw).expect("decode");

        // Then it is the refusal variant, and nothing else.
        assert_eq!(answer, DecisionAnswer::Refusal);
    }

    #[rstest::rstest]
    fn the_answer_kind_is_the_wire_discriminator() {
        // Given one answer of each kind.
        let answers = [
            DecisionAnswer::Noul {
                noul: 0.5,
                confidence: None,
            },
            DecisionAnswer::Choice {
                choice: "a".to_owned(),
                probabilities: None,
                confidence: None,
            },
            DecisionAnswer::Score {
                score: 1.0,
                probabilities: None,
                legend: None,
                confidence: None,
            },
            DecisionAnswer::Refusal,
        ];

        // When reading each one's kind.
        let kinds: Vec<&str> = answers.iter().map(DecisionAnswer::kind).collect();

        // Then each is its wire word.
        assert_eq!(kinds, ["noul", "choice", "score", "refusal"]);
    }

    #[rstest::rstest]
    fn a_refusal_round_trips_through_the_wire() {
        // Given a refusal answer.
        let answer = DecisionAnswer::Refusal;

        // When encoding and decoding it.
        let raw = serde_json::to_string(&answer).expect("encode");
        let back: DecisionAnswer = serde_json::from_str(&raw).expect("decode");

        // Then it is still the unit refusal, with no numeric field written.
        assert_eq!(raw, r#"{"type":"refusal"}"#);
        assert_eq!(back, DecisionAnswer::Refusal);
    }
}
