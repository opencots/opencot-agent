// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Per-run todo list maintenance.
//!
//! `BackgroundTodoProcessor` keeps a small, ordered list of
//! `TodoItem`s reflecting the agent's current plan. It emits a
//! [`TodoContextUpdate`] whenever the list mutates so the agent loop
//! can splice the latest plan into the next user turn (mirrors VS
//! Code's `ITodoListContextProvider`).
//!
//! The processor is intentionally deterministic — given the same
//! observed `TodoUpdate` stream, it produces the same final
//! [`TodoList`]. The LLM is not consulted; the agent loop feeds the
//! processor explicit `TodoUpdate` events ("I just finished step 2",
//! "I'm now working on step 3").

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TodoList {
    pub items: Vec<TodoItem>,
}

impl TodoList {
    pub fn pending(&self) -> impl Iterator<Item = &TodoItem> {
        self.items
            .iter()
            .filter(|item| matches!(item.status, TodoStatus::Pending | TodoStatus::InProgress))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn active_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| {
                matches!(item.status, TodoStatus::Pending | TodoStatus::InProgress)
            })
            .count()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TodoUpdate {
    /// Replace the entire list. Always wins over individual ops.
    Replace { items: Vec<TodoItem> },
    /// Append a fresh item at the end (status defaults to Pending).
    Append { content: String },
    /// Mark the item with matching `content` as InProgress. First match wins.
    Start { content: String },
    /// Mark the item with matching `content` as Done. First match wins.
    Complete { content: String },
    /// Mark the item with matching `content` as Cancelled. First match wins.
    Cancel { content: String },
    /// Empty the list entirely.
    Clear,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TodoContextUpdate {
    pub list: TodoList,
    pub added: usize,
    pub removed: usize,
}

#[derive(Debug, Error)]
pub enum TodoError {
    #[error("todo list is full ({0} items max)")]
    Full(usize),
}

pub const MAX_ITEMS: usize = 32;

#[derive(Debug, Clone, Default)]
pub struct BackgroundTodoProcessor {
    list: TodoList,
    max_items: usize,
}

impl BackgroundTodoProcessor {
    pub fn new() -> Self {
        Self {
            list: TodoList::default(),
            max_items: MAX_ITEMS,
        }
    }

    pub fn with_max_items(max: usize) -> Self {
        Self {
            list: TodoList::default(),
            max_items: max,
        }
    }

    pub fn list(&self) -> &TodoList {
        &self.list
    }

    /// Apply an update and return a [`TodoContextUpdate`] so the agent
    /// loop can decide whether to splice the new plan into the next
    /// user turn. `added` counts net additions; `removed` counts net
    /// removals.
    pub fn apply(&mut self, update: TodoUpdate) -> Result<TodoContextUpdate, TodoError> {
        let before = self.list.items.len();
        match update {
            TodoUpdate::Replace { items } => {
                if items.len() > self.max_items {
                    return Err(TodoError::Full(self.max_items));
                }
                self.list = TodoList { items };
            }
            TodoUpdate::Clear => {
                self.list = TodoList::default();
            }
            TodoUpdate::Append { content } => {
                if self.list.items.len() >= self.max_items {
                    return Err(TodoError::Full(self.max_items));
                }
                self.list.items.push(TodoItem {
                    content,
                    status: TodoStatus::Pending,
                });
            }
            TodoUpdate::Start { content } => {
                if let Some(item) = self
                    .list
                    .items
                    .iter_mut()
                    .find(|item| item.content == content)
                {
                    item.status = TodoStatus::InProgress;
                }
            }
            TodoUpdate::Complete { content } => {
                if let Some(item) = self
                    .list
                    .items
                    .iter_mut()
                    .find(|item| item.content == content)
                {
                    item.status = TodoStatus::Done;
                }
            }
            TodoUpdate::Cancel { content } => {
                if let Some(item) = self
                    .list
                    .items
                    .iter_mut()
                    .find(|item| item.content == content)
                {
                    item.status = TodoStatus::Cancelled;
                }
            }
        }
        let after = self.list.items.len();
        Ok(TodoContextUpdate {
            list: self.list.clone(),
            added: after.saturating_sub(before),
            removed: before.saturating_sub(after),
        })
    }

    /// Render the list as a markdown block suitable for splicing into
    /// a user message. Lines for done/cancelled items are kept so the
    /// agent can see history; the marker differs (`[x]` vs `[ ]`).
    pub fn render_markdown(&self) -> String {
        if self.list.items.is_empty() {
            return String::new();
        }
        let mut out = String::from("# Plan\n");
        for item in &self.list.items {
            let marker = match item.status {
                TodoStatus::Pending => "[ ]",
                TodoStatus::InProgress => "[~]",
                TodoStatus::Done => "[x]",
                TodoStatus::Cancelled => "[-]",
            };
            out.push_str(&format!("- {marker} {}\n", item.content));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_processor_starts_empty() {
        let proc = BackgroundTodoProcessor::new();
        assert!(proc.list().is_empty());
        assert_eq!(proc.list().active_count(), 0);
    }

    #[test]
    fn replace_swaps_entire_list() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Replace {
            items: vec![
                TodoItem {
                    content: "a".into(),
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    content: "b".into(),
                    status: TodoStatus::Done,
                },
            ],
        })
        .unwrap();
        assert_eq!(proc.list().items.len(), 2);
        assert_eq!(proc.list().active_count(), 1);
    }

    #[test]
    fn append_adds_pending_item() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Append {
            content: "fix bug".into(),
        })
        .unwrap();
        proc.apply(TodoUpdate::Append {
            content: "write test".into(),
        })
        .unwrap();
        assert_eq!(proc.list().items.len(), 2);
        assert_eq!(proc.list().active_count(), 2);
        assert_eq!(proc.list().items[0].status, TodoStatus::Pending);
    }

