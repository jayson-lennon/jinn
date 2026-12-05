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
//! **A question's kind can be left unstated.** Models routinely write a
//! question without its `type`, because the shape of `criteria` already
//! names the kind: an object carrying `true` and `false` can only be a
//! `noul`, any other object is a `choice`, and an array is a `score`. The
//! deserializer infers the tag from that shape and otherwise leaves a
//! tagged question exactly as it was written. A question that names a kind
//! is validated against that kind and never re-inferred.
//!
//! **A parse failure names the question.** The question object does not
//! carry its own name — the name is the map key the caller wrote — so the
//! error is composed where both are known: [`QuestionMap`] prefixes the key
//! onto serde's own message. Every entry point that reads questions reads
//! them through it, so the tool, `POST /decide`, and `jinn.llm.decide`
//! answer one wording.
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
/// Decoding accepts the tag unstated when `criteria` names the kind — see
/// [`infer_question_kind`] — and otherwise validates against the tag
/// written. The tag is always written back, so a question decoded without
/// one encodes with the kind it was inferred to be.
#[derive(Debug, Clone, PartialEq, Serialize)]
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

/// The question exactly as a tagged wire object names it, kept private so
/// [`DecisionQuestion`] can hand a resolved value to serde's own derived
/// deserializer. Deserializing the public type from inside itself would
/// recurse; this mirror is where the per-field validation — a missing
/// `instructions`, a `criteria` of the wrong shape — actually happens.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum TaggedQuestion {
    Noul {
        instructions: String,
        #[serde(default)]
        criteria: Option<NoulCriteria>,
    },
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
    },
    Score {
        instructions: String,
        criteria: Vec<String>,
    },
}

impl From<TaggedQuestion> for DecisionQuestion {
    fn from(tagged: TaggedQuestion) -> Self {
        match tagged {
            TaggedQuestion::Noul {
                instructions,
                criteria,
            } => DecisionQuestion::Noul {
                instructions,
                criteria,
            },
            TaggedQuestion::Choice {
                instructions,
                criteria,
            } => DecisionQuestion::Choice {
                instructions,
                criteria,
            },
            TaggedQuestion::Score {
                instructions,
                criteria,
            } => DecisionQuestion::Score {
                instructions,
                criteria,
            },
        }
    }
}

impl<'de> Deserialize<'de> for DecisionQuestion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let raw = infer_question_kind(raw).map_err(serde::de::Error::custom)?;
        TaggedQuestion::deserialize(raw)
            .map(DecisionQuestion::from)
            .map_err(serde::de::Error::custom)
    }
}

/// Gives a question without a `type` the tag its `criteria` shape names,
/// and returns any other question untouched.
///
/// A present `type` is never second-guessed: the question goes to the
/// derived deserializer as written, which validates `criteria` against the
/// named kind. An absent `type` is filled in from `criteria` alone — an
/// object with `true` and `false` keys is `noul`, any other non-empty
/// object is `choice`, and a non-empty array is `score`. Nothing else can
/// name a kind, so a missing, empty, or scalar `criteria` is an error that
/// says what was received.
///
/// # Errors
///
/// Returns a sentence when the value is not an object, or when it carries
/// neither a `type` nor a `criteria` that names a kind. The sentence is
/// written to be prefixed with the question's key by [`QuestionMap`].
fn infer_question_kind(raw: serde_json::Value) -> Result<serde_json::Value, String> {
    let serde_json::Value::Object(mut fields) = raw else {
        return Err(format!(
            "is not an object: it is {}, and a question must be an object",
            json_shape(&raw)
        ));
    };
    if let Some(tag) = fields.get("type") {
        return check_named_kind(tag).map(|()| serde_json::Value::Object(fields));
    }
    let Some(criteria) = fields.get("criteria") else {
        return Err(
            "has no `type` and no `criteria`, so its kind cannot be inferred: give it a \
             `type`, or a `criteria` — `{\"true\": …, \"false\": …}` for noul, `{name: \
             description}` for choice, or an array of levels for score"
                .to_owned(),
        );
    };
    let kind = match criteria {
        serde_json::Value::Object(options)
            if options.contains_key("true") && options.contains_key("false") =>
        {
            "noul"
        }
        serde_json::Value::Object(options) if !options.is_empty() => "choice",
        serde_json::Value::Array(levels) if !levels.is_empty() => "score",
        other => {
            return Err(format!(
                "has no `type` and a `criteria` that is {}, so its kind cannot be inferred: \
                 an object with `true` and `false` keys is a noul, any other object is a \
                 choice, and an array is a score",
                json_shape(other)
            ));
        }
    };
    fields.insert(
        "type".to_owned(),
        serde_json::Value::String(kind.to_owned()),
    );
    Ok(serde_json::Value::Object(fields))
}

