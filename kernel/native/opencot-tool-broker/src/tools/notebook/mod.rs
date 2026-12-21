// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Notebook helpers shared by `get_notebook_summary` and
//! `read_notebook_cell_output`.
//!
//! `.ipynb` is a JSON document (format v4). We don't need the full
//! nbformat machinery — we parse the schema we actually use and skip
//! everything else. The two consumers need different slices, so the
//! shared helpers are `parse_notebook`, `cell_source`, and
//! `cell_kind_str`.

pub mod edit_notebook_file;
pub mod get_notebook_summary;
pub mod read_notebook_cell_output;
pub mod run_notebook_cell;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Notebook {
    #[serde(default)]
    pub cells: Vec<Cell>,
    #[serde(default)]
    pub metadata: NotebookMetadata,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct NotebookMetadata {
    #[serde(default)]
    pub kernelspec: Option<KernelSpec>,
    #[serde(default)]
    pub language_info: Option<LanguageInfo>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct KernelSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LanguageInfo {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Cell {
    #[serde(default, rename = "cell_type")]
    pub kind: String,
    #[serde(default)]
    pub source: SourceField,
    #[serde(default)]
    pub outputs: Vec<Value>,
    #[serde(default)]
    pub execution_count: Option<Value>,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum SourceField {
    Multi(Vec<String>),
    Single(String),
    Empty,
}

impl Default for SourceField {
    fn default() -> Self {
        SourceField::Empty
    }
}

impl<'de> Deserialize<'de> for SourceField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        Ok(match v {
            Value::String(s) => SourceField::Single(s),
            Value::Array(arr) => SourceField::Multi(
                arr.into_iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect(),
            ),
            _ => SourceField::Empty,
        })
    }
}

impl SourceField {
    pub fn to_string(&self) -> String {
        match self {
            SourceField::Empty => String::new(),
            SourceField::Single(s) => s.clone(),
            SourceField::Multi(parts) => parts.join(""),
        }
    }

    pub fn line_count(&self) -> usize {
        let text = self.to_string();
        if text.is_empty() {
            return 0;
        }
        let newlines = text.matches('\n').count();
        if text.ends_with('\n') {
            newlines
        } else {
            newlines + 1
        }
    }
}

pub fn parse_notebook(bytes: &[u8]) -> Result<Notebook, serde_json::Error> {
    serde_json::from_slice::<Notebook>(bytes)
}

pub fn cell_kind_str(kind: &str) -> &str {
    match kind {
        "code" => "code",
        "markdown" => "markdown",
        "raw" => "raw",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_notebook() {
        let json = r##"{
            "cells": [
                {"cell_type": "markdown", "source": ["# Title\n"]},
                {"cell_type": "code", "source": "print('hi')\n", "outputs": [], "execution_count": null}
            ],
            "metadata": {
                "kernelspec": {"name": "python3", "display_name": "Python 3"},
                "language_info": {"name": "python"}
            }
        }"##;
        let nb = parse_notebook(json.as_bytes()).unwrap();
        assert_eq!(nb.cells.len(), 2);
        assert_eq!(nb.cells[0].kind, "markdown");
        assert_eq!(nb.cells[1].kind, "code");
        assert_eq!(
            nb.metadata.kernelspec.as_ref().unwrap().display_name.as_deref(),
            Some("Python 3")
        );
    }

    #[test]
    fn source_field_handles_array_and_string() {
        let json = r##"{"cells": [
            {"cell_type": "code", "source": ["line1\n", "line2\n"]},
            {"cell_type": "code", "source": "single\n"}
        ]}"##;
        let nb = parse_notebook(json.as_bytes()).unwrap();
        assert!(matches!(nb.cells[0].source, SourceField::Multi(_)));
        assert!(matches!(nb.cells[1].source, SourceField::Single(_)));
        assert_eq!(nb.cells[0].source.to_string(), "line1\nline2\n");
        assert_eq!(nb.cells[1].source.to_string(), "single\n");
    }
}