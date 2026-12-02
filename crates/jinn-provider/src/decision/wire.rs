//! The OpenRouter Decisions wire shape — encoding and decoding, in one place.
//!
//! The endpoint is alpha ("the shape may change"), so every byte of its
//! vocabulary lives in this module: the request body, the response envelope,
//! and the rule that a question key absent from the response is a
//! [`DecisionAnswer::Refusal`]. A change upstream is a one-file edit.

use std::collections::BTreeMap;

use error_stack::{Report, ResultExt as _};
use jinn_core_types::{DecisionAnswer, DecisionQuestion, DecisionState};
use serde::{Deserialize, Serialize};

use super::{DecisionError, DecisionReply};

/// The request body: `model`, `state`, and `questions`, exactly as
/// OpenRouter's `DecisionsRequest` names them.
#[derive(Debug, Serialize)]
pub struct DecisionRequestBody {
    /// The decision model's id.
    pub model: String,
    /// The state to evaluate: a string, object, or array.
    pub state: DecisionState,
    /// The questions, keyed by name.
    pub questions: BTreeMap<String, DecisionQuestion>,
}

/// The response envelope. Only `answers` and `model` are read; `id`,
/// `provider`, and `usage` are present upstream but are not decoded here.
#[derive(Debug, Deserialize)]
pub struct DecisionResponseBody {
    /// One answer per question key the provider answered.
    pub answers: BTreeMap<String, DecisionAnswer>,
    /// The model that served the request.
    pub model: String,
}

/// Encodes a request into the JSON text OpenRouter expects.
///
/// # Errors
///
/// Returns [`DecisionError::Request`] if the questions or state cannot be
/// serialized — in practice only a state value carrying a non-string map key.
pub fn encode_request(
    model: &str,
    state: &DecisionState,
    questions: &BTreeMap<String, DecisionQuestion>,
) -> Result<String, Report<DecisionError>> {
    let body = DecisionRequestBody {
        model: model.to_owned(),
        state: state.clone(),
        questions: questions.clone(),
    };
    serde_json::to_string(&body)
        .change_context(DecisionError::Request)
        .attach("failed to encode the decision request body")
}

