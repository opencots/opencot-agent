// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde_json::Value;

use crate::HostState;

pub(crate) fn route(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    match method {
        "task.create" => Some(crate::create_task(state, params)),
        "task.start" => Some(crate::start_task(state, params)),
        "task.get" => Some(crate::get_task(state, params)),
        "task.list" => Some(crate::list_tasks(state, params)),
        "task.send" => Some(crate::send_task_input(state, params)),
        "task.input.list" => Some(crate::list_task_inputs(state, params)),
        "task.input.consume" => Some(crate::consume_task_input(state, params)),
        "task.stop" => Some(crate::stop_task(state, params)),
        "task.complete" => Some(crate::complete_task(state, params)),
        "task.event.append" => Some(crate::append_task_event(state, params)),
        _ => None,
    }
}