/// Refuses a `type` that names no kind jinn answers.
///
/// Every unsupported word reads the same sentence, so `box` — the one a
/// model is likeliest to reach for, having seen it in the provider's docs —
/// is refused by name alongside the three kinds that are supported, rather
/// than as an anonymous unknown variant.
///
/// # Errors
///
/// Returns a sentence naming the word received and the three supported
/// kinds, when `tag` is not one of `noul`, `choice`, `score`.
fn check_named_kind(tag: &serde_json::Value) -> Result<(), String> {
    match tag.as_str() {
        Some("noul" | "choice" | "score") => Ok(()),
        Some(word) => Err(format!(
            "names the kind `{word}`, but jinn supports `noul`, `choice`, and `score` only"
        )),
        None => Err(format!(
            "has a `type` that is {}, but it must be one of `noul`, `choice`, `score`",
            json_shape(tag)
        )),
    }
}

/// The word for a JSON value's shape, with `empty` spelled out so `{}` is
/// never described as merely an object — an object is otherwise inferable.
fn json_shape(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Object(fields) if fields.is_empty() => "an empty object",
        serde_json::Value::Object(_) => "an object",
        serde_json::Value::Array(items) if items.is_empty() => "an empty array",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Null => "null",
    }
}

/// The questions of one decision call, keyed by the name the answers are
/// keyed by — the map every entry point reads questions through.
///
/// It exists for its `Deserialize`: a question that fails to parse is
/// reported as ``question `<key>`: <serde's message>`` rather than as an
/// anonymous field error, so a model or a curl caller is told *which*
/// question to fix. A map written in Rust is built with [`QuestionMap::new`]
/// or `From`/`Into` on the plain map.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct QuestionMap(pub BTreeMap<String, DecisionQuestion>);

impl QuestionMap {
    /// An empty map.
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }
}

impl From<BTreeMap<String, DecisionQuestion>> for QuestionMap {
    fn from(map: BTreeMap<String, DecisionQuestion>) -> Self {
        Self(map)
    }
}

impl From<QuestionMap> for BTreeMap<String, DecisionQuestion> {
    fn from(map: QuestionMap) -> Self {
        map.0
    }
}

impl std::ops::Deref for QuestionMap {
    type Target = BTreeMap<String, DecisionQuestion>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'de> Deserialize<'de> for QuestionMap {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // Every question is buffered whole before it is parsed, so a
        // failure can be caught here — where its key is known — and the key
        // written into the message, rather than surfacing as an anonymous
        // error from deep inside the derived deserializer.
        let raw = BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
        let mut questions = BTreeMap::new();
        for (key, value) in raw {
            let question = DecisionQuestion::deserialize(value)
                .map_err(|error| serde::de::Error::custom(format!("question `{key}`: {error}")))?;
            questions.insert(key, question);
        }
        Ok(QuestionMap(questions))
    }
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
    fn an_untagged_question_with_true_and_false_criteria_decodes_as_noul() {
        // Given a question with no `type` whose criteria names both outcomes.
        let raw = json!({"instructions": "Is this a bug?", "criteria": {"true": "broken", "false": "fine"}});

        // When decoding it.
        let question: DecisionQuestion = serde_json::from_value(raw).expect("decode");

        // Then it is the noul the shape names, carrying the criteria.
        assert_eq!(
            question,
            DecisionQuestion::Noul {
                instructions: "Is this a bug?".to_owned(),
                criteria: Some(NoulCriteria {
                    r#true: "broken".to_owned(),
                    r#false: "fine".to_owned(),
                }),
            }
        );
    }

    #[rstest::rstest]
    fn an_untagged_question_with_an_option_object_decodes_as_choice() {
        // Given a question with no `type` whose criteria maps option names
        // to descriptions.
        let raw = json!({"instructions": "Which team?", "criteria": {"billing": "money", "support": "how-to"}});

        // When decoding it.
        let question: DecisionQuestion = serde_json::from_value(raw).expect("decode");

        // Then it is the choice the shape names.
        assert_eq!(
            question,
            DecisionQuestion::Choice {
                instructions: "Which team?".to_owned(),
                criteria: [
                    ("billing".to_owned(), "money".to_owned()),
                    ("support".to_owned(), "how-to".to_owned()),
                ]
                .into_iter()
                .collect(),
            }
        );
    }