/// Decodes a response body into a reply, with one answer per requested key.
///
/// A key the provider declined answers `{"type":"refusal"}`; a key it
/// omitted entirely is filled with the same refusal. Either way a missing
/// answer is never a number.
///
/// # Errors
///
/// Returns [`DecisionError::Decode`] when the body is not JSON, lacks
/// `answers` or `model`, or carries an answer whose `type` is not one of
/// `noul`, `choice`, `score`, or `refusal`.
pub fn decode_response(
    body: &str,
    requested: &BTreeMap<String, DecisionQuestion>,
) -> Result<DecisionReply, Report<DecisionError>> {
    let decoded: DecisionResponseBody = serde_json::from_str(body)
        .change_context(DecisionError::Decode)
        .attach("failed to decode the decision response")?;

    let answers = requested
        .keys()
        .map(|key| {
            let answer = decoded
                .answers
                .get(key)
                .cloned()
                .unwrap_or(DecisionAnswer::Refusal);
            (key.clone(), answer)
        })
        .collect();

    Ok(DecisionReply {
        answers,
        model: decoded.model,
    })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use super::*;
    use serde_json::json;

    fn questions() -> BTreeMap<String, DecisionQuestion> {
        [
            (
                "is_bug".to_owned(),
                DecisionQuestion::Noul {
                    instructions: "Is this a bug?".to_owned(),
                    criteria: None,
                },
            ),
            (
                "team".to_owned(),
                DecisionQuestion::Choice {
                    instructions: "Which team?".to_owned(),
                    criteria: [("payments".to_owned(), "Money.".to_owned())]
                        .into_iter()
                        .collect(),
                },
            ),
            (
                "urgency".to_owned(),
                DecisionQuestion::Score {
                    instructions: "How urgent?".to_owned(),
                    criteria: vec!["low".to_owned(), "high".to_owned()],
                },
            ),
        ]
        .into_iter()
        .collect()
    }

    #[rstest::rstest]
    fn the_request_body_is_model_state_and_questions() {
        // Given a model, an object state, and three questions.
        let state = json!({"ticket": "checkout is blank"});

        // When encoding the body.
        let body = encode_request("typesafe/jev-1.13", &state, &questions()).expect("encode");
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");

        // Then it is the documented shape, with the questions keyed by name.
        assert_eq!(
            value,
            json!({
                "model": "typesafe/jev-1.13",
                "state": {"ticket": "checkout is blank"},
                "questions": {
                    "is_bug": {"type": "noul", "instructions": "Is this a bug?"},
                    "team": {"type": "choice", "instructions": "Which team?", "criteria": {"payments": "Money."}},
                    "urgency": {"type": "score", "instructions": "How urgent?", "criteria": ["low", "high"]}
                }
            })
        );
    }

    #[rstest::rstest]
    fn a_string_state_encodes_as_a_bare_string() {
        // Given a plain-string state.
        let state = json!("a customer complaint");

        // When encoding the body.
        let body = encode_request("m", &state, &BTreeMap::new()).expect("encode");
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");

        // Then `state` is the string itself, not wrapped.
        assert_eq!(value["state"], json!("a customer complaint"));
    }

    #[rstest::rstest]
    fn the_documented_response_decodes_into_keyed_answers() {
        // Given the API reference's own response example.
        let body = r#"{
            "answers": {
                "is_bug": {"noul": 0.96, "type": "noul"},
                "team": {"choice": "payments", "confidence": 0.75, "probabilities": {"account": 0, "frontend": 0.16, "payments": 0.84}, "type": "choice"},
                "urgency": {"confidence": 0.99, "legend": {"0": "low", "1": "high"}, "probabilities": {"0": 0, "1": 0.99}, "score": 1.99, "type": "score"}
            },
            "id": "gen-dec-1",
            "model": "typesafe/jev-1.13-20260917",
            "provider": "TypeSafe",
            "usage": {"cost": 0.00002, "input_tokens": 476, "output_tokens": 70}
        }"#;

        // When decoding it.
        let reply = decode_response(body, &questions()).expect("decode");

        // Then each answer is under its key with the right kind, and the
        // model is the one the provider reports.
        assert!(matches!(
            reply.answers["is_bug"],
            DecisionAnswer::Noul { noul, .. } if (noul - 0.96).abs() < 1e-9
        ));
        assert!(matches!(
            reply.answers["team"],
            DecisionAnswer::Choice { ref choice, .. } if choice == "payments"
        ));
        assert!(matches!(
            reply.answers["urgency"],
            DecisionAnswer::Score { score, .. } if (score - 1.99).abs() < 1e-9
        ));
        assert_eq!(reply.model, "typesafe/jev-1.13-20260917");
    }

    #[rstest::rstest]
    fn a_refused_question_decodes_to_the_refusal_variant() {
        // Given a response where the provider refused one question and
        // answered another.
        let body = r#"{
            "answers": {
                "is_bug": {"noul": 0.92, "confidence": 0.92, "type": "noul"},
                "team": {"type": "refusal"}
            },
            "model": "m"
        }"#;

        // When decoding it.
        let reply = decode_response(body, &questions()).expect("decode");

        // Then the refused key is the unit refusal, and the answered one is
        // not.
        assert_eq!(reply.answers["team"], DecisionAnswer::Refusal);
        assert!(matches!(
            reply.answers["is_bug"],
            DecisionAnswer::Noul { .. }
        ));
    }

    #[rstest::rstest]
    fn a_question_key_absent_from_the_response_is_a_refusal() {
        // Given a response that omits a requested question entirely.
        let body = r#"{"answers": {"is_bug": {"noul": 0.5, "type": "noul"}}, "model": "m"}"#;

        // When decoding it.
        let reply = decode_response(body, &questions()).expect("decode");

        // Then every requested key is present, and the omitted ones are
        // refusals — never a number.
        assert_eq!(reply.answers.len(), 3);
        assert_eq!(reply.answers["team"], DecisionAnswer::Refusal);
        assert_eq!(reply.answers["urgency"], DecisionAnswer::Refusal);
    }

    #[rstest::rstest]
    fn a_body_without_answers_fails_to_decode() {
        // Given a 200 body that is JSON but not a decision response.
        let body = r#"{"ok": true}"#;

        // When decoding it.
        let result = decode_response(body, &questions());

        // Then it is a decode error rather than an empty reply.
        let report = result.expect_err("a body without answers must not decode");
        assert!(report.contains::<DecisionError>());
        assert!(matches!(
            report.downcast_ref::<DecisionError>(),
            Some(DecisionError::Decode)
        ));
    }

    #[rstest::rstest]
    fn a_body_with_an_unknown_answer_type_fails_to_decode() {
        // Given a body whose answer names a kind jinn does not know.
        let body = r#"{"answers": {"is_bug": {"type": "box", "box": {"top": 0}}}, "model": "m"}"#;

        // When decoding it.
        let result = decode_response(body, &questions());

        // Then it fails to decode rather than guessing an answer.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    fn a_non_json_body_fails_to_decode() {
        // Given a 200 body that is not JSON at all.
        let body = "<html>gateway</html>";

        // When decoding it.
        let result = decode_response(body, &questions());

        // Then it is a decode error.
        assert!(result.is_err());
    }
}
