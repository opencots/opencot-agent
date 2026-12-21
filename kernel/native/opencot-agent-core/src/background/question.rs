// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `BackgroundQuestionGenerator` — generates clarifying questions when
//! the agent's confidence is below a threshold.
//!
//! Like [`super::summarizer::BackgroundSummarizer`], this is a pure
//! helper: the `ToolCallingLoop` decides when to call it.

use crate::agent::types::{AgentRunSettings, LlmEvent, LlmRequest};
use crate::context::messages::AgentMessage;
use crate::ports::LlmPort;
use opencot_protocol::{LaneId, RunId, SessionId};
use serde_json::json;
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct QuestionConfig {
    /// Confidence threshold below which a question is generated.
    pub confidence_threshold: f64,
}

impl Default for QuestionConfig {
    fn default() -> Self {
        Self {
            confidence_threshold: 0.6,
        }
    }
}

#[derive(Debug, Error)]
pub enum QuestionError {
    #[error("question generator: LLM call failed: {0}")]
    Llm(String),
    #[error("question generator: cancelled")]
    Cancelled,
    #[error("question generator: malformed response")]
    Malformed,
}

#[derive(Debug, Clone)]
pub struct QuestionContext {
    pub summary: String,
    pub confidence: f64,
    pub user_message: String,
}

#[derive(Debug, Clone)]
pub struct GeneratedQuestion {
    pub question: String,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct BackgroundQuestionGenerator {
    config: QuestionConfig,
    llm_port: Arc<dyn LlmPort>,
}

impl BackgroundQuestionGenerator {
    pub fn new(config: QuestionConfig, llm_port: Arc<dyn LlmPort>) -> Self {
        Self { config, llm_port }
    }

    pub fn should_ask(&self, context: &QuestionContext) -> bool {
        context.confidence < self.config.confidence_threshold
    }

    pub async fn generate(
        &self,
        context: &QuestionContext,
        cancel: CancellationToken,
    ) -> Result<Option<GeneratedQuestion>, QuestionError> {
        if !self.should_ask(context) {
            return Ok(None);
        }
        if cancel.is_cancelled() {
            return Err(QuestionError::Cancelled);
        }

        let prompt = format!(
            "The user's request is ambiguous. Confidence: {:.2}. \
             Context: {}\n\n\
             Generate a clarifying question to ask the user. \
             Return only the question text, nothing else.",
            context.confidence, context.summary
        );

        let request = LlmRequest {
            session_id: SessionId::new("question"),
            lane_id: LaneId::new("question"),
            run_id: RunId::new("question"),
            messages: vec![AgentMessage::user(prompt)],
            tools: Vec::new(),
            model: None,
            settings: AgentRunSettings::default(),
        };

        let mut stream = self
            .llm_port
            .stream(request, cancel.clone())
            .await
            .map_err(|error| QuestionError::Llm(error.to_string()))?;

        let mut question = String::new();
        loop {
            let event = crate::agent::stream::next_event(&mut stream, &cancel)
                .await
                .map_err(|error| QuestionError::Llm(error.to_string()))?;
            match event {
                Some(LlmEvent::TextDelta { text }) => {
                    question.push_str(&text);
                }
                Some(LlmEvent::ThinkingDelta { .. }) => {}
                Some(LlmEvent::ToolCall { .. }) => {
                    return Err(QuestionError::Malformed);
                }
                Some(LlmEvent::Usage { .. }) => {}
                Some(LlmEvent::Completed) | None => break,
            }
        }

        if question.trim().is_empty() {
            return Err(QuestionError::Malformed);
        }

        Ok(Some(GeneratedQuestion {
            question: question.trim().to_string(),
            confidence: context.confidence,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::types::{LlmEvent, LlmRequest, ToolCallRequest};
    use crate::ports::{LlmPort, LlmStream, ToolPort};
    use crate::agent::types::{ToolDefinition, ToolResult, ToolScope};
    use async_trait::async_trait;
    use futures_util::stream::iter;
    use opencot_protocol::{
        LaneId, PermissionMode, RunId, SessionId, ToolInvocationId,
    };
    use serde_json::{json, Value};
    use std::sync::Mutex;

    #[derive(Debug)]
    struct StubLlm {
        responses: Mutex<Vec<String>>,
    }

    impl StubLlm {
        fn new(responses: Vec<String>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    #[async_trait]
    impl LlmPort for StubLlm {
        async fn stream(
            &self,
            _request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<LlmStream, crate::error::AgentError> {
            let next = self.responses.lock().unwrap().remove(0);
            let events = vec![
                LlmEvent::TextDelta { text: next },
                LlmEvent::Completed,
            ];
            let stream: LlmStream = Box::pin(iter(events.into_iter().map(Ok)));
            Ok(stream)
        }
    }

    #[tokio::test]
    async fn skips_when_confidence_high() {
        let llm = Arc::new(StubLlm::new(Vec::new()));
        let generator = BackgroundQuestionGenerator::new(QuestionConfig::default(), llm);
        let context = QuestionContext {
            summary: "Clear request".to_string(),
            confidence: 0.8,
            user_message: "Read file foo.txt".to_string(),
        };
        let result = generator
            .generate(&context, CancellationToken::new())
            .await
            .unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn generates_question_when_confidence_low() {
        let llm = Arc::new(StubLlm::new(vec!["Which file do you mean?".to_string()]));
        let generator = BackgroundQuestionGenerator::new(QuestionConfig::default(), llm);
        let context = QuestionContext {
            summary: "Ambiguous request".to_string(),
            confidence: 0.4,
            user_message: "Read the file".to_string(),
        };
        let result = generator
            .generate(&context, CancellationToken::new())
            .await
            .unwrap();
        assert!(result.is_some());
        let question = result.unwrap();
        assert_eq!(question.question, "Which file do you mean?");
        assert_eq!(question.confidence, 0.4);
    }

    #[tokio::test]
    async fn rejects_empty_response() {
        let llm = Arc::new(StubLlm::new(vec![String::new()]));
        let generator = BackgroundQuestionGenerator::new(QuestionConfig::default(), llm);
        let context = QuestionContext {
            summary: "Ambiguous".to_string(),
            confidence: 0.3,
            user_message: "Do it".to_string(),
        };
        let err = generator
            .generate(&context, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, QuestionError::Malformed));
    }
}