    #[rstest::rstest]
    fn an_untagged_question_with_an_array_criteria_decodes_as_score() {
        // Given a question with no `type` whose criteria is a list of levels.
        let raw = json!({"instructions": "How urgent?", "criteria": ["can wait", "now"]});

        // When decoding it.
        let question: DecisionQuestion = serde_json::from_value(raw).expect("decode");

        // Then it is the score the shape names, levels in order.
        assert_eq!(
            question,
            DecisionQuestion::Score {
                instructions: "How urgent?".to_owned(),
                criteria: vec!["can wait".to_owned(), "now".to_owned()],
            }
        );
    }

    #[rstest::rstest]
    fn an_inferred_question_encodes_with_its_inferred_tag() {
        // Given a question decoded without a tag.
        let question: DecisionQuestion = serde_json::from_value(json!({
            "instructions": "Which team?",
            "criteria": {"billing": "money"}
        }))
        .expect("decode");

        // When encoding it.
        let value = serde_json::to_value(&question).expect("encode");

        // Then the tag is on the wire — the shape the provider already gets.
        assert_eq!(value.get("type"), Some(&json!("choice")));
    }

    #[rstest::rstest]
    fn an_untagged_object_with_only_one_noul_key_decodes_as_choice() {
        // Given a question with no `type` whose criteria carries `true`
        // alone — which is not the two-key shape that names a noul.
        let raw = json!({"instructions": "Is it late?", "criteria": {"true": "past the deadline"}});

        // When decoding it.
        let question: DecisionQuestion = serde_json::from_value(raw).expect("decode");

        // Then the lone key reads as one option of a choice, not as a
        // half-formed noul.
        assert!(
            matches!(question, DecisionQuestion::Choice { criteria, .. } if criteria.contains_key("true"))
        );
    }

    #[rstest::rstest]
    fn a_tagged_noul_question_decodes_as_written() {
        // Given a noul question that states its kind.
        let raw = json!({"type": "noul", "instructions": "Is this spam?"});

        // When decoding it.
        let question: DecisionQuestion = serde_json::from_value(raw).expect("decode");

        // Then it is the noul it said it was, criteria absent.
        assert_eq!(
            question,
            DecisionQuestion::Noul {
                instructions: "Is this spam?".to_owned(),
                criteria: None,
            }
        );
    }

    #[rstest::rstest]
    fn a_tagged_score_question_decodes_as_written() {
        // Given a score question that states its kind.
        let raw =
            json!({"type": "score", "instructions": "How urgent?", "criteria": ["low", "high"]});

        // When decoding it.
        let question: DecisionQuestion = serde_json::from_value(raw).expect("decode");

        // Then it is the score it said it was.
        assert!(
            matches!(question, DecisionQuestion::Score { criteria, .. } if criteria == ["low", "high"])
        );
    }

