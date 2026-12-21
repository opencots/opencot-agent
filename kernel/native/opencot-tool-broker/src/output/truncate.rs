// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputLimit {
    pub limit: usize,
    pub actual: usize,
}
pub fn truncate_output(value: &str, limit: usize) -> Result<String, OutputLimit> {
    if value.len() > limit {
        Err(OutputLimit {
            limit,
            actual: value.len(),
        })
    } else {
        Ok(value.to_owned())
    }
}
