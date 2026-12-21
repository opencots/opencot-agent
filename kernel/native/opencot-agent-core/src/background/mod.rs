// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Background services that run alongside the agent loop.
//!
//! - [`summarizer::BackgroundSummarizer`] — compacts message history
//!   when context usage crosses the configured threshold.
//! - [`todo::BackgroundTodoProcessor`] — maintains a per-run todo
//!   list and emits context-fragment updates.
//! - [`backoff::BackOffTracker`] — double-axis exponential backoff
//!   (elapsed time + retry count) for transient LLM / tool failures.

pub mod backoff;
pub mod question;
pub mod summarizer;
pub mod todo;

pub use backoff::{BackOffAction, BackOffDecision, BackOffTracker, RetryClass};
pub use question::{BackgroundQuestionGenerator, GeneratedQuestion, QuestionContext};
pub use summarizer::{BackgroundSummarizer, SummarizerConfig, SummarizerError};
pub use todo::{
    BackgroundTodoProcessor, TodoContextUpdate, TodoError, TodoItem, TodoList, TodoStatus,
    TodoUpdate,
};