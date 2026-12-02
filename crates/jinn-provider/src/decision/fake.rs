//! A fake decision service for tests.
//!
//! [`FakeDecisionService`] stands in for the OpenRouter wire: it returns the
//! scripted [`DecisionReply`] (or the scripted error) and records every
//! request it saw, so a test can assert on what crossed the trait boundary
//! without a network. Use [`FakeDecisionServiceFactory::with_reply`] to
//! script a successful answer and [`FakeDecisionServiceFactory::failing`] to
//! script a failure.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use error_stack::Report;
use jinn_core_types::{DecisionQuestion, DecisionState};
use parking_lot::Mutex;

use super::{
    DecisionError, DecisionReply, DecisionRequest, DecisionService, DecisionServiceFactory,
};

/// One request the fake received, as the caller sent it.
#[derive(Debug, Clone)]
pub struct RecordedDecision {
    /// The model the caller named.
    pub model: String,
    /// The state the caller passed.
    pub state: DecisionState,
    /// The questions the caller asked.
    pub questions: BTreeMap<String, DecisionQuestion>,
}

/// What the fake does on each call.
#[derive(Debug, Clone)]
enum Script {
    /// Answer with this reply.
    Reply(DecisionReply),
    /// Fail with this error kind.
    Fail(DecisionError),
}

/// A decision service that answers from a script and records what it saw.
pub struct FakeDecisionService {
    script: Script,
    seen: Arc<Mutex<Vec<RecordedDecision>>>,
    calls: Arc<AtomicUsize>,
}

impl FakeDecisionService {
    /// A service that answers `reply` to every call.
    #[must_use]
    pub fn with_reply(reply: DecisionReply) -> Self {
        Self {
            script: Script::Reply(reply),
            seen: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// A service that fails every call with `error`.
    #[must_use]
    pub fn failing(error: DecisionError) -> Self {
        Self {
            script: Script::Fail(error),
            seen: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Every request this service received, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<RecordedDecision> {
        self.seen.lock().clone()
    }

    /// How many calls this service received.
    #[must_use]
    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl DecisionService for FakeDecisionService {
    fn name(&self) -> &'static str {
        "fake-decisions"
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
    ) -> Result<DecisionReply, Report<DecisionError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().push(RecordedDecision {
            model: request.model.clone(),
            state: request.state.clone(),
            questions: request.questions.clone(),
        });
        match &self.script {
            Script::Reply(reply) => Ok(reply.clone()),
            Script::Fail(error) => Err(Report::new(error.clone())),
        }
    }
}

impl std::fmt::Debug for FakeDecisionService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeDecisionService")
            .field("script", &self.script)
            .finish_non_exhaustive()
    }
}

/// Factory that creates [`FakeDecisionService`] instances sharing one script
/// and one request log.
#[derive(Debug, Clone)]
pub struct FakeDecisionServiceFactory {
    script: Script,
    seen: Arc<Mutex<Vec<RecordedDecision>>>,
    calls: Arc<AtomicUsize>,
}

impl FakeDecisionServiceFactory {
    /// A factory whose services answer `reply` to every call.
    #[must_use]
    pub fn with_reply(reply: DecisionReply) -> Self {
        Self {
            script: Script::Reply(reply),
            seen: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// A factory whose services fail every call with `error`.
    #[must_use]
    pub fn failing(error: DecisionError) -> Self {
        Self {
            script: Script::Fail(error),
            seen: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Every request any service this factory created received, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<RecordedDecision> {
        self.seen.lock().clone()
    }

    /// How many calls every service this factory created received.
    #[must_use]
    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl DecisionServiceFactory for FakeDecisionServiceFactory {
    fn create(&self) -> Result<Box<dyn DecisionService>, Report<DecisionError>> {
        Ok(Box::new(FakeDecisionService {
            script: self.script.clone(),
            seen: Arc::clone(&self.seen),
            calls: Arc::clone(&self.calls),
        }))
    }

    fn name(&self) -> &'static str {
        "FakeDecisions"
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;
    use jinn_core_types::DecisionAnswer;

    fn request() -> DecisionRequest {
        DecisionRequest {
            model: "typesafe/jev-1.13".to_owned(),
            state: serde_json::json!("a complaint"),
            questions: [(
                "is_bug".to_owned(),
                DecisionQuestion::Noul {
                    instructions: "Is this a bug?".to_owned(),
                    criteria: None,
                },
            )]
            .into_iter()
            .collect(),
        }
    }

    fn reply() -> DecisionReply {
        DecisionReply {
            answers: [(
                "is_bug".to_owned(),
                DecisionAnswer::Noul {
                    noul: 0.9,
                    confidence: None,
                },
            )]
            .into_iter()
            .collect(),
            model: "typesafe/jev-1.13".to_owned(),
            usage: None,
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_fake_returns_its_scripted_reply() {
        // Given a fake scripted with one reply.
        let service = FakeDecisionService::with_reply(reply());

        // When asking a question.
        let answer = service.decide(&request()).await.expect("a reply");

        // Then the scripted reply comes back unchanged.
        assert_eq!(answer.answers.len(), 1);
        assert!(matches!(
            answer.answers["is_bug"],
            DecisionAnswer::Noul { .. }
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_fake_records_every_request_it_receives() {
        // Given a scripted fake.
        let service = FakeDecisionService::with_reply(reply());

        // When asking a question.
        let _ = service.decide(&request()).await.expect("a reply");

        // Then the request was recorded, with its model and questions.
        let seen = service.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].model, "typesafe/jev-1.13");
        assert!(seen[0].questions.contains_key("is_bug"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failing_fake_fails_with_its_scripted_error() {
        // Given a fake scripted to fail.
        let service = FakeDecisionService::failing(DecisionError::Provider);

        // When asking a question.
        let report = service
            .decide(&request())
            .await
            .expect_err("scripted failure");

        // Then the error is the scripted kind.
        assert!(matches!(
            report.downcast_ref::<DecisionError>(),
            Some(DecisionError::Provider)
        ));
    }

    #[rstest::rstest]
    fn the_factory_name_is_stable() {
        // Given the fake factory.
        let factory = FakeDecisionServiceFactory::with_reply(reply());

        // When reading its name.
        let name = factory.name();

        // Then it names the fake.
        assert_eq!(name, "FakeDecisions");
    }

    #[rstest::rstest]
    fn the_service_name_is_stable() {
        // Given a fake service.
        let service = FakeDecisionService::with_reply(reply());

        // When reading its name.
        let name = service.name();

        // Then it names the fake.
        assert_eq!(name, "fake-decisions");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn services_from_one_factory_share_one_request_log() {
        // Given a factory and two services created from it.
        let factory = FakeDecisionServiceFactory::with_reply(reply());
        let first = factory.create().expect("create");
        let second = factory.create().expect("create");

        // When each service answers one call.
        let _ = first.decide(&request()).await.expect("a reply");
        let _ = second.decide(&request()).await.expect("a reply");

        // Then the factory saw both, through the one shared log.
        assert_eq!(factory.call_count(), 2);
        assert_eq!(factory.requests().len(), 2);
    }
}