    #[test]
    fn start_and_complete_track_progress() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Append {
            content: "task".into(),
        })
        .unwrap();
        proc.apply(TodoUpdate::Start {
            content: "task".into(),
        })
        .unwrap();
        assert_eq!(proc.list().items[0].status, TodoStatus::InProgress);
        proc.apply(TodoUpdate::Complete {
            content: "task".into(),
        })
        .unwrap();
        assert_eq!(proc.list().items[0].status, TodoStatus::Done);
        assert_eq!(proc.list().active_count(), 0);
    }

    #[test]
    fn cancel_keeps_item_but_marks_it_inactive() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Append {
            content: "won't do".into(),
        })
        .unwrap();
        proc.apply(TodoUpdate::Cancel {
            content: "won't do".into(),
        })
        .unwrap();
        assert_eq!(proc.list().items[0].status, TodoStatus::Cancelled);
        assert_eq!(proc.list().active_count(), 0);
    }

    #[test]
    fn clear_empties_the_list() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Append {
            content: "x".into(),
        })
        .unwrap();
        proc.apply(TodoUpdate::Clear).unwrap();
        assert!(proc.list().is_empty());
    }

    #[test]
    fn max_items_is_enforced() {
        let mut proc = BackgroundTodoProcessor::with_max_items(2);
        proc.apply(TodoUpdate::Append { content: "a".into() }).unwrap();
        proc.apply(TodoUpdate::Append { content: "b".into() }).unwrap();
        let err = proc
            .apply(TodoUpdate::Append { content: "c".into() })
            .unwrap_err();
        assert!(matches!(err, TodoError::Full(2)));
    }

    #[test]
    fn render_markdown_uses_status_markers() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Replace {
            items: vec![
                TodoItem {
                    content: "todo".into(),
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    content: "doing".into(),
                    status: TodoStatus::InProgress,
                },
                TodoItem {
                    content: "done".into(),
                    status: TodoStatus::Done,
                },
                TodoItem {
                    content: "skip".into(),
                    status: TodoStatus::Cancelled,
                },
            ],
        })
        .unwrap();
        let md = proc.render_markdown();
        assert!(md.contains("- [ ] todo"));
        assert!(md.contains("- [~] doing"));
        assert!(md.contains("- [x] done"));
        assert!(md.contains("- [-] skip"));
    }

    #[test]
    fn start_unknown_content_is_a_no_op() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Append {
            content: "real".into(),
        })
        .unwrap();
        proc.apply(TodoUpdate::Start {
            content: "ghost".into(),
        })
        .unwrap();
        assert_eq!(proc.list().items[0].status, TodoStatus::Pending);
    }

    #[test]
    fn active_count_only_counts_pending_and_in_progress() {
        let mut proc = BackgroundTodoProcessor::new();
        proc.apply(TodoUpdate::Replace {
            items: vec![
                TodoItem {
                    content: "p".into(),
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    content: "i".into(),
                    status: TodoStatus::InProgress,
                },
                TodoItem {
                    content: "d".into(),
                    status: TodoStatus::Done,
                },
                TodoItem {
                    content: "c".into(),
                    status: TodoStatus::Cancelled,
                },
            ],
        })
        .unwrap();
        assert_eq!(proc.list().active_count(), 2);
    }
}