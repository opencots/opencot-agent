// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::{ProtocolError, ProtocolErrorCode, ProtocolResult, TrustLevel, TrustPolicy};

pub fn parse_trust(value: &str) -> ProtocolResult<TrustLevel> {
    match value {
        "development" => Ok(TrustLevel::Development),
        "workspace" => Ok(TrustLevel::Workspace),
        "trusted" => Ok(TrustLevel::Trusted),
        "untrusted" => Ok(TrustLevel::Untrusted),
        _ => Err(ProtocolError::new(
            ProtocolErrorCode::PermissionDenied,
            "plugin trust is unknown",
            false,
        )),
    }
}

pub fn authorize_tool_contribution(policy: &TrustPolicy, actual: TrustLevel) -> ProtocolResult<()> {
    if policy.allows(actual, policy.tool_minimum_trust) {
        Ok(())
    } else {
        Err(ProtocolError::new(
            ProtocolErrorCode::PermissionDenied,
            "plugin trust does not permit tool contributions",
            false,
        ))
    }
}