    #[rstest::rstest]
    #[should_panic(expected = "has no `type` and no `criteria`")]
    fn an_untagged_question_with_no_criteria_fails_saying_so() {
        // Given a question with neither a type nor a criteria.
        let raw = json!({"instructions": "Is this a bug?"});

        // When decoding it.
        // Then it fails, naming what is missing.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "has no `type` and a `criteria` that is a string")]
    fn an_untagged_question_with_a_string_criteria_fails_naming_the_shape() {
        // Given a question whose criteria is a scalar.
        let raw = json!({"instructions": "Is this a bug?", "criteria": "yes or no"});

        // When decoding it.
        // Then it fails, naming the shape it received.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "has no `type` and a `criteria` that is an empty object")]
    fn an_untagged_question_with_an_empty_object_criteria_fails_naming_the_shape() {
        // Given a question whose criteria is `{}` — an object, but one that
        // names no option and so no kind.
        let raw = json!({"instructions": "Which team?", "criteria": {}});

        // When decoding it.
        // Then it fails, naming the shape as empty rather than as an object.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "has no `type` and a `criteria` that is an empty array")]
    fn an_untagged_question_with_an_empty_array_criteria_fails_naming_the_shape() {
        // Given a question whose criteria is `[]` — no level, so no scale.
        let raw = json!({"instructions": "How urgent?", "criteria": []});

        // When decoding it.
        // Then it fails, naming the shape as empty.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(
        expected = "names the kind `box`, but jinn supports `noul`, `choice`, and `score` only"
    )]
    fn a_box_question_fails_naming_the_supported_kinds() {
        // Given a question naming the `box` kind, which jinn does not answer.
        let raw = json!({"type": "box", "instructions": "Where is the button?"});

        // When decoding it.
        // Then it is refused by name, beside the three kinds that are supported.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(
        expected = "names the kind `banana`, but jinn supports `noul`, `choice`, and `score` only"
    )]
    fn a_question_with_an_unknown_type_fails_naming_the_word() {
        // Given a question whose type is a word no kind is named by.
        let raw = json!({"type": "banana", "instructions": "Is this a bug?"});

        // When decoding it.
        // Then it is refused, naming the word.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "has a `type` that is a number")]
    fn a_question_whose_type_is_not_a_word_fails_naming_its_shape() {
        // Given a question whose type is not a string at all.
        let raw = json!({"type": 3, "instructions": "Is this a bug?"});

        // When decoding it.
        // Then it is refused, naming the shape it received.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "missing field `instructions`")]
    fn a_tagged_question_missing_its_instructions_fails_naming_the_field() {
        // Given a noul question with no instructions.
        let raw = json!({"type": "noul", "criteria": {"true": "t", "false": "f"}});

        // When decoding it.
        // Then it fails, naming the field.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "invalid type: sequence, expected a map")]
    fn a_choice_question_with_an_array_criteria_fails_naming_the_shape_it_needs() {
        // Given a choice question whose criteria is an array, which is the
        // score shape.
        let raw = json!({"type": "choice", "instructions": "Which team?", "criteria": ["a", "b"]});

        // When decoding it.
        // Then it fails rather than falling through to another kind.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "invalid type: map, expected a sequence")]
    fn a_score_question_with_an_object_criteria_fails_naming_the_shape_it_needs() {
        // Given a score question whose criteria is an object.
        let raw = json!({"type": "score", "instructions": "How urgent?", "criteria": {"low": "l"}});

        // When decoding it.
        // Then it fails rather than falling through to another kind.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    #[rstest::rstest]
    #[should_panic(expected = "missing field `false`")]
    fn a_noul_question_whose_criteria_lacks_false_fails_naming_the_field() {
        // Given a noul question whose criteria carries only `true`.
        let raw = json!({"type": "noul", "instructions": "Is it late?", "criteria": {"true": "past the deadline"}});

        // When decoding it.
        // Then it fails, naming the field the noul criteria requires.
        let _: DecisionQuestion = serde_json::from_value(raw).expect("fails");
    }

    /// Decodes a questions map, returning serde's message on failure.
    fn decode_questions(raw: serde_json::Value) -> Result<QuestionMap, String> {
        serde_json::from_value::<QuestionMap>(raw).map_err(|error| error.to_string())
    }

    #[rstest::rstest]
    fn a_failed_question_names_its_key() {
        // Given a questions map whose one question has no type and no
        // criteria.
        let raw = json!({"is_bug": {"instructions": "Is this a bug?"}});

        // When decoding the map.
        let error = decode_questions(raw).expect_err("the question has no kind");

        // Then the message names the question, then says why it failed.
        assert!(error.contains("question `is_bug`"), "got: {error}");
        assert!(
            error.contains("has no `type` and no `criteria`"),
            "got: {error}"
        );
    }

    #[rstest::rstest]
    fn the_key_of_a_failing_question_is_the_one_that_failed() {
        // Given a valid question and a broken one, under different keys.
        let raw = json!({
            "fine": {"type": "noul", "instructions": "ok"},
            "broken": {"type": "box", "instructions": "no"}
        });

        // When decoding the map.
        let error = decode_questions(raw).expect_err("one question is broken");

        // Then the key named is the broken one's.
        assert!(error.contains("question `broken`"), "got: {error}");
        assert!(!error.contains("question `fine`"), "got: {error}");
    }

    #[rstest::rstest]
    fn a_questions_map_decodes_with_its_keys() {
        // Given a map mixing a tagged and an inferred question.
        let raw = json!({
            "is_bug": {"type": "noul", "instructions": "Is this a bug?"},
            "team": {"instructions": "Which team?", "criteria": {"billing": "money"}}
        });

        // When decoding the map.
        let questions = decode_questions(raw).expect("both decode");

        // Then both are present under their keys, each of its own kind.
        assert!(matches!(
            questions.get("is_bug"),
            Some(DecisionQuestion::Noul { .. })
        ));
        assert!(matches!(
            questions.get("team"),
            Some(DecisionQuestion::Choice { .. })
        ));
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
