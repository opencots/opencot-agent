// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified by OpenCoT Agent contributors, 2026-12-23: expose unanswered turn status.

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn opens_legacy_logical_sessions_before_creating_workspace_index() {
        let directory = tempdir().unwrap();
        let database = directory.path().join("legacy.sqlite");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE logical_sessions (
                   id TEXT PRIMARY KEY,
                   runtime TEXT NOT NULL,
                   project_path TEXT,
                   title TEXT NOT NULL DEFAULT '',
                   status TEXT NOT NULL DEFAULT 'idle',
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );",
            )
            .unwrap();
        drop(connection);

        let state = HostState::open(&database).unwrap();
        let columns: Vec<String> = state
            .runtime
            .prepare("PRAGMA table_info(logical_sessions)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(columns.iter().any(|column| column == "workspace_id"));
        let index_count: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM sqlite_master
                 WHERE type='index' AND name='idx_logical_sessions_workspace'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 1);
    }

    #[test]
    fn opens_legacy_schema_migrations_without_applied_at() {
        let directory = tempdir().unwrap();
        let database = directory.path().join("legacy.sqlite");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY)",
                [],
            )
            .unwrap();
        connection
            .execute("INSERT INTO schema_migrations (version) VALUES (1)", [])
            .unwrap();
        drop(connection);
        let memory_database = directory.path().join("memory.sqlite");
        let memory_connection = Connection::open(&memory_database).unwrap();
        memory_connection
            .execute(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY)",
                [],
            )
            .unwrap();
        memory_connection
            .execute("INSERT INTO schema_migrations (version) VALUES (1)", [])
            .unwrap();
        drop(memory_connection);

        let state = HostState::open(&database).unwrap();
        assert_eq!(
            storage::migrations::current_schema_version(&state.runtime).unwrap(),
            storage::migrations::RUNTIME_SCHEMA_VERSION
        );
        let applied_at_columns: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM pragma_table_info('schema_migrations') WHERE name='applied_at'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(applied_at_columns, 1);
        assert_eq!(
            storage::migrations::current_memory_schema_version(&state.memory).unwrap(),
            storage::migrations::MEMORY_SCHEMA_VERSION
        );
        let memory_applied_at_columns: i64 = state
            .memory
            .query_row(
                "SELECT count(*) FROM pragma_table_info('schema_migrations') WHERE name='applied_at'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(memory_applied_at_columns, 1);
    }

    #[test]
    fn creates_sessions_turns_and_messages_through_rpc_dispatch() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();

        let created = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session.create",
                "params": {"sessionId": "s1", "runtime": "pi", "projectPath": "D:/project"}
            }),
        )
        .unwrap();
        assert_eq!(created["result"]["session"]["id"], "s1");

        let settings = dispatch(&mut state, json!({
            "jsonrpc": "2.0", "id": 9, "method": "session.settings.update",
            "params": {"sessionId": "s1", "settings": {"contextTraceEnabled": true, "embeddingsEnabled": false}}
        })).unwrap();
        assert_eq!(settings["result"]["settings"]["contextTraceEnabled"], true);

        dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "turn.begin",
                "params": {"sessionId": "s1", "turnId": "t1", "providerId": "p", "modelId": "m"}
            }),
        )
        .unwrap();

        dispatch(&mut state, json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "message.append",
            "params": {"id": "msg1", "sessionId": "s1", "turnId": "t1", "role": "user", "contentJson": "{\"text\":\"hello\"}", "seq": 1}
        })).unwrap();

        let finish_response = dispatch(&mut state, json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "turn.finish",
            "params": {"turnId": "t1", "status": "completed", "inputTokens": 3, "outputTokens": 4, "memoryUsageJson": "{\"mode\":\"fts\",\"retrievedCount\":2,\"injectedCount\":1,\"ftsEnabled\":true,\"ftsMatched\":true,\"vectorEnabled\":false,\"vectorMatched\":false}"}
        })).unwrap();
        assert_eq!(finish_response["result"]["status"], "completed");

        let session = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "session.get",
                "params": {"sessionId": "s1"}
            }),
        )
        .unwrap();
        assert_eq!(session["result"]["session"]["status"], "idle");
        assert_eq!(session["result"]["messages"][0]["id"], "msg1");

        let info = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "session.info", "params": {"sessionId": "s1"}
            }),
        )
        .unwrap();
        assert_eq!(info["result"]["memory"]["injectedCount"], 1);
        assert_eq!(info["result"]["memory"]["last"]["mode"], "fts");
        let has_memory_usage: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM pragma_table_info('turns') WHERE name='memory_usage_json'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(has_memory_usage, 1);
    }

    /// A workspace with one agent on disk, registered in the index.
    ///
    /// The agent is a file, not a row: `<root>/.opencot/agents/<id>/AGENT.md`.
    fn workspace_with_agent(root: &std::path::Path, agent_id: &str, model: &str) {
        let directory = root.join(".opencot").join("agents").join(agent_id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("AGENT.md"),
            format!("---\nname: {agent_id}\nmodel: {model}\npermission: ask\n---\n\nYou are {agent_id}.\n"),
        )
        .unwrap();
    }

    /// A channel's session carries the identity of the agent the channel is
    /// bound to — read back from the session, not from the request that made it.
    ///
    /// The composition is the only thing that gives a session a persona and an
    /// agent memory layer, so a `session.create` that dropped the agent id left
    /// the channel answering as whoever the workspace happened to default to.
    #[test]
    fn a_session_created_with_an_agent_carries_that_agents_identity() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        workspace_with_agent(&root, "agent.ws-reviewer", "deepseek-chat");
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', ?1, 0, 0)",
                [root.to_string_lossy().to_string()],
            )
            .unwrap();

        let created = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session.create",
                "params": {
                    "sessionId": "ch-1",
                    "runtime": "opencot",
                    "workspaceId": "w1",
                    "title": "微信 im.bot",
                    "agentId": "agent.ws-reviewer"
                }
            }),
        )
        .unwrap();
        assert_eq!(created["result"]["session"]["id"], "ch-1");

        // The identity is read back from the session's own record.
        let identity = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "agentSession.composition.get",
                "params": {"sessionId": "ch-1"}
            }),
        )
        .unwrap();
        assert_eq!(
            identity["result"]["composition"]["agentId"], "agent.ws-reviewer",
            "the session must carry the agent it was created with"
        );
        assert_eq!(identity["result"]["composition"]["kind"], "pinned");
        assert_eq!(identity["result"]["composition"]["modelId"], "deepseek-chat");
    }

    /// A session that already belongs to one agent is never re-pointed at
    /// another: the refusal names both, so the person who changed the binding
    /// can see which session is in the way.
    #[test]
    fn a_session_bound_to_another_agent_is_refused() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        workspace_with_agent(&root, "agent.ws-reviewer", "deepseek-chat");
        workspace_with_agent(&root, "agent.architect", "deepseek-chat");
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', ?1, 0, 0)",
                [root.to_string_lossy().to_string()],
            )
            .unwrap();

        dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session.create",
                "params": {
                    "sessionId": "ch-1",
                    "runtime": "opencot",
                    "workspaceId": "w1",
                    "title": "微信 im.bot",
                    "agentId": "agent.ws-reviewer"
                }
            }),
        )
        .unwrap();

        let refused = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session.create",
                "params": {
                    "sessionId": "ch-1",
                    "runtime": "opencot",
                    "workspaceId": "w1",
                    "title": "微信 im.bot",
                    "agentId": "agent.architect"
                }
            }),
        )
        .unwrap();
        assert_eq!(refused["error"]["code"], -32010);
        let message = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("agent.ws-reviewer"), "{message}");
        assert!(message.contains("agent.architect"), "{message}");

        // The session kept the identity it had: a refusal must not re-point it.
        let identity = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "agentSession.composition.get",
                "params": {"sessionId": "ch-1"}
            }),
        )
        .unwrap();
        assert_eq!(identity["result"]["composition"]["agentId"], "agent.ws-reviewer");
    }

    /// Creating the same session again with the same agent is the normal path
    /// (every channel turn creates it), and it must not disturb the pin.
    #[test]
    fn recreating_a_session_with_the_same_agent_keeps_its_pin() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        workspace_with_agent(&root, "agent.ws-reviewer", "deepseek-chat");
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', ?1, 0, 0)",
                [root.to_string_lossy().to_string()],
            )
            .unwrap();

        for id in [1, 2] {
            let created = dispatch(
                &mut state,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session.create",
                    "params": {
                        "sessionId": "ch-1",
                        "runtime": "opencot",
                        "workspaceId": "w1",
                        "title": "微信 im.bot",
                        "agentId": "agent.ws-reviewer"
                    }
                }),
            )
            .unwrap();
            assert_eq!(created["result"]["session"]["id"], "ch-1");
        }

        let identity = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "agentSession.composition.get",
                "params": {"sessionId": "ch-1"}
            }),
        )
        .unwrap();
        assert_eq!(identity["result"]["composition"]["agentId"], "agent.ws-reviewer");
    }

    /// An agent that does not exist is refused before the session is made, so
    /// a typo in the binding does not leave an empty session behind.
    #[test]
    fn an_unknown_agent_is_refused_and_leaves_no_session() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', ?1, 0, 0)",
                [root.to_string_lossy().to_string()],
            )
            .unwrap();

        let refused = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session.create",
                "params": {
                    "sessionId": "ch-1",
                    "runtime": "opencot",
                    "workspaceId": "w1",
                    "title": "微信 im.bot",
                    "agentId": "agent.nobody"
                }
            }),
        )
        .unwrap();
        assert_eq!(refused["error"]["code"], -32004);
        let count: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM logical_sessions WHERE id = 'ch-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "a refused bind must not leave a session behind");
    }

    #[test]
    fn unknown_method_returns_json_rpc_error() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let response = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0", "id": 7, "method":"nope"}),
        )
        .unwrap();
        assert_eq!(response["protocolVersion"], 1);
        assert_eq!(response["error"]["code"], -32601);
        assert_eq!(response["error"]["errorCode"], "METHOD_NOT_FOUND");
        assert_eq!(response["error"]["retryable"], false);
    }

    #[test]
    fn health_identifies_the_host_core_runtime() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let response = dispatch(
            &mut state,
            json!({"jsonrpc": "2.0", "id": 8, "method": "app.health"}),
        )
        .unwrap();
        assert_eq!(response["result"]["host"], "host-core");
        for capability in [
            "workspace.open",
            "resource.list",
            "resource.open",
            "document.read",
            "document.write",
            "editor.open",
            "editor.close",
        ] {
            assert!(
                response["result"]["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value == capability),
                "missing capability {capability}"
            );
        }
    }

    #[test]
    fn llm_stream_is_a_known_rpc_method_with_stable_provider_errors() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let response = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "llm.stream",
                "params": {
                    "requestId": "req-1",
                    "model": {
                        "id": "m1",
                        "name": "M1",
                        "api": "not-a-supported-protocol",
                        "provider": "demo",
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "reasoning": false,
                        "input": ["text"],
                        "cost": {
                            "input": 0,
                            "output": 0,
                            "cacheRead": 0,
                            "cacheWrite": 0
                        },
                        "contextWindow": 8192,
                        "maxTokens": 1024
                    },
                    "messages": [{"role": "user", "content": "hello"}],
                    "options": {}
                }
            }),
        )
        .unwrap();
        assert_eq!(response["error"]["errorCode"], "UNSUPPORTED_PROVIDER");
        assert_eq!(response["error"]["retryable"], false);
    }

    #[test]
    fn schema_is_reopened_without_data_loss() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("host.sqlite");
        {
            let state = HostState::open(&path).unwrap();
            state.runtime.execute("INSERT INTO logical_sessions (id, runtime, status, created_at, updated_at) VALUES ('s', 'pi', 'idle', 1, 1)", []).unwrap();
        }
        let state = HostState::open(&path).unwrap();
        let count: i64 = state
            .runtime
            .query_row("SELECT count(*) FROM logical_sessions", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn migration_ledgers_are_recorded_and_idempotent() {
        let directory = tempdir().unwrap();
        let runtime_path = directory.path().join("runtime.sqlite");
        let memory_path = directory.path().join("memory.sqlite");
        let memory_rows_first: i64;
        {
            let state = HostState::open_split(&runtime_path, &memory_path).unwrap();
            assert_eq!(
                storage::migrations::current_schema_version(&state.runtime).unwrap(),
                storage::migrations::RUNTIME_SCHEMA_VERSION
            );
            // The constant, not a literal: bumping the memory schema must not
            // need an edit here, only here-shape assertions below.
            assert_eq!(
                storage::migrations::current_memory_schema_version(&state.memory).unwrap(),
                storage::migrations::MEMORY_SCHEMA_VERSION
            );
            let runtime_rows: i64 = state
                .runtime
                .query_row("SELECT count(*) FROM schema_migrations", [], |row| {
                    row.get(0)
                })
                .unwrap();
            memory_rows_first = state
                .memory
                .query_row("SELECT count(*) FROM schema_migrations", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(runtime_rows, 2);
            assert!(memory_rows_first >= 1);
        }
        {
            let state = HostState::open_split(&runtime_path, &memory_path).unwrap();
            let runtime_rows: i64 = state
                .runtime
                .query_row("SELECT count(*) FROM schema_migrations", [], |row| {
                    row.get(0)
                })
                .unwrap();
            let memory_rows: i64 = state
                .memory
                .query_row("SELECT count(*) FROM schema_migrations", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(runtime_rows, 2);
            // Idempotent: re-opening must not append duplicate ledger rows.
            assert_eq!(memory_rows, memory_rows_first);
        }
    }

    #[test]
    fn creates_child_sessions_and_preserves_legacy_rows() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":1, "method":"session.create",
                "params":{"sessionId":"root","runtime":"pi"}
            }),
        )
        .unwrap();
        dispatch(&mut state, json!({
            "jsonrpc":"2.0", "id":2, "method":"session.create",
            "params":{"sessionId":"child","runtime":"pi","parentSessionId":"root","kind":"subagent","ownerTaskId":"task-1"}
        })).unwrap();
        let child = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":3, "method":"session.get",
                "params":{"sessionId":"child"}
            }),
        )
        .unwrap();
        assert_eq!(child["result"]["session"]["parentSessionId"], "root");
        assert_eq!(child["result"]["session"]["kind"], "subagent");
        assert_eq!(child["result"]["session"]["ownerTaskId"], "task-1");

        let root = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":4, "method":"session.get",
                "params":{"sessionId":"root"}
            }),
        )
        .unwrap();
        assert_eq!(root["result"]["session"]["kind"], "root");
        assert!(root["result"]["session"]["parentSessionId"].is_null());
    }

    #[test]
    fn maps_native_runtime_sessions_to_one_logical_session() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("runtime.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"logical-1","runtime":"pi"}})).unwrap();
        for (runtime, native) in [
            ("pi", "pi-main"),
            ("claude", "claude-native"),
            ("codex", "codex-native"),
        ] {
            dispatch(&mut state, json!({"jsonrpc":"2.0","id":2,"method":"session.runtime.upsert","params":{"logicalSessionId":"logical-1","runtime":runtime,"nativeSessionId":native}})).unwrap();
        }
        let mapped = dispatch(&mut state, json!({"jsonrpc":"2.0","id":3,"method":"session.runtime.list","params":{"logicalSessionId":"logical-1"}})).unwrap();
        assert_eq!(mapped["result"]["sessions"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn creates_tasks_and_queues_inputs() {
        let directory = tempdir().unwrap();
        let state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        for table in ["tasks", "task_inputs", "task_events"] {
            let count: i64 = state
                .runtime
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "missing table {table}");
        }
        let columns: Vec<String> = state
            .runtime
            .prepare("PRAGMA table_info(tasks)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(columns.contains(&"lease_until".to_string()));
        assert!(columns.contains(&"result_json".to_string()));
    }

    #[test]
    fn lists_bounded_subagents_and_plans_through_task_ledger() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":1, "method":"session.create",
                "params":{"sessionId":"root","runtime":"pi"}
            }),
        )
        .unwrap();
        state.runtime.execute(
            "INSERT INTO turns (id, session_id, status, started_at) VALUES ('turn-1', 'root', 'completed', 1)",
            [],
        ).unwrap();

        let listed = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":2, "method":"subagent.list", "params":{}
            }),
        )
        .unwrap();
        let definitions = listed["result"]["definitions"].as_array().unwrap();
        assert_eq!(definitions.len(), 3);
        assert!(definitions.iter().all(|entry| entry["readOnly"] == true));

        let planned = dispatch(&mut state, json!({
            "jsonrpc":"2.0", "id":3, "method":"subagent.plan",
            "params":{"taskId":"explore-1","parentSessionId":"root","name":"explore","prompt":"find the entry point","parentTurnId":"turn-1"}
        })).unwrap();
        assert_eq!(planned["result"]["plannedOnly"], true);
        assert_eq!(planned["result"]["definition"]["name"], "explore");
        assert_eq!(planned["result"]["childRun"]["status"], "planned");
        assert!(planned["result"]["childRun"]["runId"].is_null());
        assert_eq!(planned["result"]["task"]["status"], "planned");
        assert_eq!(
            planned["result"]["task"]["childSessionId"],
            "root:subagent:explore-1"
        );

        let task_count: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM tasks WHERE id='explore-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(task_count, 1);
        let unknown = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":4, "method":"subagent.plan",
                "params":{"parentSessionId":"root","name":"unknown","prompt":"nope"}
            }),
        )
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32602);
    }

    #[test]
    fn creates_history_and_embedding_job_schema() {
        let directory = tempdir().unwrap();
        let state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        for table in [
            "history_chunks",
            "history_chunks_fts",
            "history_embeddings",
            "retrieval_stats",
            "embedding_jobs",
        ] {
            let count: i64 = state
                .runtime
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name=?1",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "missing table {table}");
        }
        let columns: Vec<String> = state
            .runtime
            .prepare("PRAGMA table_info(embedding_jobs)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for column in [
            "resource_kind",
            "resource_id",
            "content_hash",
            "lease_until",
            "attempt",
        ] {
            assert!(
                columns.contains(&column.to_string()),
                "missing column {column}"
            );
        }
    }

    #[test]
    fn history_search_and_retrieval_stats() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"root","runtime":"pi"}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":11,"method":"turn.begin","params":{"sessionId":"root","turnId":"t1"}})).unwrap();
        let indexed = dispatch(&mut state, json!({
            "jsonrpc":"2.0", "id":2, "method":"history.index",
            "params":{"chunkId":"h1","sessionId":"root","turnId":"t1","userText":"如何配置向量检索","assistantSummary":"需要开启 E5 并配置异步队列","content":"如何配置向量检索\n需要开启 E5 并配置异步队列","scopeType":"project","scopeId":"demo","importance":2}
        })).unwrap();
        assert_eq!(indexed["result"]["chunk"]["id"], "h1");
        let found = dispatch(&mut state, json!({"jsonrpc":"2.0","id":3,"method":"history.search","params":{"query":"向量检索","limit":5,"scopeType":"project","scopeId":"demo"}})).unwrap();
        assert_eq!(found["result"]["items"][0]["id"], "h1");
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":31,"method":"history.embedding.upsert","params":{"chunkId":"h1","model":"e5","contentHash":"hash-h1","embedding":[1.0,0.0]}})).unwrap();
        let vector_found = dispatch(&mut state, json!({"jsonrpc":"2.0","id":32,"method":"history.embedding.search","params":{"embedding":[0.9,0.1],"limit":5}})).unwrap();
        assert_eq!(vector_found["result"]["items"][0]["id"], "h1");

        for _ in 0..3 {
            dispatch(&mut state, json!({"jsonrpc":"2.0","id":4,"method":"retrieval.observe","params":{"candidates":[{"resourceKind":"history","resourceId":"h1","score":0.2}],"selected":[]}})).unwrap();
        }
        let stats = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":5,"method":"history.stats","params":{}}),
        )
        .unwrap();
        assert_eq!(stats["result"]["temperature"]["cold"], 1);

        let job = dispatch(&mut state, json!({"jsonrpc":"2.0","id":6,"method":"embedding.job.enqueue","params":{"resourceKind":"history","resourceId":"h1","contentHash":"hash-h1"}})).unwrap();
        assert_eq!(job["result"]["job"]["status"], "pending");
        let claimed = dispatch(&mut state, json!({"jsonrpc":"2.0","id":7,"method":"embedding.job.claim","params":{"leaseMs":60000}})).unwrap();
        assert_eq!(claimed["result"]["job"]["status"], "running");
        let completed = dispatch(&mut state, json!({"jsonrpc":"2.0","id":8,"method":"embedding.job.complete","params":{"jobId":claimed["result"]["job"]["id"],"status":"done"}})).unwrap();
        assert_eq!(completed["result"]["job"]["status"], "done");
    }

    #[test]
    fn rebuilds_history_chunks_from_completed_turn_messages() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"root","runtime":"pi","projectPath":"demo"}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":2,"method":"turn.begin","params":{"sessionId":"root","turnId":"t1"}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":3,"method":"message.append","params":{"id":"u1","sessionId":"root","turnId":"t1","role":"user","contentJson":"{\"role\":\"user\",\"content\":\"配置 E5\"}","seq":1}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":4,"method":"message.append","params":{"id":"a1","sessionId":"root","turnId":"t1","role":"assistant","contentJson":"{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"已配置向量检索\"}]}","seq":2}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":5,"method":"turn.finish","params":{"turnId":"t1","status":"completed"}})).unwrap();
        let rebuilt = dispatch(&mut state, json!({"jsonrpc":"2.0","id":6,"method":"history.rebuild","params":{"sessionId":"root"}})).unwrap();
        assert_eq!(rebuilt["result"]["indexed"], 1);
        let found = dispatch(&mut state, json!({"jsonrpc":"2.0","id":7,"method":"history.search","params":{"query":"配置向量","limit":5}})).unwrap();
        assert_eq!(found["result"]["items"][0]["turnId"], "t1");
    }

    #[test]
    fn task_lifecycle_and_leases() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"root","runtime":"pi"}})).unwrap();
        let created = dispatch(&mut state, json!({
            "jsonrpc":"2.0", "id":2, "method":"task.create",
            "params":{"taskId":"task-1","parentSessionId":"root","agentName":"scout","prompt":"inspect","mode":"spawn","contextMode":"fresh"}
        })).unwrap();
        assert_eq!(created["result"]["task"]["id"], "task-1");
        assert_eq!(created["result"]["task"]["status"], "planned");
        let child_id = created["result"]["task"]["childSessionId"]
            .as_str()
            .unwrap();
        assert_eq!(created["result"]["session"]["id"], child_id);

        let started = dispatch(&mut state, json!({"jsonrpc":"2.0","id":3,"method":"task.start","params":{"taskId":"task-1","leaseMs":60000}})).unwrap();
        assert_eq!(started["result"]["task"]["status"], "running");
        assert_eq!(started["result"]["task"]["attempt"], 1);
        let conflict = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":4,"method":"task.start","params":{"taskId":"task-1"}}),
        )
        .unwrap();
        assert_eq!(conflict["error"]["code"], -32009);

        state
            .runtime
            .execute("UPDATE tasks SET lease_until=0 WHERE id='task-1'", [])
            .unwrap();
        let reclaimed = dispatch(&mut state, json!({"jsonrpc":"2.0","id":5,"method":"task.start","params":{"taskId":"task-1","leaseMs":60000}})).unwrap();
        assert_eq!(reclaimed["result"]["task"]["attempt"], 2);

        let input = dispatch(&mut state, json!({"jsonrpc":"2.0","id":6,"method":"task.send","params":{"taskId":"task-1","inputId":"input-1","prompt":"also check ci"}})).unwrap();
        assert_eq!(input["result"]["input"]["status"], "queued");
        let consumed = dispatch(&mut state, json!({"jsonrpc":"2.0","id":61,"method":"task.input.consume","params":{"taskId":"task-1","inputId":"input-1"}})).unwrap();
        assert_eq!(consumed["result"]["input"]["status"], "consumed");
        let consumed_again = dispatch(&mut state, json!({"jsonrpc":"2.0","id":62,"method":"task.input.consume","params":{"taskId":"task-1","inputId":"input-1"}})).unwrap();
        assert_eq!(consumed_again["result"]["duplicate"], true);
        let event = dispatch(&mut state, json!({"jsonrpc":"2.0","id":7,"method":"task.event.append","params":{"taskId":"task-1","sessionId":child_id,"eventType":"started","seq":1,"payload":{"step":"inspect"}}})).unwrap();
        assert_eq!(event["result"]["accepted"], true);
        let duplicate_event = dispatch(&mut state, json!({"jsonrpc":"2.0","id":8,"method":"task.event.append","params":{"taskId":"task-1","sessionId":child_id,"eventType":"started","seq":1,"payload":{"step":"inspect"}}})).unwrap();
        assert_eq!(duplicate_event["result"]["duplicate"], true);

        let done = dispatch(&mut state, json!({"jsonrpc":"2.0","id":9,"method":"task.complete","params":{"taskId":"task-1","status":"done","result":{"output":"ok"}}})).unwrap();
        assert_eq!(done["result"]["task"]["status"], "done");
        let duplicate_done = dispatch(&mut state, json!({"jsonrpc":"2.0","id":10,"method":"task.complete","params":{"taskId":"task-1","status":"done","result":{"output":"ok"}}})).unwrap();
        assert_eq!(duplicate_done["result"]["duplicate"], true);
        let terminal_send = dispatch(&mut state, json!({"jsonrpc":"2.0","id":11,"method":"task.send","params":{"taskId":"task-1","prompt":"late"}})).unwrap();
        assert_eq!(terminal_send["error"]["code"], -32008);

        let listed = dispatch(&mut state, json!({"jsonrpc":"2.0","id":12,"method":"task.list","params":{"parentSessionId":"root","limit":10}})).unwrap();
        assert_eq!(listed["result"]["tasks"].as_array().unwrap().len(), 1);
    }

    /// Regression test for the temperature SQL bug: a single selection used
    /// to mark a resource as `hot` immediately, never letting it reach
    /// `cold`. With the fixed CASE, single-selection is `warm`; only
    /// frequent citation without selection crosses to `cold`.
    #[test]
    fn retrieval_temperature_transitions_match_spec() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        // We need a history chunk to attach retrieval_stats against.
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"root","runtime":"pi"}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":2,"method":"turn.begin","params":{"sessionId":"root","turnId":"t1"}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":3,"method":"history.index","params":{"chunkId":"h1","sessionId":"root","turnId":"t1","userText":"hi","assistantSummary":"hi","content":"hi"}})).unwrap();

        // Scenario A: candidate 3 times, never selected -> cold.
        for i in 0..3 {
            dispatch(&mut state, json!({"jsonrpc":"2.0","id":10+i,"method":"retrieval.observe","params":{"candidates":[{"resourceKind":"history","resourceId":"h1","score":0.2}],"selected":[]}})).unwrap();
        }
        let cold: String = state.runtime.query_row(
            "SELECT temperature FROM retrieval_stats WHERE resource_kind='history' AND resource_id='h1'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(cold, "cold", "3 candidates without selection must be cold");

        // Scenario B: candidate 2 times with selection -> hot (>=2 selections).
        // Fresh chunk h2.
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":20,"method":"history.index","params":{"chunkId":"h2","sessionId":"root","turnId":"t1","userText":"hi","assistantSummary":"hi","content":"hi"}})).unwrap();
        for i in 0..2 {
            dispatch(&mut state, json!({"jsonrpc":"2.0","id":21+i,"method":"retrieval.observe","params":{"candidates":[{"resourceKind":"history","resourceId":"h2","score":0.2}],"selected":["h2"]}})).unwrap();
        }
        let hot: String = state.runtime.query_row(
            "SELECT temperature FROM retrieval_stats WHERE resource_kind='history' AND resource_id='h2'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(hot, "hot", "2 selections must be hot");

        // Scenario C: candidate 1 time with selection -> warm (NOT hot; this
        // is the regression the user reported).
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":30,"method":"history.index","params":{"chunkId":"h3","sessionId":"root","turnId":"t1","userText":"hi","assistantSummary":"hi","content":"hi"}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":31,"method":"retrieval.observe","params":{"candidates":[{"resourceKind":"history","resourceId":"h3","score":0.2}],"selected":["h3"]}})).unwrap();
        let warm: String = state.runtime.query_row(
            "SELECT temperature FROM retrieval_stats WHERE resource_kind='history' AND resource_id='h3'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(warm, "warm", "single selection must be warm, not hot");
    }

    #[test]
    fn records_and_searches_scoped_memory_candidates() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let response = dispatch(&mut state, json!({
            "jsonrpc": "2.0", "id": 1, "method": "memory.recordCandidate",
            "params": {"sessionId":"s1", "turnId":"t1", "candidates":[
                {"namespace":"default", "scopeType":"project", "scopeId":"demo", "memoryType":"fact", "canonicalKey":"stack", "content":"项目使用 Rust 和 SQLite。", "confidence":0.9, "importance":2}
            ]}
        })).unwrap();
        assert_eq!(response["result"]["inserted"], 1);
        let found = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "memory.search",
                "params": {"query":"SQLite", "scopeType":"project", "scopeId":"demo", "limit":10}
            }),
        )
        .unwrap();
        assert_eq!(found["result"]["items"][0]["canonicalKey"], "stack");
    }

    #[test]
    fn rejects_secret_memory_candidates() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let response = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "memory.recordCandidate",
                "params": {"candidates":[{"content":"api_key=sk-test-abcdefghijklmnop"}]}
            }),
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32003);
    }

    #[test]
    fn rejects_oversized_memory_candidates() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let response = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "memory.recordCandidate",
                "params": {"candidates":[{"content":"x".repeat(64_001)}]}
            }),
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
    }

    #[test]
    fn folding_writes_promoted_facts_into_the_agents_own_memory_layer() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', ?1, 0, 0)",
                [root.to_string_lossy().to_string()],
            )
            .unwrap();

        dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":1,"method":"memory.candidate.add",
                // The workspace travels with the call: an agent's memory belongs
                // to `(workspace, agent)`, so the host needs to know which
                // repository this candidate is for.
                "params":{"agentId":"a1","workspaceId":"w1","candidates":[
                    {"assertion":"先给结论，再展开细节。","verbatimQuote":"以后先给结论。","confidence":"high","importance":"high","candidateType":"preference"},
                    {"assertion":"我负责审查迁移。","verbatimQuote":"你负责审查迁移。","confidence":"high","importance":"high","candidateType":"identity"}
                ]}
            }),
        )
        .unwrap();
        dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":2,"method":"memory.promote","params":{"agentId":"a1","workspaceId":"w1"}}),
        )
        .unwrap();

        let folded = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":3,"method":"memory.fold",
                "params":{"agentId":"a1","workspaceId":"w1"}
            }),
        )
        .unwrap();
        assert_eq!(folded["result"]["written"], 2, "{folded}");
        assert_eq!(folded["result"]["considered"], 2);

        // The trait is the agent's own; the preference is the project's.
        let identity = std::fs::read_to_string(
            root.join(".opencot/agents/a1/memory/identity.md"),
        )
        .expect("persona identity");
        assert!(identity.contains("我负责审查迁移"), "{identity}");
        let preferences =
            std::fs::read_to_string(root.join(".opencot/memory/reference/preferences.md"))
                .expect("workspace preferences");
        assert!(preferences.contains("先给结论"), "{preferences}");

        // Calling it again on the next turn must not duplicate anything: the
        // candidate's own status is the watermark, and identical lines are
        // skipped rather than appended.
        let again = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":4,"method":"memory.fold",
                "params":{"agentId":"a1","workspaceId":"w1"}
            }),
        )
        .unwrap();
        assert_eq!(again["result"]["written"], 0);
        assert_eq!(again["result"]["duplicates"], 2);
    }

    #[test]
    fn a_memory_file_can_be_edited_and_the_name_cannot_be_a_path() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', ?1, 0, 0)",
                [root.to_string_lossy().to_string()],
            )
            .unwrap();

        let written = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":1,"method":"agent.memory.file.put",
                "params":{"workspaceId":"w1","agentId":"a1","layer":"persona",
                          "name":"identity.md","text":"I review migrations."}
            }),
        )
        .unwrap();
        assert_eq!(written["result"]["bytes"], 20);
        assert_eq!(written["result"]["budget"], 8192);
        assert_eq!(written["result"]["truncated"], false);

        let read = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":2,"method":"agent.memory.file.get",
                "params":{"workspaceId":"w1","agentId":"a1","layer":"persona","name":"identity.md"}
            }),
        )
        .unwrap();
        assert_eq!(read["result"]["text"], "I review migrations.");

        // The editor is the only path a person has into these files, so it must
        // not become a generic write: a name that is a path is refused before
        // anything touches the filesystem.
        for bad in ["../../AGENT.md", "AGENT.md", "", "reference/decisions.md"] {
            let refused = dispatch(
                &mut state,
                json!({
                    "jsonrpc":"2.0","id":3,"method":"agent.memory.file.put",
                    "params":{"workspaceId":"w1","agentId":"a1","layer":"persona",
                              "name":bad,"text":"x"}
                }),
            );
            assert!(
                refused.as_ref().map(|value| value.get("error").is_some()).unwrap_or(true),
                "{bad} should be refused"
            );
        }
        assert!(!root.join("AGENT.md").exists());
    }

    #[test]
    fn sharing_a_memory_writes_it_into_the_workspace_layer_once() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', ?1, 0, 0)",
                [root.to_string_lossy().to_string()],
            )
            .unwrap();

        dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":1,"method":"memory.candidate.add",
                "params":{"agentId":"a1","workspaceId":"w1","candidates":[
                    {"assertion":"这个项目用 WAL。","confidence":"high","importance":"high","candidateType":"decision"}
                ]}
            }),
        )
        .unwrap();
        dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":2,"method":"memory.promote","params":{"agentId":"a1","workspaceId":"w1"}}),
        )
        .unwrap();
        let items = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":3,"method":"memory.items.list","params":{"agentId":"a1","workspaceId":"w1"}}),
        )
        .unwrap();
        let id = items["result"]["items"][0]["id"].as_str().unwrap().to_string();

        let shared = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":4,"method":"memory.share",
                "params":{"agentId":"a1","workspaceId":"w1","id":id}
            }),
        )
        .unwrap();
        assert_eq!(shared["result"]["document"], "decisions.md");
        assert_eq!(shared["result"]["shared"], true);

        let decisions =
            std::fs::read_to_string(root.join(".opencot/memory/reference/decisions.md"))
                .expect("shared decisions");
        assert!(decisions.contains("这个项目用 WAL"), "{decisions}");

        // Sharing twice is not a second line.
        let again = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":5,"method":"memory.share",
                "params":{"agentId":"a1","workspaceId":"w1","id":id}
            }),
        )
        .unwrap();
        assert_eq!(again["result"]["shared"], false);
        assert_eq!(again["result"]["duplicates"], 1);

        // An id from another agent's namespace is not addressable.
        let stolen = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":6,"method":"memory.share",
                "params":{"agentId":"b2","workspaceId":"w1","id":id}
            }),
        );
        assert!(stolen.as_ref().map(|value| value.get("error").is_some()).unwrap_or(true));
    }

    #[test]
    fn two_agents_with_the_same_id_in_different_workspaces_do_not_share_memory() {
        // Every workspace's first agent is `agent.ws-reviewer`, so this is the
        // shape the product actually produces. Before the namespace carried the
        // workspace, both agents shared one bucket and a fact learned in one
        // repository was recalled in the other.
        let directory = tempdir().unwrap();
        let root_a = directory.path().join("a");
        let root_b = directory.path().join("b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        for (id, name, root) in [("w1", "a", &root_a), ("w2", "b", &root_b)] {
            state
                .runtime
                .execute(
                    "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 0, 0)",
                    params![id, name, root.to_string_lossy().to_string()],
                )
                .unwrap();
            state
                .runtime
                .execute(
                    "INSERT INTO agents (workspace_id, id, name, description, model_id,
                                         permission_level, created_at, updated_at)
                     VALUES (?1, 'agent.ws-reviewer', 'WS Reviewer', '', 'm', 'ask', 0, 0)",
                    params![id],
                )
                .unwrap();
        }

        for (workspace, assertion) in [("w1", "仓库 A 的事实。"), ("w2", "仓库 B 的事实。")] {
            dispatch(
                &mut state,
                json!({
                    "jsonrpc":"2.0","id":1,"method":"memory.candidate.add",
                    "params":{"agentId":"agent.ws-reviewer","workspaceId":workspace,"candidates":[
                        {"assertion":assertion,"confidence":"high","importance":"high","candidateType":"identity"}
                    ]}
                }),
            )
            .unwrap();
            dispatch(
                &mut state,
                json!({
                    "jsonrpc":"2.0","id":2,"method":"memory.promote",
                    "params":{"agentId":"agent.ws-reviewer","workspaceId":workspace}
                }),
            )
            .unwrap();
        }

        let list_a = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":3,"method":"memory.items.list",
                "params":{"agentId":"agent.ws-reviewer","workspaceId":"w1"}
            }),
        )
        .unwrap();
        let items_a = list_a["result"]["items"].as_array().unwrap();
        assert_eq!(items_a.len(), 1, "{list_a}");
        assert!(
            items_a[0]["content"].as_str().unwrap().contains("仓库 A"),
            "{list_a}"
        );

        let list_b = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":4,"method":"memory.items.list",
                "params":{"agentId":"agent.ws-reviewer","workspaceId":"w2"}
            }),
        )
        .unwrap();
        let items_b = list_b["result"]["items"].as_array().unwrap();
        assert_eq!(items_b.len(), 1, "{list_b}");
        assert!(
            items_b[0]["content"].as_str().unwrap().contains("仓库 B"),
            "{list_b}"
        );
    }

    #[test]
    fn a_memory_call_that_cannot_say_which_workspace_is_refused() {
        // The agent id exists in two workspaces, and the caller did not say
        // which. Guessing would merge them; refusing is the honest answer.
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        for (id, root) in [("w1", "/tmp/x1"), ("w2", "/tmp/x2")] {
            state
                .runtime
                .execute(
                    "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                     VALUES (?1, 'x', ?2, 0, 0)",
                    params![id, root],
                )
                .unwrap();
            state
                .runtime
                .execute(
                    "INSERT INTO agents (workspace_id, id, name, description, model_id,
                                         permission_level, created_at, updated_at)
                     VALUES (?1, 'agent.ws-reviewer', 'WS Reviewer', '', 'm', 'ask', 0, 0)",
                    params![id],
                )
                .unwrap();
        }

        let refused = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":1,"method":"memory.items.list",
                "params":{"agentId":"agent.ws-reviewer"}
            }),
        );
        let message = format!("{refused:?}");
        assert!(message.contains("workspaces"), "{message}");
    }

    /// The memory router used to resolve `agentId` for *every* dispatched
    /// method, so any call carrying one — `tool.catalog`, a card RPC, anything
    /// added later — failed with a memory error from a router that was about to
    /// answer `None`. The resolution belongs behind "is this mine".
    #[test]
    fn a_call_that_is_not_memory_is_not_refused_by_the_memory_router() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        for (id, root) in [("w1", "/tmp/x1"), ("w2", "/tmp/x2")] {
            state
                .runtime
                .execute(
                    "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                     VALUES (?1, 'x', ?2, 0, 0)",
                    params![id, root],
                )
                .unwrap();
            state
                .runtime
                .execute(
                    "INSERT INTO agents (workspace_id, id, name, description, model_id,
                                         permission_level, created_at, updated_at)
                     VALUES (?1, 'agent.ws-reviewer', 'WS Reviewer', '', 'm', 'ask', 0, 0)",
                    params![id],
                )
                .unwrap();
        }

        let response = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":1,"method":"tool.policy",
                "params":{"sessionId":"no-such-session","agentId":"agent.ws-reviewer"}
            }),
        );
        let text = format!("{response:?}");
        assert!(
            !text.contains("exists in 2 workspaces"),
            "memory refused a call it does not own: {text}"
        );
    }


    #[test]
    fn a_session_is_named_after_the_first_thing_said_to_it() {
        // Every session of an agent is created with the agent's name, so the
        // rail shows a column of identical rows. The first user message is what
        // the conversation is actually about.
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id, name, root_path, created_at, updated_at)
                 VALUES ('w1', 'ws', '/tmp/ws', 0, 0)",
                [],
            )
            .unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO logical_sessions (id, workspace_id, runtime, title, status, kind, created_at, updated_at)
                 VALUES ('s1', 'w1', 'opencot', 'WS Reviewer', 'idle', 'root', 0, 0)",
                [],
            )
            .unwrap();

        let title = crate::adopt_title_from_first_message(
            &state,
            "s1",
            "  你会什么技能？请直接列出技能名字，不要执行任何命令。 ",
        );
        assert_eq!(title.as_deref(), Some("你会什么技能？请直接列出技能名字，不要执行任何命令"));
        let stored: String = state
            .runtime
            .query_row("SELECT title FROM logical_sessions WHERE id='s1'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, "你会什么技能？请直接列出技能名字，不要执行任何命令");

        // Once somebody has spoken, later turns must not rename it: a title that
        // follows the conversation is one nobody can find twice.
        state
            .runtime
            .execute(
                "INSERT INTO session_messages (id, session_id, turn_id, role, seq, content_json, created_at)
                 VALUES ('m1', 's1', 't1', 'user', 1, '{}', 0)",
                [],
            )
            .unwrap();
        assert!(crate::adopt_title_from_first_message(&state, "s1", "第二轮").is_none());
        let stored: String = state
            .runtime
            .query_row("SELECT title FROM logical_sessions WHERE id='s1'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, "你会什么技能？请直接列出技能名字，不要执行任何命令");
    }

    #[test]
    fn a_title_is_one_flattened_line_and_never_a_lone_ellipsis() {
        assert_eq!(crate::title_from_prompt("第一行\n第二行"), "第一行");
        assert_eq!(crate::title_from_prompt("  多个   空格  "), "多个 空格");
        // Cut on a character boundary rather than a byte, or a CJK prompt would
        // lose its last character to a replacement mark.
        let long = "技".repeat(80);
        let title = crate::title_from_prompt(&long);
        assert_eq!(title.chars().count(), 48);
        assert_eq!(title, "技".repeat(48));
    }

    #[test]
    fn a_title_is_a_topic_rather_than_the_first_line_the_person_typed() {
        // The failure this fixes: the rail showed "你好 你现在能做什么事情。" as a
        // session name — the transcript's first line, greeting and full stop
        // included, which reads like a message rather than like a topic.
        assert_eq!(
            crate::title_from_prompt("你好 你现在能做什么事情。"),
            "你现在能做什么事情"
        );
        assert_eq!(crate::title_from_prompt("请问：怎么配置代理？"), "怎么配置代理");
        // Several false starts in a row are still one request.
        assert_eq!(
            crate::title_from_prompt("你好，请问 帮我 看一下这个报错"),
            "看一下这个报错"
        );
        // English openers, case-insensitively, with the punctuation after them.
        assert_eq!(
            crate::title_from_prompt("Hi, can you review this diff?"),
            "can you review this diff"
        );
        // An opener on its own is not a topic, but it is still better than an
        // empty title: the opener is kept when stripping it would leave nothing,
        // and the sentence punctuation still goes.
        assert_eq!(crate::title_from_prompt("你好。"), "你好");
        assert_eq!(crate::title_from_prompt("   "), "New chat");
    }

    #[test]
    fn memory_engine_round_trip_through_rpc() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();

        // Evidence: the long message is kept, the short ack and the tool frame
        // are not, and `agentId` becomes the namespace.
        let captured = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":1,"method":"memory.capture",
                "params":{"agentId":"a1","sessionId":"s1","turnId":"t1","messages":[
                    {"role":"user","content":"以后回答都先给结论，再展开细节。"},
                    {"role":"assistant","content":"好，我记住了。"},
                    {"role":"tool","content":"{\"ignored\":true}"}
                ]}
            }),
        )
        .unwrap();
        assert_eq!(captured["result"]["captured"], 1);
        assert_eq!(captured["result"]["namespace"], "agent_a1");

        let added = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":2,"method":"memory.candidate.add",
                "params":{"agentId":"a1","sessionId":"s1","turnId":"t1","candidates":[
                    {"assertion":"用户偏好先给结论再展开细节。","verbatimQuote":"以后回答都先给结论，再展开细节。","confidence":"high","importance":"high","subject":"回复风格","aliases":["回答方式"]},
                    {"assertion":"   ","confidence":"low","importance":"low"}
                ]}
            }),
        )
        .unwrap();
        assert_eq!(added["result"]["added"], 1, "blank assertion must be refused");
        assert_eq!(added["result"]["rejected"], 1);
        assert_eq!(added["result"]["pending"], 1);

        let promoted = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":3,"method":"memory.promote","params":{"agentId":"a1"}}),
        )
        .unwrap();
        assert_eq!(promoted["result"]["promoted"], 1);
        assert_eq!(promoted["result"]["counts"]["pending"], 0);

        let recalled = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":4,"method":"memory.recall",
                "params":{"agentId":"a1","query":"结论","limit":5}
            }),
        )
        .unwrap();
        assert_eq!(recalled["result"]["hits"].as_array().unwrap().len(), 1);
        assert!(recalled["result"]["text"].as_str().unwrap().contains("结论"));

        // Namespaces are a wall, not a label: another agent recalls nothing.
        let isolated = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":5,"method":"memory.recall",
                "params":{"agentId":"b2","query":"结论","limit":5}
            }),
        )
        .unwrap();
        assert_eq!(isolated["result"]["hits"].as_array().unwrap().len(), 0);

        let exported = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":6,"method":"memory.export","params":{"agentId":"a1"}}),
        )
        .unwrap();
        assert_eq!(exported["result"]["export"]["memories"].as_array().unwrap().len(), 1);

        let imported = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":7,"method":"memory.import",
                "params":{"namespace":"agent_b2","export": exported["result"]["export"].clone()}
            }),
        )
        .unwrap();
        // One memory plus the one candidate the export carried along.
        assert_eq!(imported["result"]["inserted"], 2);
        let reimported = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":8,"method":"memory.import",
                "params":{"namespace":"agent_b2","export": exported["result"]["export"].clone()}
            }),
        )
        .unwrap();
        assert_eq!(reimported["result"]["inserted"], 0);
        assert_eq!(reimported["result"]["skipped"], 2);

        // ── L3: entities and their pages ────────────────────────────────────
        // Promotion filed the memory under its subject, which is what an
        // entity is. The page starts dirty: nothing has summarised it yet.
        let listed_entities = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":12,"method":"memory.entities.list",
                "params":{"agentId":"a1"}
            }),
        )
        .unwrap();
        let entities = listed_entities["result"]["entities"].as_array().unwrap();
        assert_eq!(entities.len(), 1, "entities: {entities:?}");
        assert_eq!(entities[0]["canonicalName"], "回复风格");
        assert_eq!(entities[0]["atomCount"], 1);
        assert_eq!(entities[0]["pageDirty"], true);
        let entity_id = entities[0]["id"].as_str().unwrap().to_owned();

        let dirty = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":13,"method":"memory.pages.dirty",
                "params":{"agentId":"a1"}
            }),
        )
        .unwrap();
        assert_eq!(dirty["result"]["pages"].as_array().unwrap().len(), 1);
        assert!(dirty["result"]["pages"][0]["summaryMarkdown"]
            .as_str()
            .unwrap()
            .is_empty());

        // A clean page is recallable; a dirty one is not. Assert both sides of
        // that line, because "the page is there" is not the same as "the page
        // may be read".
        let before_write = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":14,"method":"memory.recall",
                "params":{"agentId":"a1","query":"先给结论","limit":5}
            }),
        )
        .unwrap();
        assert_eq!(before_write["result"]["pages"].as_array().unwrap().len(), 0);

        let written = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":15,"method":"memory.page.write",
                "params":{"agentId":"a1","entityId": entity_id,
                          "headline":"先给结论再展开",
                          "summaryMarkdown":"用户偏好先给结论，再展开细节。",
                          "topics":["回复"]}
            }),
        )
        .unwrap();
        assert_eq!(written["result"]["written"], true);

        let after_write = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":16,"method":"memory.recall",
                "params":{"agentId":"a1","query":"先给结论","limit":5}
            }),
        )
        .unwrap();
        let pages = after_write["result"]["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 1, "pages: {pages:?}");
        assert_eq!(pages[0]["canonicalName"], "回复风格");
        // The page arrives as its own line before the facts.
        assert!(after_write["result"]["text"]
            .as_str()
            .unwrap()
            .starts_with("- 【回复风格】先给结论再展开"));

        let detail = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":17,"method":"memory.entity.get",
                "params":{"agentId":"a1","id": entity_id}
            }),
        )
        .unwrap();
        assert_eq!(detail["result"]["page"]["headline"], "先给结论再展开");
        assert_eq!(detail["result"]["page"]["dirty"], false);
        assert_eq!(detail["result"]["atoms"].as_array().unwrap().len(), 1);

        // A page that keeps failing eventually leaves the queue.
        dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":18,"method":"memory.page.fail",
                "params":{"agentId":"a1","entityId": entity_id}
            }),
        )
        .unwrap();
        let failed = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":19,"method":"memory.page.fail",
                "params":{"agentId":"a1","entityId": entity_id}
            }),
        )
        .unwrap();
        assert_eq!(failed["result"]["regenAttemptCount"], 2);
        assert_eq!(failed["result"]["retryable"], true);

        // Forget takes it out of recall, not out of the table.
        let list = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":9,"method":"memory.items.list","params":{"agentId":"a1"}}),
        )
        .unwrap();
        let memory_id = list["result"]["items"][0]["id"].as_str().unwrap().to_owned();
        dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":10,"method":"memory.items.forget",
                "params":{"agentId":"a1","id": memory_id}
            }),
        )
        .unwrap();
        let after = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":11,"method":"memory.recall",
                "params":{"agentId":"a1","query":"结论","limit":5}
            }),
        )
        .unwrap();
        assert_eq!(after["result"]["hits"].as_array().unwrap().len(), 0);

        // A forgotten memory leaves the list the user removed it from, but not
        // the table: `all` still sees it, and the export still carries it.
        let hidden = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":12,"method":"memory.items.list","params":{"agentId":"a1"}}),
        )
        .unwrap();
        assert_eq!(hidden["result"]["items"].as_array().unwrap().len(), 0);
        let everything = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0","id":13,"method":"memory.items.list",
                "params":{"agentId":"a1","status":"all"}
            }),
        )
        .unwrap();
        assert_eq!(everything["result"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(everything["result"]["items"][0]["status"], "forgotten");
    }

    #[test]
    fn embedding_upsert_and_cosine_search_return_nearest_memory() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let recorded = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":1, "method":"memory.recordCandidate",
                "params":{"candidates":[{"content":"Rust memory"}]}
            }),
        )
        .unwrap();
        let memory_id = recorded["result"]["items"][0]["id"].as_str().unwrap();
        dispatch(&mut state, json!({
            "jsonrpc":"2.0", "id":2, "method":"memory.embedding.upsert",
            "params":{"memoryId":memory_id,"model":"e5","contentHash":recorded["result"]["items"][0]["contentHash"],"embedding":[1.0,0.0]}
        })).unwrap();
        let found = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":3, "method":"memory.embedding.search",
                "params":{"embedding":[0.9,0.1],"limit":5}
            }),
        )
        .unwrap();
        assert_eq!(found["result"]["items"][0]["id"], memory_id);

        // Regression: memory.embedding.get must go through the EmbeddingStore
        // trait and return the same vector that was just upserted, not a stale
        // row from a parallel connection.
        let got = dispatch(
            &mut state,
            json!({
                "jsonrpc":"2.0", "id":4, "method":"memory.embedding.get",
                "params":{"memoryId": memory_id}
            }),
        )
        .unwrap();
        assert_eq!(got["result"]["model"], "e5");
        assert_eq!(got["result"]["dimensions"], 2);
        assert_eq!(got["result"]["embedding"].as_array().unwrap().len(), 2);
        assert_eq!(got["result"]["embedding"][0].as_f64().unwrap(), 1.0);
    }

    #[test]
    fn session_rename_updates_title_and_emits_rollout_event() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"s1","runtime":"opencot","title":"old"}})).unwrap();
        let renamed = dispatch(&mut state, json!({"jsonrpc":"2.0","id":2,"method":"session.rename","params":{"sessionId":"s1","title":"new title"}})).unwrap();
        assert_eq!(renamed["result"]["title"], "new title");
        let path = session::rollout::rollout_path(&state.rollout_root, "s1");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("\"title\":\"new title\""), "body: {body}");
    }

    #[test]
    fn sessions_are_scoped_to_their_workspace() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        let workspace_a = directory.path().join("workspace-a");
        let workspace_b = directory.path().join("workspace-b");
        std::fs::create_dir_all(&workspace_a).unwrap();
        std::fs::create_dir_all(&workspace_b).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id,name,root_path,created_at,updated_at) VALUES (?1,?2,?3,1,1)",
                rusqlite::params!["workspace-a", "A", workspace_a.to_string_lossy()],
            )
            .unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO workspaces (id,name,root_path,created_at,updated_at) VALUES (?1,?2,?3,1,1)",
                rusqlite::params!["workspace-b", "B", workspace_b.to_string_lossy()],
            )
            .unwrap();

        dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session.create",
                "params": {
                    "sessionId": "session-a",
                    "workspaceId": "workspace-a",
                    "projectPath": workspace_a.to_string_lossy(),
                    "runtime": "opencot"
                }
            }),
        )
        .unwrap();
        dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session.create",
                "params": {
                    "sessionId": "session-b",
                    "workspaceId": "workspace-b",
                    "projectPath": workspace_b.to_string_lossy(),
                    "runtime": "opencot"
                }
            }),
        )
        .unwrap();

        let listed = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "session.list",
                "params": { "workspaceId": "workspace-a" }
            }),
        )
        .unwrap();
        let sessions = listed["result"]["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], "session-a");
        assert_eq!(sessions[0]["workspaceId"], "workspace-a");

        let foreign = dispatch(
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "session.get",
                "params": { "workspaceId": "workspace-b", "sessionId": "session-a" }
            }),
        )
        .unwrap();
        assert_eq!(foreign["error"]["code"], -32004);
    }

    #[test]
    fn session_archive_moves_jsonl_and_marks_archived() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"s1","runtime":"opencot"}})).unwrap();
        let archived = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":2,"method":"session.archive","params":{"sessionId":"s1"}}),
        )
        .unwrap();
        assert_eq!(archived["result"]["archived"], true);
        let archived_path = directory
            .path()
            .join("archived_sessions")
            .join("s1")
            .join("rollout.jsonl");
        assert!(
            archived_path.exists(),
            "expected archived rollout at {}",
            archived_path.display()
        );
        assert!(!session::rollout::rollout_path(&state.rollout_root, "s1").exists());
        let again = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":3,"method":"session.archive","params":{"sessionId":"s1"}}),
        )
        .unwrap();
        assert_eq!(again["result"]["alreadyArchived"], true);
    }

    #[test]
    fn session_delete_drops_row_and_unlinks_jsonl() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"s1","runtime":"opencot"}})).unwrap();
        let deleted = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":2,"method":"session.delete","params":{"sessionId":"s1"}}),
        )
        .unwrap();
        assert_eq!(deleted["result"]["deleted"], true);
        assert!(!session::rollout::rollout_path(&state.rollout_root, "s1").exists());
        let remaining: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM logical_sessions WHERE id='s1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
        let resp = dispatch(
            &mut state,
            json!({"jsonrpc":"2.0","id":3,"method":"session.delete","params":{"sessionId":"s1"}}),
        )
        .unwrap();
        assert_eq!(resp["error"]["code"], -32004);
    }

    #[test]
    fn retention_apply_archives_only_old_sessions() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("host.sqlite")).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"session.create","params":{"sessionId":"old","runtime":"opencot"}})).unwrap();
        dispatch(&mut state, json!({"jsonrpc":"2.0","id":2,"method":"session.create","params":{"sessionId":"new","runtime":"opencot"}})).unwrap();
        let ten_days_ms = 10 * 24 * 60 * 60 * 1000_i64;
        state
            .runtime
            .execute(
                "UPDATE logical_sessions SET updated_at=?1 WHERE id='old'",
                [now_ms() - ten_days_ms],
            )
            .unwrap();
        let preview = dispatch(&mut state, json!({"jsonrpc":"2.0","id":3,"method":"retention.preview","params":{"maxAgeMs": ten_days_ms / 2, "limit": 10}})).unwrap();
        let items = preview["result"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "old");
        let apply = dispatch(&mut state, json!({"jsonrpc":"2.0","id":4,"method":"retention.apply","params":{"maxAgeMs": ten_days_ms / 2}})).unwrap();
        assert_eq!(apply["result"]["archived"], 1);
        let status: String = state
            .runtime
            .query_row(
                "SELECT status FROM logical_sessions WHERE id='old'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "archived");
        let status_new: String = state
            .runtime
            .query_row(
                "SELECT status FROM logical_sessions WHERE id='new'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status_new, "idle");
    }

    #[test]
    fn runtime_ingest_is_idempotent_and_indexes_completed_turns() {
        let directory = tempdir().unwrap();
        let mut state = HostState::open(directory.path().join("runtime.sqlite")).unwrap();
        let origin = dispatch(&mut state, json!({"jsonrpc":"2.0","id":1,"method":"turn.origin.upsert","params":{"turnId":"t1","sourceType":"claude","sourceId":"native-turn-1","runtime":"claude","nativeSessionId":"sess"}})).unwrap();
        assert_eq!(origin["result"]["duplicate"], false);
        let duplicate = dispatch(&mut state, json!({"jsonrpc":"2.0","id":2,"method":"turn.origin.upsert","params":{"turnId":"t2","sourceType":"claude","sourceId":"native-turn-1","runtime":"claude"}})).unwrap();
        assert_eq!(duplicate["result"]["duplicate"], true);
        let user = dispatch(&mut state, json!({"jsonrpc":"2.0","id":3,"method":"turn.capture","params":{"eventId":"e-user","sessionId":"runtime:sess","turnId":"t1","role":"user","contentJson":"{\"content\":\"hello\"}","seq":1,"sourceType":"claude","sourceId":"native-turn-1","runtime":"claude","nativeSessionId":"sess"}})).unwrap();
        assert_eq!(user["result"]["status"], "partial");
        let assistant = dispatch(&mut state, json!({"jsonrpc":"2.0","id":4,"method":"turn.capture","params":{"eventId":"e-assistant","sessionId":"runtime:sess","turnId":"t1","role":"assistant","contentJson":"{\"content\":\"world\"}","seq":2,"sourceType":"claude","sourceId":"native-turn-1","runtime":"claude","nativeSessionId":"sess"}})).unwrap();
        assert_eq!(assistant["result"]["status"], "completed");
        let duplicate_event = dispatch(&mut state, json!({"jsonrpc":"2.0","id":5,"method":"turn.capture.retry","params":{"eventId":"e-assistant","sessionId":"runtime:sess","turnId":"t1","role":"assistant","contentJson":"{\"content\":\"world\"}","seq":2,"sourceType":"claude","sourceId":"native-turn-1","runtime":"claude"}})).unwrap();
        assert_eq!(duplicate_event["result"]["duplicate"], true);
        let chunks: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM history_chunks WHERE turn_id='t1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(chunks, 1);
        let jobs: i64 = state.runtime.query_row("SELECT count(*) FROM embedding_jobs WHERE resource_kind='history' AND resource_id=(SELECT id FROM history_chunks WHERE turn_id='t1')", [], |row| row.get(0)).unwrap();
        assert_eq!(jobs, 1);
    }
}
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod delegate;
pub mod adapters;
pub mod cloud;
mod connect;
pub mod agent_gateway;
pub mod binding;
mod config;
mod context;
pub mod agents;
pub mod conversation;
pub mod crew;
pub mod embedding;
mod error;
pub mod event_log;
pub mod expert_layer;
pub mod expert_runtime;
pub mod extension;
mod front_matter;
mod history;
pub mod hooks;
mod jobs;
mod scheduler;
/// Editable intent packages and their frozen versions.
///
/// Public because the agent store resolves a pinned `id@version` mount against
/// it, and the RPC layer is the other caller; keeping it private would put the
/// version reader behind a second copy in one of them.
pub mod intent_package;
/// `intent_load` — read one mounted intent's instructions by id.
pub mod intent_enablement;
pub mod intent_load;
/// Intent suites: several packages edited, versioned and mounted together.
pub mod intent_set;
pub mod l1;
pub mod llm_bridge;
pub mod knowledge;
pub mod memory;
pub mod memory_files;
pub mod merge;
pub mod model_switch;
pub mod plugin_gateway;
pub mod provider_gateway;
pub mod recovery;
mod resource;
mod rpc;
pub mod run;
pub mod runtime;
mod seam;
pub mod session;
pub mod tool;
pub mod tool_policy;
pub mod skill_list;
pub mod skill_load;
pub mod skill_store;
pub mod storage;
/// Bounded subagent definitions, and the native A2A state boundary.
///
/// Public because [`subagent::a2a`] is the A2A state store the crew runner's
/// `A2AExecutor` and the `a2a.*` RPC routes both depend on; a private module
/// would make that half of host-core unreachable outside the crate and the
/// executor untestable from an integration test.
pub mod subagent;
mod surface;
mod task;
pub mod worker;

pub struct HostState {
    /// Runtime connection: sessions, turns, history, tasks, jobs, retrieval
    /// stats. Opened with WAL and foreign_keys.
    pub runtime: Connection,
    /// Memory connection: memory_items, memory_jobs, memory_embeddings, etc.
    /// Independent of `runtime` so embedding search can run concurrently with
    /// the runtime write path without contending on a single `BEGIN IMMEDIATE`.
    pub memory: Connection,
    /// Root directory under which `<rollout_root>/sessions/<id>/rollout.jsonl`
    /// files live.
    pub rollout_root: PathBuf,
    /// Vector embedding backend. Pluggable: defaults to SQLiteLinear (BLOB +
    /// linear scan), can be swapped for HnswStore via `[embedding] backend`
    /// in `<rollout_root>/host-core.toml`.
    pub embedding_store: Arc<dyn embedding::EmbeddingStore>,
    /// Registered memory providers. The built-in SQLite memory RPC remains
    /// the default path; external providers are resolved through this registry.
    pub memory_registry: Arc<memory::registry::MemoryRegistry>,
    /// External recall results for the call currently being dispatched.
    ///
    /// The provider calls are async and the whole RPC chain is synchronous, so
    /// the fetch happens in the async handler and the answer is parked here for
    /// `memory.recall` to pick up. It is keyed by the question it belongs to:
    /// an entry that does not match the query being answered is ignored, so a
    /// stray result can never be spliced into someone else's recall.
    pub pending_external_recall: Option<memory::external::PendingExternalRecall>,
    /// Where `runtime` was opened from.
    ///
    /// Kept so a component that outlives the lock on this struct can reach the
    /// same database without a second guess at the path. The provider gateway
    /// needs it: `rusqlite::Connection` cannot be shared between owners, and
    /// the gateway has to outlive the `HostState` lock that guards this one.
    pub runtime_path: PathBuf,
    /// Lazily loaded local embedding model.
    ///
    /// `None` until something actually needs a vector: loading a 470 MB ONNX
    /// model costs seconds and hundreds of megabytes, and a host that only ever
    /// runs lexical recall should never pay that. The tuple carries the
    /// directory so a request for a different model reloads instead of silently
    /// reusing the wrong one.
    pub embedder: std::sync::Arc<std::sync::Mutex<Option<LoadedEmbedder>>>,
    /// 60-second recall cache, keyed by (namespace, workspace, thread, query).
    pub recall_cache: std::sync::Arc<std::sync::Mutex<memory::recall::RecallCache>>,
    /// Whether the one-time move out of the shared agent namespace has run.
    ///
    /// It is a migration, not a per-call job: the rows it moves were written
    /// before an agent's memory was scoped to `(workspace, agent)`, and nothing
    /// writes that shape any more. Running it once keeps the hot path (a recall
    /// on every turn) free of the check.
    pub memory_namespace_migrated: std::sync::atomic::AtomicBool,
    /// The process tool broker, attached once at bootstrap.
    ///
    /// The catalog has to name every registered tool *with its group* — native,
    /// a plugin's, or an MCP connector's — and that grouping lives on the
    /// broker's definitions rather than in any table. `plugin_tools` knows the
    /// connector half; nothing knows the native half except the broker itself.
    pub tool_broker: std::sync::OnceLock<std::sync::Arc<opencot_tool_broker::ToolBroker>>,
    /// In-memory capabilities belonging to live, authenticated approval terminals.
    pub approval_leases: crate::runtime::approval::ApprovalLeases,
    /// Plugin-declared hooks, as last handed over by `hooks.plugins.register`.
    ///
    /// The host trusts the **registration act**, not a file: the desktop only
    /// sends a plugin here after its own store said "enabled and trusted" and
    /// its enable-time `process` grant went through. Memory rather than a
    /// sidecar so a registration cannot outlive the state that justified it —
    /// see `hooks::plugins` for the reasoning.
    pub hook_plugins: std::sync::Arc<
        std::sync::RwLock<Vec<hooks::plugins::PluginHookLayer>>,
    >,
}

/// One loaded local embedding model, keyed by the directory it came from.
pub struct LoadedEmbedder {
    pub dir: String,
    pub model: String,
    pub embedder: opencot_embed::Embedder,
}

impl HostState {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let runtime_path = path.as_ref();
        let memory_path = runtime_path.with_file_name("memory.sqlite");
        Self::open_split(runtime_path, memory_path)
    }

    pub fn open_split(
        runtime_path: impl AsRef<Path>,
        memory_path: impl AsRef<Path>,
    ) -> Result<Self> {
        let runtime_path = runtime_path.as_ref();
        let memory_path = memory_path.as_ref();
        storage::state::ensure_parent_directory(runtime_path)?;
        storage::state::ensure_parent_directory(memory_path)?;
        let rollout_root = runtime_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        // Two independent connections. Previously we ATTACHed memory.sqlite as
        // `memorydb` on the runtime connection, but a single connection means
        // a long-lived `BEGIN IMMEDIATE` on the runtime side blocked the
        // embedding search thread. Splitting them lets readers proceed
        // independently of writers.
        let runtime = Connection::open(runtime_path)
            .with_context(|| format!("open runtime db {}", runtime_path.display()))?;
        let memory = Connection::open(memory_path)
            .with_context(|| format!("open memory db {}", memory_path.display()))?;
        // Reshaping the database is the one moment where a bad build can cost
        // data that no retry brings back, so it gets two guards: a copy of the
        // file as it was, and a lock so two processes cannot reshape it at once.
        // Both are conditional on there being an upgrade to do — a normal start
        // pays neither.
        let upgrading = storage::migrations::upgrade_pending(&runtime);
        let maintenance_lock_path = runtime_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("opencot-maintenance.lock");
        let _maintenance = if upgrading {
            match storage::lock::acquire_within(
                &maintenance_lock_path,
                "a schema upgrade",
                std::time::Duration::from_secs(2),
            ) {
                Ok(lock) => Some(lock),
                Err(error) => {
                    // A second host on the same file is a deployment mistake, not
                    // a reason to refuse to start: the copy below is the guard
                    // that actually protects the data.
                    tracing::warn!("{error:#}; continuing without the maintenance lock");
                    None
                }
            }
        } else {
            None
        };
        let schema_snapshot = if upgrading {
            storage::upgrade::take(&runtime, runtime_path, "upgrade")?
        } else {
            None
        };

        runtime.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS schema_migrations (
              version INTEGER PRIMARY KEY,
              applied_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS schema_migrations (
              version INTEGER PRIMARY KEY,
              applied_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS logical_sessions (
              id TEXT PRIMARY KEY,
              workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
              runtime TEXT NOT NULL,
              project_path TEXT,
              title TEXT NOT NULL DEFAULT '',
              status TEXT NOT NULL DEFAULT 'idle',
              settings_json TEXT NOT NULL DEFAULT '{}',
              parent_session_id TEXT REFERENCES logical_sessions(id) ON DELETE SET NULL,
              kind TEXT NOT NULL DEFAULT 'root',
              owner_task_id TEXT,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS runtime_sessions (
              id TEXT PRIMARY KEY,
              logical_session_id TEXT NOT NULL REFERENCES logical_sessions(id) ON DELETE CASCADE,
              runtime TEXT NOT NULL,
              native_session_id TEXT,
              status TEXT NOT NULL DEFAULT 'active',
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              UNIQUE(logical_session_id, runtime)
            );
            CREATE INDEX IF NOT EXISTS idx_runtime_sessions_logical ON runtime_sessions(logical_session_id, runtime);

            CREATE TABLE IF NOT EXISTS turns (
              id TEXT PRIMARY KEY,
              session_id TEXT NOT NULL REFERENCES logical_sessions(id) ON DELETE CASCADE,
              status TEXT NOT NULL DEFAULT 'running',
              provider_id TEXT,
              model_id TEXT,
              error_code TEXT,
              input_tokens INTEGER NOT NULL DEFAULT 0,
              output_tokens INTEGER NOT NULL DEFAULT 0,
              usage_json TEXT,
              memory_usage_json TEXT,
              started_at INTEGER NOT NULL,
              ended_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_host_turns_session ON turns(session_id, started_at DESC);

            -- Per-session transcript now lives in JSONL rollout files at
            -- <rollout_root>/sessions/<id>/rollout.jsonl. The old `messages` table is
            -- migrated and dropped by `migrate_messages_table_to_rollout`.

            CREATE TABLE IF NOT EXISTS turn_origins (
              turn_id TEXT PRIMARY KEY REFERENCES turns(id) ON DELETE CASCADE,
              source_type TEXT NOT NULL,
              source_id TEXT NOT NULL,
              runtime TEXT NOT NULL,
              native_session_id TEXT,
              prompt_hash TEXT,
              event_id TEXT,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              UNIQUE(source_type, source_id),
              UNIQUE(event_id)
            );
            CREATE INDEX IF NOT EXISTS idx_host_turn_origins_runtime ON turn_origins(runtime, native_session_id);

            CREATE TABLE IF NOT EXISTS runtime_ingest_events (
              event_id TEXT PRIMARY KEY,
              session_id TEXT NOT NULL,
              turn_id TEXT NOT NULL,
              role TEXT NOT NULL,
              source_type TEXT NOT NULL,
              source_id TEXT NOT NULL,
              created_at INTEGER NOT NULL,
              UNIQUE(source_type, source_id, event_id)
            );
            CREATE INDEX IF NOT EXISTS idx_host_ingest_turn ON runtime_ingest_events(turn_id, created_at);

            CREATE TABLE IF NOT EXISTS history_chunks (
              id TEXT PRIMARY KEY,
              session_id TEXT NOT NULL REFERENCES logical_sessions(id) ON DELETE CASCADE,
              turn_id TEXT REFERENCES turns(id) ON DELETE SET NULL,
              user_text TEXT NOT NULL,
              assistant_summary TEXT NOT NULL,
              content TEXT NOT NULL,
              content_hash TEXT NOT NULL,
              scope_type TEXT,
              scope_id TEXT,
              importance INTEGER NOT NULL DEFAULT 3,
              status TEXT NOT NULL DEFAULT 'active',
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              UNIQUE(session_id, turn_id),
              UNIQUE(content_hash)
            );
            CREATE INDEX IF NOT EXISTS idx_host_history_session ON history_chunks(session_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_host_history_scope ON history_chunks(scope_type, scope_id, created_at DESC);
            CREATE VIRTUAL TABLE IF NOT EXISTS history_chunks_fts USING fts5(
              chunk_id UNINDEXED, session_id UNINDEXED, content, tokenize='trigram'
            );

            CREATE TABLE IF NOT EXISTS history_embeddings (
              chunk_id TEXT PRIMARY KEY REFERENCES history_chunks(id) ON DELETE CASCADE,
              model TEXT NOT NULL,
              dimensions INTEGER NOT NULL,
              embedding BLOB NOT NULL,
              content_hash TEXT NOT NULL,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS retrieval_stats (
              resource_kind TEXT NOT NULL,
              resource_id TEXT NOT NULL,
              candidate_count INTEGER NOT NULL DEFAULT 0,
              selected_count INTEGER NOT NULL DEFAULT 0,
              explicit_count INTEGER NOT NULL DEFAULT 0,
              score_sum REAL NOT NULL DEFAULT 0,
              last_candidate_at INTEGER,
              last_selected_at INTEGER,
              temperature TEXT NOT NULL DEFAULT 'unseen',
              updated_at INTEGER NOT NULL,
              PRIMARY KEY(resource_kind, resource_id)
            );
            CREATE INDEX IF NOT EXISTS idx_host_retrieval_temperature ON retrieval_stats(resource_kind, temperature, updated_at DESC);

            CREATE TABLE IF NOT EXISTS embedding_jobs (
              id TEXT PRIMARY KEY,
              resource_kind TEXT NOT NULL,
              resource_id TEXT NOT NULL,
              content_hash TEXT NOT NULL,
              content TEXT NOT NULL DEFAULT '',
              status TEXT NOT NULL DEFAULT 'pending',
              attempt INTEGER NOT NULL DEFAULT 0,
              lease_until INTEGER,
              error_code TEXT,
              error_message TEXT,
              created_at INTEGER NOT NULL,
              started_at INTEGER,
              completed_at INTEGER,
              updated_at INTEGER NOT NULL,
              UNIQUE(resource_kind, resource_id, content_hash)
            );
            CREATE INDEX IF NOT EXISTS idx_host_embedding_jobs_status ON embedding_jobs(status, updated_at);

            CREATE TABLE IF NOT EXISTS tasks (
              id TEXT PRIMARY KEY,
              parent_session_id TEXT NOT NULL REFERENCES logical_sessions(id) ON DELETE CASCADE,
              child_session_id TEXT NOT NULL REFERENCES logical_sessions(id) ON DELETE CASCADE,
              parent_turn_id TEXT REFERENCES turns(id) ON DELETE SET NULL,
              mode TEXT NOT NULL,
              agent_name TEXT NOT NULL,
              prompt TEXT NOT NULL,
              context_mode TEXT NOT NULL DEFAULT 'fresh',
              status TEXT NOT NULL DEFAULT 'planned',
              cancel_requested INTEGER NOT NULL DEFAULT 0,
              attempt INTEGER NOT NULL DEFAULT 0,
              lease_until INTEGER,
              result_json TEXT,
              error_code TEXT,
              error_message TEXT,
              created_at INTEGER NOT NULL,
              started_at INTEGER,
              completed_at INTEGER,
              updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_host_tasks_parent ON tasks(parent_session_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_host_tasks_status ON tasks(status, updated_at);
            CREATE INDEX IF NOT EXISTS idx_host_tasks_child ON tasks(child_session_id);

            CREATE TABLE IF NOT EXISTS task_inputs (
              id TEXT PRIMARY KEY,
              task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
              prompt TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'queued',
              created_at INTEGER NOT NULL,
              consumed_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_host_task_inputs_queue ON task_inputs(task_id, status, created_at);

            CREATE TABLE IF NOT EXISTS task_events (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
              session_id TEXT NOT NULL REFERENCES logical_sessions(id) ON DELETE CASCADE,
              event_type TEXT NOT NULL,
              payload_json TEXT NOT NULL,
              seq INTEGER NOT NULL,
              created_at INTEGER NOT NULL,
              UNIQUE(task_id, seq)
            );
            CREATE INDEX IF NOT EXISTS idx_host_task_events_task ON task_events(task_id, seq);

            CREATE TABLE IF NOT EXISTS memory_meta (
              key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS memory_items (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL,
              scope_type TEXT NOT NULL,
              scope_id TEXT,
              memory_type TEXT NOT NULL,
              canonical_key TEXT,
              content TEXT NOT NULL,
              normalized_content TEXT NOT NULL,
              confidence REAL NOT NULL DEFAULT 0.5,
              importance INTEGER NOT NULL DEFAULT 3,
              status TEXT NOT NULL DEFAULT 'active',
              sensitivity TEXT NOT NULL DEFAULT 'normal',
              content_hash TEXT NOT NULL,
              source_message_id TEXT,
              source_channel TEXT,
              source_endpoint TEXT,
              source_session_id TEXT,
              source_turn_id TEXT,
              observed_at INTEGER,
              valid_from INTEGER,
              valid_until INTEGER,
              expires_at INTEGER,
              supersedes_id TEXT REFERENCES memory_items(id) ON DELETE SET NULL,
              conflict_group TEXT,
              -- Provenance. Without these a memory is an assertion with no
              -- evidence: the quote is what a person reads to decide whether to
              -- trust it, and the event ids are what an export has to carry for
              -- anyone else to check it.
              verbatim_quote TEXT,
              quote_event_id TEXT,
              source_event_ids TEXT NOT NULL DEFAULT '[]',
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              last_used_at INTEGER,
              use_count INTEGER NOT NULL DEFAULT 0,
              UNIQUE(namespace, scope_type, scope_id, content_hash)
            );
            "#,
        )?;

        memory.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS memory_meta (
              key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS memory_items (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL,
              scope_type TEXT NOT NULL,
              scope_id TEXT,
              memory_type TEXT NOT NULL,
              canonical_key TEXT,
              content TEXT NOT NULL,
              normalized_content TEXT NOT NULL,
              confidence REAL NOT NULL DEFAULT 0.5,
              importance INTEGER NOT NULL DEFAULT 3,
              status TEXT NOT NULL DEFAULT 'active',
              sensitivity TEXT NOT NULL DEFAULT 'normal',
              content_hash TEXT NOT NULL,
              source_message_id TEXT,
              source_channel TEXT,
              source_endpoint TEXT,
              source_session_id TEXT,
              source_turn_id TEXT,
              observed_at INTEGER,
              valid_from INTEGER,
              valid_until INTEGER,
              expires_at INTEGER,
              supersedes_id TEXT REFERENCES memory_items(id) ON DELETE SET NULL,
              conflict_group TEXT,
              -- Provenance. Without these a memory is an assertion with no
              -- evidence: the quote is what a person reads to decide whether to
              -- trust it, and the event ids are what an export has to carry for
              -- anyone else to check it.
              verbatim_quote TEXT,
              quote_event_id TEXT,
              source_event_ids TEXT NOT NULL DEFAULT '[]',
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              last_used_at INTEGER,
              use_count INTEGER NOT NULL DEFAULT 0,
              UNIQUE(namespace, scope_type, scope_id, content_hash)
            );
            CREATE INDEX IF NOT EXISTS idx_host_memory_scope ON memory_items(namespace, scope_type, scope_id, status);
            CREATE INDEX IF NOT EXISTS idx_memory_items_status ON memory_items(status, importance, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memory_items_canonical_key ON memory_items(namespace, scope_type, scope_id, canonical_key, status);
            CREATE UNIQUE INDEX IF NOT EXISTS idx_memory_items_content_hash ON memory_items(namespace, scope_type, scope_id, content_hash);
            CREATE VIRTUAL TABLE IF NOT EXISTS memory_items_fts USING fts5(
              memory_id UNINDEXED, namespace UNINDEXED, content, tokenize='unicode61'
            );

            CREATE TABLE IF NOT EXISTS memory_versions (
              id TEXT PRIMARY KEY, memory_id TEXT NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE,
              version INTEGER NOT NULL, content TEXT NOT NULL, confidence REAL NOT NULL,
              change_type TEXT NOT NULL, changed_at INTEGER NOT NULL, changed_by TEXT NOT NULL,
              UNIQUE(memory_id, version)
            );
            CREATE TABLE IF NOT EXISTS memory_sources (
              id TEXT PRIMARY KEY, memory_id TEXT NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE,
              source_type TEXT NOT NULL, source_id TEXT NOT NULL, source_hash TEXT, excerpt TEXT, created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS memory_links (
              from_memory_id TEXT NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE,
              to_memory_id TEXT NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE,
              relation TEXT NOT NULL, confidence REAL NOT NULL DEFAULT 0.5, created_at INTEGER NOT NULL,
              PRIMARY KEY(from_memory_id, to_memory_id, relation)
            );
            CREATE TABLE IF NOT EXISTS memory_checkpoints (
              id TEXT PRIMARY KEY, source_name TEXT NOT NULL, start_conversation_id INTEGER,
              end_conversation_id INTEGER NOT NULL, status TEXT NOT NULL, summary TEXT,
              created_at INTEGER NOT NULL, completed_at INTEGER, UNIQUE(source_name, end_conversation_id)
            );
            CREATE TABLE IF NOT EXISTS memory_jobs (
              id TEXT PRIMARY KEY, job_type TEXT NOT NULL, status TEXT NOT NULL,
              input_start_id INTEGER, input_end_id INTEGER, attempt INTEGER NOT NULL DEFAULT 0,
              lease_until INTEGER, error TEXT, created_at INTEGER NOT NULL, started_at INTEGER, completed_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS memory_embeddings (
              memory_id TEXT PRIMARY KEY REFERENCES memory_items(id) ON DELETE CASCADE,
              model TEXT NOT NULL, dimensions INTEGER NOT NULL, embedding BLOB NOT NULL,
              content_hash TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
            );

            -- Raw evidence: the messages a memory could have come from.
            -- Immutable — corrections append, nothing is rewritten — so every
            -- distilled claim can be traced back to what was actually said.
            CREATE TABLE IF NOT EXISTS memory_events (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              session_id TEXT,
              turn_id TEXT,
              role TEXT NOT NULL,
              event_type TEXT NOT NULL,
              content TEXT NOT NULL,
              content_hash TEXT NOT NULL,
              created_at INTEGER NOT NULL,
              UNIQUE(namespace, content_hash)
            );
            CREATE INDEX IF NOT EXISTS idx_memory_events_session
              ON memory_events(namespace, session_id, created_at DESC);
            CREATE VIRTUAL TABLE IF NOT EXISTS memory_events_fts USING fts5(
              event_id UNINDEXED, namespace UNINDEXED, content, tokenize='unicode61'
            );

            -- Distilled claims, not yet trusted. A row here is a proposal that
            -- carries its own quote and provenance; it becomes a `memory_items`
            -- row only when promotion accepts it (or a person does).
            CREATE TABLE IF NOT EXISTS memory_candidates (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              session_id TEXT,
              turn_id TEXT,
              event_id TEXT,
              candidate_type TEXT NOT NULL,
              assertion TEXT NOT NULL,
              verbatim_quote TEXT NOT NULL,
              subject TEXT,
              confidence TEXT NOT NULL,
              importance TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'pending',
              promotion_reason TEXT NOT NULL DEFAULT '',
              extractor_version TEXT NOT NULL DEFAULT '',
              -- Other spellings of `subject`, as a JSON array. Carried on the
              -- candidate rather than in the alias table so a rejected
              -- candidate cannot leave a stray alias pointing at nothing.
              entity_aliases TEXT NOT NULL DEFAULT '[]',
              memory_id TEXT,
              decided_at INTEGER,
              decided_by TEXT,
              created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_candidates_status
              ON memory_candidates(namespace, status, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memory_candidates_event
              ON memory_candidates(event_id);

            -- L3: what the facts are *about*.
            --
            -- One memory names at most one entity, the same `subject` it was
            -- filed under, so the aggregate is a `GROUP BY` rather than a join
            -- table. That is a deliberate simplification: a many-to-many link
            -- table buys nothing until recall actually needs to hop between
            -- entities, and it costs a second write on every promotion.
            CREATE TABLE IF NOT EXISTS memory_entities (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              entity_type TEXT NOT NULL DEFAULT 'topic',
              canonical_name TEXT NOT NULL,
              aliases TEXT NOT NULL DEFAULT '[]',
              atom_count INTEGER NOT NULL DEFAULT 0,
              last_promoted_at INTEGER,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              UNIQUE(namespace, canonical_name)
            );
            CREATE INDEX IF NOT EXISTS idx_memory_entities_name
              ON memory_entities(namespace, canonical_name);
            CREATE INDEX IF NOT EXISTS idx_memory_entities_count
              ON memory_entities(namespace, atom_count DESC);

            -- Aliases resolve a second name to an existing entity. The primary
            -- key is (namespace, alias) — tighter than a link table on purpose:
            -- an alias pointing at two entities makes every lookup a coin flip,
            -- and there is no case where that is better than refusing to
            -- normalise.
            CREATE TABLE IF NOT EXISTS memory_entity_aliases (
              namespace TEXT NOT NULL DEFAULT 'default',
              alias TEXT NOT NULL,
              entity_id TEXT NOT NULL,
              created_at INTEGER NOT NULL,
              PRIMARY KEY (namespace, alias)
            );

            -- L3: the long-form page, one per entity.
            --
            -- `dirty` means the atoms changed after this summary was written.
            -- A dirty page is never recalled: a stale summary read as current
            -- is worse than no summary at all.
            CREATE TABLE IF NOT EXISTS memory_entity_pages (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              entity_id TEXT NOT NULL,
              summary_markdown TEXT NOT NULL DEFAULT '',
              headline TEXT NOT NULL DEFAULT '',
              topics TEXT NOT NULL DEFAULT '[]',
              dirty INTEGER NOT NULL DEFAULT 1,
              regen_attempt_count INTEGER NOT NULL DEFAULT 0,
              summary_version INTEGER NOT NULL DEFAULT 0,
              last_regen_at INTEGER,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              UNIQUE(namespace, entity_id)
            );
            CREATE INDEX IF NOT EXISTS idx_memory_entity_pages_dirty
              ON memory_entity_pages(namespace, dirty, updated_at DESC);
            CREATE VIRTUAL TABLE IF NOT EXISTS memory_entity_pages_fts USING fts5(
              entity_id UNINDEXED, namespace UNINDEXED, headline, summary,
              tokenize='unicode61'
            );

            -- L2.5: episodes — the diary layer.
            --
            -- An episode is not a distilled fact: it is "what happened, when,
            -- with whom, and how it felt". Facts answer a question; episodes
            -- answer "what was that about". Kept apart from `memory_items`
            -- because merging the two makes every factual recall drag mood
            -- along with it.
            CREATE TABLE IF NOT EXISTS memory_episodes (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              session_id TEXT,
              occurred_at INTEGER NOT NULL,
              summary TEXT NOT NULL,
              verbatim_quote TEXT NOT NULL DEFAULT '',
              people TEXT NOT NULL DEFAULT '[]',
              topics TEXT NOT NULL DEFAULT '[]',
              emotion TEXT,
              created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_episodes_time
              ON memory_episodes(namespace, occurred_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memory_episodes_session
              ON memory_episodes(namespace, session_id, occurred_at DESC);
            CREATE VIRTUAL TABLE IF NOT EXISTS memory_episodes_fts USING fts5(
              episode_id UNINDEXED, namespace UNINDEXED, summary, verbatim, people, topics,
              tokenize='unicode61'
            );

            -- Periodic digests: a roll-up over a window, so "what did we do
            -- last week" does not have to be answered by re-reading episodes.
            CREATE TABLE IF NOT EXISTS memory_digests (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              period TEXT NOT NULL,
              start_at INTEGER NOT NULL,
              end_at INTEGER NOT NULL,
              summary TEXT NOT NULL,
              stats TEXT NOT NULL DEFAULT '{}',
              created_at INTEGER NOT NULL,
              UNIQUE(namespace, period, end_at)
            );

            -- The audit trail. Every automated decision that changes what the
            -- user can recall writes one row here, so "why did this memory
            -- disappear" has an answer that is not a guess.
            CREATE TABLE IF NOT EXISTS memory_journal (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              action TEXT NOT NULL,
              actor TEXT NOT NULL DEFAULT 'auto',
              target_kind TEXT,
              target_id TEXT,
              note TEXT NOT NULL DEFAULT '',
              created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_journal_time
              ON memory_journal(namespace, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memory_journal_target
              ON memory_journal(namespace, target_kind, target_id);

            -- Archived rows. Nothing is deleted outright: a duplicate or an
            -- expired memory moves here with its full payload, and only the
            -- retention window can remove it for good.
            CREATE TABLE IF NOT EXISTS memory_archives (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              kind TEXT NOT NULL,
              original_id TEXT NOT NULL,
              reason TEXT NOT NULL,
              payload TEXT NOT NULL,
              archived_at INTEGER NOT NULL,
              purge_after INTEGER,
              UNIQUE(namespace, kind, original_id)
            );
            CREATE INDEX IF NOT EXISTS idx_memory_archives_time
              ON memory_archives(namespace, archived_at DESC);

            -- Entities the current thread has been talking about, most recent
            -- first. This is what makes "那个项目最近怎么样" resolvable when the
            -- question names nothing searchable.
            CREATE TABLE IF NOT EXISTS memory_thread_entities (
              namespace TEXT NOT NULL DEFAULT 'default',
              thread_id TEXT NOT NULL,
              entity_id TEXT NOT NULL,
              last_seen_at INTEGER NOT NULL,
              source TEXT NOT NULL DEFAULT 'recall_hit',
              PRIMARY KEY (namespace, thread_id, entity_id)
            );
            CREATE INDEX IF NOT EXISTS idx_memory_thread_entities_seen
              ON memory_thread_entities(namespace, thread_id, last_seen_at DESC);

            -- One row per maintenance pass, so the settings page can say what
            -- the last run actually did instead of only when it ran.
            CREATE TABLE IF NOT EXISTS memory_maintenance_runs (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              trigger TEXT NOT NULL,
              checked INTEGER NOT NULL DEFAULT 0,
              archived INTEGER NOT NULL DEFAULT 0,
              purged INTEGER NOT NULL DEFAULT 0,
              merged INTEGER NOT NULL DEFAULT 0,
              failed INTEGER NOT NULL DEFAULT 0,
              note TEXT NOT NULL DEFAULT '',
              started_at INTEGER NOT NULL,
              finished_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_memory_maintenance_runs_time
              ON memory_maintenance_runs(namespace, started_at DESC);

            -- Scope. `memory_items.scope_type/scope_id` used to be written as a
            -- constant ('agent', namespace). They now carry the real answer to
            -- "how far does this fact reach":
            --
            --   agent     — a preference or an identity. True for this agent in
            --               every workspace ("answer with the conclusion first").
            --   workspace — a fact about one project ("this repo uses SQLite").
            --
            -- Getting this wrong is not cosmetic: a project fact recalled in the
            -- wrong repository is a confident, wrong statement.
            CREATE INDEX IF NOT EXISTS idx_memory_items_scope
              ON memory_items(namespace, scope_type, scope_id, status);

            -- Tree over the entities, so a large memory library can be browsed
            -- the way a filesystem is: root / branch / leaf, where a leaf points
            -- at exactly one memory.
            CREATE TABLE IF NOT EXISTS memory_nodes (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              parent_id TEXT,
              level TEXT NOT NULL DEFAULT 'branch',
              name TEXT NOT NULL,
              atom_id TEXT,
              sort_order INTEGER NOT NULL DEFAULT 0,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_nodes_parent
              ON memory_nodes(namespace, parent_id, sort_order, name);

            -- Host files: markdown the *person* writes (AGENTS.md, memory/*.md).
            -- Indexed, never rewritten. This is the one place where a memory can
            -- enter without going through the extractor, which is exactly what
            -- someone wants when they already know what to write.
            CREATE TABLE IF NOT EXISTS memory_host_files (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              workspace_id TEXT,
              path TEXT NOT NULL,
              kind TEXT NOT NULL DEFAULT 'doc',
              size INTEGER NOT NULL DEFAULT 0,
              mtime_ns INTEGER NOT NULL DEFAULT 0,
              content TEXT NOT NULL DEFAULT '',
              content_hash TEXT NOT NULL DEFAULT '',
              indexed_at INTEGER NOT NULL,
              UNIQUE(namespace, path)
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS memory_host_files_fts USING fts5(
              file_id UNINDEXED, namespace UNINDEXED, path, content,
              tokenize='unicode61'
            );

            -- One row per extraction pass. The settings page shows "last extracted
            -- 3 min ago, 2 candidates" from this; without it the pipeline is
            -- invisible whether it is working or silently doing nothing.
            CREATE TABLE IF NOT EXISTS memory_extract_runs (
              id TEXT PRIMARY KEY,
              namespace TEXT NOT NULL DEFAULT 'default',
              session_id TEXT,
              model TEXT NOT NULL DEFAULT '',
              candidates INTEGER NOT NULL DEFAULT 0,
              promoted INTEGER NOT NULL DEFAULT 0,
              merged INTEGER NOT NULL DEFAULT 0,
              dropped INTEGER NOT NULL DEFAULT 0,
              needs_review INTEGER NOT NULL DEFAULT 0,
              duration_ms INTEGER NOT NULL DEFAULT 0,
              note TEXT NOT NULL DEFAULT '',
              created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_extract_runs_time
              ON memory_extract_runs(namespace, created_at DESC);
            "#,
        )?;

        // Columns and indexes added after their tables first shipped are owned
        // by `storage::migrations`, not here. This used to be a second place
        // that knew the schema, and while both existed a database could leave
        // `apply_runtime_migrations` without a column the rest of this file
        // reads — see `tests/schema_convergence.rs`.
        // Read the one-time cleanup gate *before* the migrations run, because
        // `apply_runtime_migrations` stamps the version at the end of itself and
        // the question would already be answered by the time we got to ask it.
        let purge_legacy_rollouts = storage::migrations::history_cleanup_pending(&runtime)?;
        // Deliberately *not* one transaction around the batch. The
        // `plugin_generations` rebuild has to turn `foreign_keys` off, and that
        // pragma is a no-op inside a transaction — so a single outer transaction
        // would make that step run with enforcement on. What makes a partial run
        // safe instead is that every step is shape-guarded and re-runnable: the
        // next open converges from wherever the last one stopped, and the
        // snapshot above covers the case where it cannot.
        let migrated = storage::migrations::apply_runtime_migrations(&runtime).map(|_| ());
        if let Err(error) = migrated {
            let hint = match schema_snapshot.as_ref() {
                Some(path) => format!(
                    "schema upgrade failed; the database as it was is kept at {} \
                     (restore with: opencot-host-core --restore-snapshot <file>)",
                    path.display()
                ),
                None => "schema upgrade failed on a database with no schema to back up".to_owned(),
            };
            return Err(error.context(hint));
        }
        runtime.execute(
            "UPDATE logical_sessions
             SET workspace_id = (
               SELECT id FROM workspaces WHERE workspaces.root_path = logical_sessions.project_path
             )
             WHERE workspace_id IS NULL AND project_path IS NOT NULL",
            [],
        )?;
        storage::migrations::apply_memory_migrations(&memory)?;
        if upgrading {
            // Keep the newest few and drop the rest: a snapshot per start would
            // fill the profile directory in a week of retries.
            let pruned = storage::upgrade::prune(
                &storage::upgrade::snapshot_dir(runtime_path),
                storage::upgrade::SNAPSHOT_KEEP,
            )
            .unwrap_or(0);
            if pruned > 0 {
                tracing::info!("pruned {pruned} old schema snapshots");
            }
        }
        // The built-in agent catalog is gone on purpose. An agent is something a
        // person writes; seeding four of them made the library look populated
        // while nothing behind them existed, which is exactly the failure the
        // previous catalog shipped with.
        // Retire the append-only JSONL transcripts, once, ever. They are the one
        // thing in the storage layer that no migration can reach: the tables live
        // in SQLite and this gate covers them, but these are files on disk, so
        // the purge has to be driven from here where `rollout_root` is in scope.
        // `session.create` and friends still write these files, which is exactly
        // why this cannot be an always-run step — see
        // `storage::migrations::history_cleanup_pending`.
        if purge_legacy_rollouts {
            purge_legacy_rollout_files(&rollout_root)?;
        }
        let embedding_store: Arc<dyn embedding::EmbeddingStore> =
            build_embedding_store(runtime_path, memory_path, &rollout_root)?;
        Ok(Self {
            runtime,
            memory,
            rollout_root,
            embedding_store,
            memory_registry: Arc::new(memory::registry::MemoryRegistry::new()),
            pending_external_recall: None,
            runtime_path: runtime_path.to_path_buf(),
            embedder: std::sync::Arc::new(std::sync::Mutex::new(None)),
            recall_cache: std::sync::Arc::new(std::sync::Mutex::new(
                memory::recall::RecallCache::new(60_000, 512),
            )),
            memory_namespace_migrated: std::sync::atomic::AtomicBool::new(false),
            tool_broker: std::sync::OnceLock::new(),
            approval_leases: Default::default(),
            hook_plugins: std::sync::Arc::new(std::sync::RwLock::new(Vec::new())),
        })
    }

    /// Return the shared memory provider registry used by host integrations.
    pub fn memory_registry(&self) -> Arc<memory::registry::MemoryRegistry> {
        Arc::clone(&self.memory_registry)
    }
}

/// Where agent directories live.
///
/// There is no installation-wide location any more: an agent lives under the
/// workspace it belongs to (`<workspace>/agents/<id>/`), so the host asks the
/// workspace for its root rather than reading a configured path. See
/// `agents::store`.
fn build_embedding_store(
    runtime_path: &Path,
    memory_path: &Path,
    rollout_root: &Path,
) -> Result<Arc<dyn embedding::EmbeddingStore>> {
    let cfg_path = rollout_root.join("host-core.toml");
    let cfg = config::EmbeddingConfig::from_path_or_default(&cfg_path);
    match cfg.backend {
        config::EmbeddingBackend::SqliteLinear => {
            let store =
                embedding::sqlite_linear::SqliteLinearStore::open(runtime_path, memory_path)?;
            Ok(Arc::new(store))
        }
        config::EmbeddingBackend::LinearInMemory => {
            let meta_dir = rollout_root.join("embeddings");
            let runtime_conn = Connection::open(runtime_path).with_context(|| {
                format!(
                    "open runtime for linear_in_memory {}",
                    runtime_path.display()
                )
            })?;
            let memory_conn = Connection::open(memory_path).with_context(|| {
                format!("open memory for linear_in_memory {}", memory_path.display())
            })?;
            let store = embedding::linear_in_memory::LinearInMemoryStore::open(
                &meta_dir,
                runtime_conn,
                memory_conn,
            )?;
            Ok(Arc::new(store))
        }
    }
}

/// Delete every per-session JSONL transcript under `rollout_root`.
///
/// Called exactly once per installation, gated on
/// [`storage::migrations::history_cleanup_pending`]. The transcripts being
/// removed hold nothing a migration can read: they are the old format whose
/// `content_json` had no schema, which is the whole reason the VS Code-style
/// part tables exist. Keeping them would leave two authorities for the same
/// transcript, and a snapshot assembled from whichever one happened to answer
/// first.
///
/// Errors are collected rather than short-circuited. A rollout file that cannot
/// be removed — held open on Windows, permissions on a synced folder — must not
/// stop the host from opening; the leftover file is inert because nothing reads
/// it as authority any more. `archived_sessions` is swept too, or an archived
/// transcript would survive the purge that retired its live counterpart.
fn purge_legacy_rollout_files(rollout_root: &Path) -> Result<()> {
    let mut failures = Vec::new();
    for bucket in ["sessions", "archived_sessions"] {
        let dir = rollout_root.join(bucket);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            // A missing directory is the converged state, not a failure: there
            // was nothing to retire.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                failures.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(e) = removed {
                failures.push(format!("{}: {e}", path.display()));
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "purge legacy rollout transcripts: {}",
            failures.join("; ")
        ))
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Wall-clock millis, for modules that need a timestamp of their own.
///
/// A named alias rather than making callers reach into the crate root: the crew
/// modules take their clock as an argument where they can and only need this
/// where a default is unavoidable.
pub fn now_ms_public() -> i64 {
    now_ms()
}

fn param_string(params: &Value, key: &str, required: bool) -> Result<Option<String>, Value> {
    match params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(value) => Ok(Some(value.to_string())),
        None if required => {
            Err(json!({ "code": -32602, "message": format!("missing parameter: {key}") }))
        }
        None => Ok(None),
    }
}

fn workspace_id_param(params: &Value) -> Result<Option<String>, Value> {
    param_string(params, "workspaceId", false)
}

fn workspace_root(state: &HostState, workspace_id: &str) -> Result<String, Value> {
    state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id=?1",
            params![workspace_id],
            |row| row.get(0),
        )
        .map_err(|error| {
            json!({
                "code": if matches!(error, rusqlite::Error::QueryReturnedNoRows) { -32004 } else { -32001 },
                "message": if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
                    format!("workspace not found: {workspace_id}")
                } else {
                    error.to_string()
                }
            })
        })
}

fn assert_session_access(
    state: &HostState,
    session_id: &str,
    workspace_id: Option<&str>,
) -> Result<Option<String>, Value> {
    let owner: Option<String> = state
        .runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id=?1",
            params![session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|error| json!({"code":-32001,"message":error.to_string()}))?
        .flatten();
    let Some(owner_value) = owner.as_deref() else {
        if workspace_id.is_some() {
            return Err(json!({"code":-32004,"message":"session not found in workspace"}));
        }
        return Ok(None);
    };
    if let Some(expected) = workspace_id {
        if owner_value != expected {
            return Err(json!({"code":-32004,"message":"session not found in workspace"}));
        }
    }
    Ok(owner)
}

pub fn dispatch(state: &mut HostState, request: Value) -> Result<Value> {
    rpc::router::dispatch(state, request)
}
fn create_session(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = param_string(params, "sessionId", true)?.unwrap();
    let runtime = param_string(params, "runtime", true)?.unwrap();
    let workspace_id = workspace_id_param(params)?;
    let project_path = match workspace_id.as_deref() {
        Some(workspace_id) => Some(workspace_root(state, workspace_id)?),
        None => param_string(params, "projectPath", false)?,
    };
    let title = param_string(params, "title", false)?.unwrap_or_default();
    let parent_session_id = param_string(params, "parentSessionId", false)?;
    let kind = param_string(params, "kind", false)?.unwrap_or_else(|| "root".to_string());
    let owner_task_id = param_string(params, "ownerTaskId", false)?;
    if kind != "root" && kind != "subagent" {
        return Err(json!({"code":-32602,"message":"kind must be root or subagent"}));
    }
    if kind == "subagent" {
        let parent = parent_session_id.as_deref().ok_or_else(
            || json!({"code":-32602,"message":"parentSessionId is required for subagent sessions"}),
        )?;
        if owner_task_id.is_none() {
            return Err(
                json!({"code":-32602,"message":"ownerTaskId is required for subagent sessions"}),
            );
        }
        let exists: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM logical_sessions WHERE id=?1",
                params![parent],
                |row| row.get(0),
            )
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        if exists == 0 {
            return Err(json!({"code":-32004,"message":"parent session not found"}));
        }
    }
    if let Some(existing_workspace) = state
        .runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id=?1",
            params![&id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|error| json!({"code":-32001,"message":error.to_string()}))?
        .flatten()
    {
        if workspace_id
            .as_deref()
            .is_some_and(|requested| requested != existing_workspace)
        {
            return Err(json!({"code":-32004,"message":"session belongs to another workspace"}));
        }
    }
    let now = now_ms();
    /*
     * The agent this session belongs to, when the caller names one.
     *
     * `agentId` is what makes a channel's bound agent real: the persona, the
     * agent's own memory layer and the model all come from the session's
     * composition, and a session without a pin has no identity at all. The plan
     * is resolved *before* the session row is touched, so a refusal (an
     * unknown agent, or a session that already belongs to another agent) leaves
     * no half-made session behind.
     */
    let mut alias = param_string(params, "agentId", false)?;
    if let Some(uid) = params.get("agentUid") {
        alias = Some(agents::identity::resolve(
            &state.runtime,
            workspace_id.as_deref().unwrap_or_default(),
            uid,
            alias.as_deref(),
        )?);
    }
    let pin = match alias.as_deref() {
        Some(agent_id) => Some(
            session::composition::plan_pin(
                &state.runtime,
                &id,
                agent_id,
                workspace_id.as_deref(),
                now,
            )
            .map_err(|error| json!({ "code": error.code(), "message": error.message() }))?,
        ),
        None => None,
    };
    let tx = state
        .runtime
        .transaction()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    tx.execute(
        "INSERT INTO logical_sessions (id, workspace_id, runtime, project_path, title, status, parent_session_id, kind, owner_task_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'idle', ?6, ?7, ?8, ?9, ?9) ON CONFLICT(id) DO UPDATE SET workspace_id=COALESCE(excluded.workspace_id, logical_sessions.workspace_id), runtime=excluded.runtime, project_path=COALESCE(excluded.project_path, logical_sessions.project_path), title=excluded.title, parent_session_id=excluded.parent_session_id, kind=excluded.kind, owner_task_id=excluded.owner_task_id, updated_at=excluded.updated_at",
        params![id, workspace_id, runtime, project_path, title, parent_session_id, kind, owner_task_id, now],
    ).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if let Some(session::composition::PinPlan::Pin(snapshot)) = pin {
        session::composition::save(&tx, &id, &snapshot, now)
            .map_err(|error| json!({"code":-32001,"message":error.to_string()}))?;
    }
    let agent_uid: Option<String> = tx
        .query_row(
            "SELECT agent_uid FROM agent_session_compositions WHERE session_id=?",
            [&id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?
        .flatten();
    tx.commit()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut writer = session::rollout::RolloutWriter::open(&state.rollout_root, &id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    writer
        .append(&session::rollout::RolloutEvent::SessionMeta {
            id: id.clone(),
            runtime: runtime.clone(),
            project_path: project_path.clone(),
            title: title.clone(),
            kind: kind.clone(),
            created_at: now,
        })
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(
        json!({ "session": { "id": id, "workspaceId": workspace_id, "agentUid": agent_uid, "runtime": runtime, "projectPath": project_path, "title": title, "status": "idle", "parentSessionId": parent_session_id, "kind": kind, "ownerTaskId": owner_task_id } }),
    )
}

fn list_sessions(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let include_deleted = params["includeDeleted"] == true;
    let workspace_id = workspace_id_param(params)?;
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(50)
        .clamp(1, if include_deleted { 5000 } else { 100 });
    let mut stmt = state
        .runtime
        .prepare(
            "SELECT id, COALESCE(workspace_id,trash.workspace), runtime, project_path, title, status, parent_session_id, kind, owner_task_id, created_at, updated_at,
                    COALESCE(is_pinned, 0) AS is_pinned,
                    -- How many branches this conversation has. The rail shows a
                    -- fork badge from it; asking per row from the renderer would
                    -- be one query per conversation in the list.
                    (SELECT COUNT(*) FROM session_branches b
                      WHERE b.session_id = logical_sessions.id) AS branch_count,
                    -- Which agent this conversation pinned, if any. The rail
                    -- shows that agent's avatar instead of a generic chat
                    -- glyph, so who you are talking to is answerable without
                    -- opening the row. A plain chat has no pin and no avatar.
                    (SELECT c.agent_id FROM agent_session_compositions c
                      WHERE c.session_id = logical_sessions.id) AS agent_id,
                    -- Where this conversation was handed over, if it was. A
                    -- rotation starts a *successor* session, so the rail has to
                    -- be able to say `continues in <id>` without a query per row
                    -- — and without it, a rotated session looks like an ordinary
                    -- conversation that simply stopped.
                    (SELECT p.next_session_id FROM context_checkpoints p
                      WHERE p.session_id = logical_sessions.id AND p.kind = 'rotate'
                      ORDER BY p.id DESC LIMIT 1) AS continued_by,
                    (SELECT c.agent_uid FROM agent_session_compositions c
                      WHERE c.session_id = logical_sessions.id) AS agent_uid,
                    trash.session_id IS NOT NULL, copies.source, trash.deleted_at
             FROM logical_sessions
             LEFT JOIN session_recycle trash ON trash.session_id=logical_sessions.id
             LEFT JOIN session_copies copies ON copies.target=logical_sessions.id
             WHERE (?1 IS NULL OR COALESCE(workspace_id,trash.workspace)=?1)
               AND (trash.session_id IS NULL OR (?3 AND trash.purged=0))
             ORDER BY COALESCE(is_pinned, 0) DESC, updated_at DESC, id ASC
             LIMIT ?2",
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt
        .query_map(params![workspace_id, limit, include_deleted], |row| {
            Ok(json!({
                "deleted": row.get::<_, bool>(16)?,
                "branchOf": row.get::<_, Option<String>>(17)?,
                "deletedAt": row.get::<_, Option<i64>>(18)?,
                "id": row.get::<_, String>(0)?,
                "workspaceId": row.get::<_, Option<String>>(1)?,
                "runtime": row.get::<_, String>(2)?,
                "projectPath": row.get::<_, Option<String>>(3)?,
                "title": row.get::<_, String>(4)?,
                "status": row.get::<_, String>(5)?,
                "parentSessionId": row.get::<_, Option<String>>(6)?,
                "kind": row.get::<_, String>(7)?,
                "ownerTaskId": row.get::<_, Option<String>>(8)?,
                "createdAt": row.get::<_, i64>(9)?,
                "updatedAt": row.get::<_, i64>(10)?,
                "isPinned": row.get::<_, i64>(11)? != 0,
                "branchCount": row.get::<_, i64>(12)?,
                "agentId": row.get::<_, Option<String>>(13)?,
                "agentUid": row.get::<_, Option<String>>(15)?,
                "continuedBy": row.get::<_, Option<String>>(14)?
            }))
        })
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let sessions = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"sessions": sessions}))
}

fn get_session(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = param_string(params, "sessionId", true)?.unwrap();
    let workspace_id = workspace_id_param(params)?;
    assert_session_access(state, &id, workspace_id.as_deref())?;
    let session = state.runtime.query_row(
        "SELECT id, workspace_id, runtime, project_path, title, status, parent_session_id, kind, owner_task_id, created_at, updated_at, settings_json,
         (SELECT agent_uid FROM agent_session_compositions WHERE session_id=?1),
         (SELECT agent_id FROM agent_session_compositions WHERE session_id=?1)
         FROM logical_sessions WHERE id = ?1",
        params![id],
        |row| Ok(json!({
            "id": row.get::<_, String>(0)?, "workspaceId": row.get::<_, Option<String>>(1)?,
            "runtime": row.get::<_, String>(2)?, "projectPath": row.get::<_, Option<String>>(3)?,
            "title": row.get::<_, String>(4)?, "status": row.get::<_, String>(5)?,
            "parentSessionId": row.get::<_, Option<String>>(6)?, "kind": row.get::<_, String>(7)?,
            "ownerTaskId": row.get::<_, Option<String>>(8)?, "createdAt": row.get::<_, i64>(9)?,
            "updatedAt": row.get::<_, i64>(10)?,
            "agentUid": row.get::<_, Option<String>>(12)?,
            "agentId": row.get::<_, Option<String>>(13)?,
            // A malformed blob reads as "no preferences", matching every other
            // consumer of this column. The pane needs `allowedTools` back to
            // add to it, and a hand-edited row must not fail a read.
            "settings": row
                .get::<_, Option<String>>(11)?
                .and_then(|json| serde_json::from_str::<Value>(&json).ok())
                .unwrap_or_else(|| json!({})),
        })),
    ).map_err(|e| json!({"code": if matches!(e, rusqlite::Error::QueryReturnedNoRows) {-32004} else {-32001}, "message": e.to_string()}))?;
    // Checking a binding before every turn must not load and serialize the
    // conversation (including attachments) just to read its identity.
    if params.get("metadataOnly").and_then(Value::as_bool) == Some(true) {
        return Ok(json!({"session": session}));
    }
    let transcript = session::store::list_branch_transcript(&state.runtime, &id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let unanswered = session::history::unanswered(&state.runtime, &id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let points = session::lifecycle::boundaries(&state.runtime, &id, &transcript)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let messages: Vec<Value> = transcript
        .iter()
        .enumerate()
        .map(|(index, m)| {
            // `seq` on the wire is the message's **position in this
            // transcript**, which is what every consumer has always meant by it.
            // The column behind it is scoped to the turn instead, so passing it
            // through would report `1, 1, 1` for a three-turn conversation and
            // silently break the monotonic ordering `message.append` promises.
            // The turn-scoped number is still available as `turnSeq` for anyone
            // ordering within one turn.
            //
            // `text` and `thinking` sit beside the parts rather than being
            // derived from them: `content_json` is what the LLM produced and a
            // part list is a rendering of it, so a consumer that only wants the
            // text need not know which part kind carries it.
            let content: Value = serde_json::from_str(&m.content_json).unwrap_or(Value::Null);
            let text = content.get("text").and_then(Value::as_str).unwrap_or_default();
            let thinking = content
                .get("thinking")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut row = json!({
                "id": m.id,
                "branchable": points.get(&m.id).is_some_and(|entry| entry.0),
                "sourceTurnId": points.get(&m.id).and_then(|entry| entry.1.as_ref()),
                "turnId": m.turn_id,
                "role": m.role,
                "contentJson": m.content_json,
                "seq": index as i64 + 1,
                "turnSeq": m.seq,
                "createdAt": m.created_at,
                "text": text,
                "thinking": thinking,
                "parts": m.parts.iter().map(|part| {
                    let data: Value = serde_json::from_str(&part.data_json).unwrap_or(Value::Null);
                    json!({ "id": format!("{}-{}-{}", m.id, part.idx, part.kind),
                            "kind": part.kind, "data": data })
                }).collect::<Vec<_>>(),
            });
            if let Some(status) = unanswered.get(&m.turn_id) {
                row["unanswered"] = json!(status);
            }
            row
        })
        .collect();
    let branch = session::store::current_branch(&state.runtime, &id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let checkpoints = session::store::list_checkpoints(&state.runtime, &id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut response = json!({
        "session": session,
        "messages": messages,
        "branchId": branch.branch_id,
        "checkpoints": checkpoints.iter().map(|c| json!({
            "checkpointId": c.id, "turnId": c.turn_id,
            "label": c.label, "createdAt": c.created_at,
        })).collect::<Vec<_>>(),
    });
    if params.get("includeRecovery").and_then(Value::as_bool) == Some(true) {
        response["recovery"] = agent_gateway::recovery::read_scoped(&state.runtime, params)
            .map_err(|e| json!({"code": -32001,"message": e.to_string()}))?;
    }
    Ok(response)
}

fn session_info(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = param_string(params, "sessionId", true)?.unwrap();
    let workspace_id = workspace_id_param(params)?;
    assert_session_access(state, &id, workspace_id.as_deref())?;
    let exists: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM logical_sessions WHERE id=?1",
            params![id],
            |row| row.get(0),
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if exists == 0 {
        return Err(json!({"code":-32004,"message":"session not found"}));
    }
    let settings_json: String = state
        .runtime
        .query_row(
            "SELECT settings_json FROM logical_sessions WHERE id=?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap_or_else(|_| "{}".to_string());
    let settings = serde_json::from_str::<Value>(&settings_json).unwrap_or_else(|_| json!({}));
    let mut stmt = state.runtime.prepare("SELECT memory_usage_json FROM turns WHERE session_id=?1 AND memory_usage_json IS NOT NULL ORDER BY started_at ASC")
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt
        .query_map(params![id], |row| row.get::<_, String>(0))
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut turns = 0i64;
    let mut retrieved = 0i64;
    let mut injected = 0i64;
    let mut fts_matched = 0i64;
    let mut vector_matched = 0i64;
    let mut fts_enabled = false;
    let mut vector_enabled = false;
    let mut last = Value::Null;
    for row in rows {
        let usage = serde_json::from_str::<Value>(
            &row.map_err(|e| json!({"code":-32001,"message":e.to_string()}))?,
        )
        .unwrap_or_else(|_| json!({}));
        turns += 1;
        retrieved += usage
            .get("retrievedCount")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        injected += usage
            .get("injectedCount")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if usage
            .get("ftsEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            fts_enabled = true;
        }
        if usage
            .get("vectorEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            vector_enabled = true;
        }
        if usage
            .get("ftsMatched")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            fts_matched += 1;
        }
        if usage
            .get("vectorMatched")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            vector_matched += 1;
        }
        last = usage;
    }
    Ok(
        json!({"sessionId": id, "runtime": "pi", "settings": settings, "memory": {"turns": turns, "retrievedCount": retrieved, "injectedCount": injected, "ftsEnabled": fts_enabled, "ftsMatched": fts_matched, "vectorEnabled": vector_enabled, "vectorMatched": vector_matched, "last": last}}),
    )
}

fn update_session_settings(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = param_string(params, "sessionId", true)?.unwrap();
    let workspace_id = workspace_id_param(params)?;
    assert_session_access(state, &id, workspace_id.as_deref())?;
    let updates = params
        .get("settings")
        .and_then(Value::as_object)
        .ok_or_else(|| json!({"code":-32602,"message":"settings must be an object"}))?;
    let current_json: String = state
        .runtime
        .query_row(
            "SELECT settings_json FROM logical_sessions WHERE id=?1",
            params![id],
            |row| row.get(0),
        )
        .map_err(|_| json!({"code":-32004,"message":"session not found"}))?;
    let mut merged =
        serde_json::from_str::<serde_json::Map<String, Value>>(&current_json).unwrap_or_default();
    for key in [
        "contextTraceEnabled",
        "embeddingsEnabled",
        "autoMemoryEnabled",
        "historyRetrievalEnabled",
        "retrievalLogEnabled",
    ] {
        if let Some(value) = updates.get(key) {
            if !value.is_boolean() {
                return Err(json!({"code":-32602,"message":format!("{key} must be boolean")}));
            }
            merged.insert(key.to_string(), value.clone());
        }
    }
    for key in ["historyRetrievalLimit", "historyRetrievalMaxChars"] {
        if let Some(value) = updates.get(key) {
            if !value.is_i64() || value.as_i64().unwrap_or(0) < 1 {
                return Err(
                    json!({"code":-32602,"message":format!("{key} must be a positive integer")}),
                );
            }
            merged.insert(key.to_string(), value.clone());
        }
    }
    // Generation controls. These are *rejected* rather than ignored when
    // malformed, which is why the earlier list stopped at the retrieval knobs:
    // the composer sends a thinking level on every mode change, and a silent
    // drop would leave the picker showing a level the run does not use — a
    // control that looks live and is not.
    if let Some(value) = updates.get("thinkingLevel") {
        let level = value.as_str().ok_or_else(|| {
            json!({"code":-32602,"message":format!(
                "thinkingLevel must be one of: {}",
                session::run_settings::THINKING_LEVELS.join(", ")
            )})
        })?;
        if !session::run_settings::THINKING_LEVELS.contains(&level) {
            return Err(json!({"code":-32602,"message":format!(
                "thinkingLevel must be one of: {}",
                session::run_settings::THINKING_LEVELS.join(", ")
            )}));
        }
        merged.insert("thinkingLevel".to_string(), Value::String(level.to_string()));
    }
    if let Some(value) = updates.get("permissionMode") {
        let mode = value.as_str().ok_or_else(|| {
            json!({"code":-32602,"message":format!(
                "permissionMode must be one of: {}",
                session::run_settings::PERMISSION_MODES.join(", ")
            )})
        })?;
        if !session::run_settings::PERMISSION_MODES.contains(&mode) {
            return Err(json!({"code":-32602,"message":format!(
                "permissionMode must be one of: {}",
                session::run_settings::PERMISSION_MODES.join(", ")
            )}));
        }
        merged.insert("permissionMode".to_string(), Value::String(mode.to_string()));
    }
    // The tools this session has agreed to run without asking. An approval is
    // per invocation, so without this the answer to "stop asking me about
    // `run_in_terminal`" is "switch the whole session to auto" — which also
    // stops asking about everything else. Rejected rather than filtered: a
    // caller that sends a bad name should learn about it, not silently get a
    // whitelist that does not contain what it asked for.
    if let Some(value) = updates.get("allowedTools") {
        let items = value.as_array().ok_or_else(|| {
            json!({"code":-32602,"message":"allowedTools must be an array of tool names"})
        })?;
        let mut names: Vec<String> = Vec::new();
        for item in items {
            let name = item.as_str().ok_or_else(|| {
                json!({"code":-32602,"message":"allowedTools entries must be strings"})
            })?;
            let name = name.trim();
            if !session::run_settings::is_valid_tool_name(name) {
                return Err(json!({"code":-32602,"message":format!(
                    "not a tool name: {name:?} (max {} chars, identifier characters only)",
                    session::run_settings::MAX_TOOL_NAME_LEN
                )}));
            }
            if !names.iter().any(|existing| existing == name) {
                names.push(name.to_string());
            }
        }
        if names.len() > session::run_settings::MAX_ALLOWED_TOOLS {
            return Err(json!({"code":-32602,"message":format!(
                "allowedTools holds at most {} names",
                session::run_settings::MAX_ALLOWED_TOOLS
            )}));
        }
        merged.insert("allowedTools".to_string(), json!(names));
    }
    // `null` is meaningful for the output cap: it means "the model's own
    // default". Rejecting it would leave a user who cleared the field unable to
    // get back to the default without a restart.
    for key in ["maxOutputTokens", "contextBudget"] {
        if let Some(value) = updates.get(key) {
            if value.is_null() {
                merged.insert(key.to_string(), Value::Null);
                continue;
            }
            let n = value.as_u64().ok_or_else(|| {
                json!({"code":-32602,"message":format!("{key} must be a positive integer or null")})
            })?;
            if n < 1 {
                return Err(json!({"code":-32602,"message":format!("{key} must be at least 1")}));
            }
            merged.insert(key.to_string(), json!(n));
        }
    }
    let settings = Value::Object(merged);
    let now = now_ms();
    state
        .runtime
        .execute(
            "UPDATE logical_sessions SET settings_json=?2, updated_at=?3 WHERE id=?1",
            params![id, settings.to_string(), now],
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if let Ok(mut writer) = session::rollout::RolloutWriter::open(&state.rollout_root, &id) {
        let _ = writer.append(&session::rollout::RolloutEvent::Settings {
            at: now,
            settings: settings.clone(),
        });
    }
    Ok(json!({"sessionId": id, "settings": settings}))
}

/// Name a session after the first thing somebody said to it.
///
/// A session created from an agent is titled with the *agent's* name, and every
/// session of that agent then reads "WS Reviewer" in the rail — a list of
/// identical rows that tells you nothing about which conversation is which.
///
/// The first user message is the honest title: it is what the conversation is
/// about, and it exists from the moment there is anything to distinguish. Later
/// messages do not rename it — a title that follows the conversation is one
/// nobody can find twice.
///
/// Only the *default* title is replaced: a title a person typed is theirs, and
/// `rename_session` is the only thing that may change it afterwards. The check
/// is "no user message yet", not a string comparison against the agent's name,
/// because the name can be edited between the create and the first turn.
pub(crate) fn adopt_title_from_first_message(state: &HostState, session_id: &str, text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Has anyone spoken here yet? The message this call belongs to has not been
    // written when the run is being seeded, so "zero" means "this is the first".
    let spoken: i64 = state
        .runtime
        .query_row(
            "SELECT COUNT(*) FROM session_messages WHERE session_id = ?1 AND role = 'user'",
            params![session_id],
            |row| row.get(0),
        )
        .ok()?;
    if spoken > 0 {
        return None;
    }
    let title = title_from_prompt(trimmed);
    let changed = state
        .runtime
        .execute(
            "UPDATE logical_sessions SET title = ?2, updated_at = ?3 WHERE id = ?1",
            params![session_id, &title, now_ms()],
        )
        .ok()?;
    (changed > 0).then_some(title)
}

/// First line of a prompt, flattened and cut to something a rail row can show.
///
/// Cut on a character boundary and without a trailing ellipsis: the row already
/// truncates with CSS, and a stored "…" would be part of the name a person then
/// copies or searches for.
/// A session title, derived from the first thing the person said.
///
/// The title is what the rail is scanned by, so it has to read like a topic
/// rather than like the first line of a transcript. Real first lines carry
/// scaffolding that says nothing about the work: a greeting ("你好", "hi"),
/// a politeness marker ("请问", "帮我"), and the sentence punctuation that makes
/// a chat message a sentence.
///
/// ```text
/// "你好 你现在能做什么事情。"  →  "你现在能做什么事情"
/// "hi, can you review this?"   →  "can you review this"
/// ```
///
/// Deliberately **not** a model call. A generated title would read slightly
/// better on some messages, but it costs a round trip in the middle of the very
/// first exchange, and it can fail — leaving a session named "New chat" for a
/// reason nobody can see. This is a pure function of the prompt: same input,
/// same title, no network, and nothing to wait for.
pub(crate) fn title_from_prompt(text: &str) -> String {
    const MAX_CHARS: usize = 48;
    /// Openers that carry no topic. Longest first, so "请问" is not left as "问".
    const OPENERS: [&str; 12] = [
        "hello", "你好", "您好", "请问", "帮我", "我想", "help me", "hi", "hey", "嗨", "在吗", "请",
    ];
    /// The separators that follow an opener, and the punctuation a title ends on.
    const PUNCTUATION: [char; 16] = [
        '。', '．', '.', '？', '?', '！', '!', '；', ';', '，', ',', '、', '：', ':', ' ', '\u{3000}',
    ];

    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(text);
    let mut title = line.split_whitespace().collect::<Vec<_>>().join(" ");
    title = title.trim_matches(|c: char| PUNCTUATION.contains(&c)).to_string();

    // Peel openers until one is not found. "你好 请问 帮我..." is one request with
    // three false starts, and each is trimmed the same way.
    loop {
        let lower = title.to_lowercase();
        let Some(opener) = OPENERS.iter().find(|opener| lower.starts_with(*opener)) else {
            break;
        };
        let rest = title[opener.len()..]
            .trim_start_matches(|c: char| PUNCTUATION.contains(&c))
            .to_string();
        if rest.is_empty() {
            break;
        }
        title = rest;
    }
    title = title.trim_matches(|c: char| PUNCTUATION.contains(&c)).to_string();

    let taken: String = title.chars().take(MAX_CHARS).collect();
    if taken.trim().is_empty() {
        "New chat".to_string()
    } else {
        taken.trim().to_string()
    }
}

fn rename_session(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = param_string(params, "sessionId", true)?.unwrap();
    let workspace_id = workspace_id_param(params)?;
    assert_session_access(state, &id, workspace_id.as_deref())?;
    let title = param_string(params, "title", false)?.unwrap_or_default();
    let changed = state
        .runtime
        .execute(
            "UPDATE logical_sessions SET title=?2, updated_at=?3 WHERE id=?1",
            params![&id, &title, now_ms()],
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if changed == 0 {
        return Err(json!({"code":-32004,"message":"session not found"}));
    }
    if let Ok(mut writer) = session::rollout::RolloutWriter::open(&state.rollout_root, &id) {
        let _ = writer.append(&session::rollout::RolloutEvent::Settings {
            at: now_ms(),
            settings: json!({"title": title}),
        });
    }
    Ok(json!({"sessionId": id, "title": title}))
}

/// The workspace a session belongs to, read from the session row itself.
///
/// `session.archive` / `session.delete` accept an optional `workspaceId`, and
/// `SessionEnd` can only be fired for a workspace the host knows: the layers to
/// run live in that workspace's `hooks.json`. A caller that sent only a session
/// id (the CLI, a plugin, a script) therefore ended a conversation with **no
/// hook running at all** — the one failure shape the hook framework exists to
/// avoid. [`assert_session_access`] already reads that row for its own check and
/// hands the owner back, so the answer costs no second query.
///
/// `None` means the row belongs to no workspace (the runtime-only sessions
/// created by `note_turn_origin` have no `workspace_id`), and then there is
/// genuinely nothing to run.
fn archive_session(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = param_string(params, "sessionId", true)?.unwrap();
    let workspace_id = workspace_id_param(params)?;
    // The access check already reads the row and returns its owner, so this is
    // the workspace `SessionEnd` will run in — even for a caller that sent only
    // a session id (see the doc comment above).
    let hook_workspace = assert_session_access(state, &id, workspace_id.as_deref())?;
    let now = now_ms();
    let changed = state
        .runtime
        .execute(
            "UPDATE logical_sessions SET status='archived', updated_at=?2 WHERE id=?1 AND status!='archived'",
            params![&id, now],
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if changed == 0 {
        let exists: i64 = state
            .runtime
            .query_row(
                "SELECT count(*) FROM logical_sessions WHERE id=?1",
                params![&id],
                |row| row.get(0),
            )
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        if exists == 0 {
            return Err(json!({"code":-32004,"message":"session not found"}));
        }
        return Ok(json!({"sessionId": id, "archived": false, "alreadyArchived": true}));
    }
    let src = session::rollout::rollout_path(&state.rollout_root, &id);
    if src.exists() {
        let dst_dir = state
            .rollout_root
            .join("archived_sessions")
            .join(src.parent().unwrap().file_name().unwrap());
        std::fs::create_dir_all(&dst_dir).ok();
        let dst = dst_dir.join("rollout.jsonl");
        if let Err(e) = std::fs::rename(&src, &dst) {
            if std::fs::copy(&src, &dst).is_ok() {
                let _ = std::fs::remove_file(&src);
            } else {
                return Err(
                    json!({"code":-32001,"message":format!("archive rollout move failed: {e}")}),
                );
            }
        }
    }
    // `SessionEnd`: archiving ends the conversation. Notification only — the
    // hooks have no text to inject and nothing to decide. Detached so a slow
    // hook cannot hold the archive RPC.
    if let Some(workspace_id) = hook_workspace.as_deref() {
        if let Some(paths) = crate::hooks::paths_for(state, workspace_id) {
            crate::hooks::exec::fire_and_forget(
                paths,
                "session.ended",
                json!({
                    "session_id": id.as_str(),
                    "workspace_id": workspace_id,
                    "reason": "archived",
                }),
                Some(workspace_id.to_owned()),
            );
        }
    }
    Ok(json!({"sessionId": id, "archived": true}))
}
fn delete_session(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    remove_session(state, params, None)
}
fn remove_session(state: &mut HostState, params: &Value, purge: Option<&str>) -> Result<Value, Value> {
    let id = param_string(params, "sessionId", true)?.unwrap();
    let workspace_id = workspace_id_param(params)?;
    // Read before the DELETE: once the row is gone there is nothing left to ask,
    // and `SessionEnd` would be dropped exactly when nobody passes `workspaceId`.
    let hook_workspace = assert_session_access(state, &id, workspace_id.as_deref())?;
    let tx = state
        .runtime
        .transaction()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // The transcript tables have no foreign key to `logical_sessions`, so the
    // cascade has to be explicit. Skipping it would leave messages for a
    // session that no longer exists, and `list_messages` would still hand them
    // to anything that knew the old id.
    if let Some(owner) = purge {
        session::lifecycle::purge_records(&tx, &id, owner)
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    }
    session::store::delete_session_transcript(&tx, &id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let changed = tx
        .execute("DELETE FROM logical_sessions WHERE id=?1", params![&id])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if changed == 0 {
        let _ = tx.rollback();
        return Err(json!({"code":-32004,"message":"session not found"}));
    }
    tx.commit()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // Knowledge references live in knowledge.sqlite; drop this session's rows
    // on deletion so a later session reusing the id cannot inherit them.
    let knowledge_path = crate::knowledge::store::db_path(&state.runtime_path);
    if let Ok(conn) = crate::knowledge::store::open(&knowledge_path) {
        let _ = crate::knowledge::store::delete_session_refs(&conn, &id);
    }
    let p = session::rollout::rollout_path(&state.rollout_root, &id);
    if purge.is_some() {
        if let Some(folder) = p.parent().and_then(|dir|dir.file_name()) {
            let archived = state.rollout_root.join("archived_sessions").join(folder).join("rollout.jsonl");
            let _ = std::fs::remove_file(archived);
        }
    }
    if p.exists() {
        let _ = std::fs::remove_file(&p);
        if let Some(parent) = p.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
    // `SessionEnd` for a deleted session. Same notification-only, detached
    // contract as the archive path.
    if let Some(workspace_id) = hook_workspace.as_deref() {
        if let Some(paths) = crate::hooks::paths_for(state, workspace_id) {
            crate::hooks::exec::fire_and_forget(
                paths,
                "session.ended",
                json!({
                    "session_id": id.as_str(),
                    "workspace_id": workspace_id,
                    "reason": "deleted",
                }),
                Some(workspace_id.to_owned()),
            );
        }
    }
    Ok(json!({"sessionId": id, "deleted": true, "purged": purge.is_some()}))
}

fn retention_preview(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let max_age_ms = params.get("maxAgeMs").and_then(Value::as_i64).ok_or_else(
        || json!({"code":-32602,"message":"maxAgeMs must be an integer (milliseconds)"}),
    )?;
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(50)
        .clamp(1, 500);
    let cutoff = now_ms().saturating_sub(max_age_ms);
    let mut stmt = state
        .runtime
        .prepare(
            "SELECT id, runtime, project_path, title, updated_at              FROM logical_sessions              WHERE status != 'archived' AND updated_at < ?1              ORDER BY updated_at ASC LIMIT ?2",
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt
        .query_map(params![cutoff, limit], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "runtime": row.get::<_, String>(1)?,
                "projectPath": row.get::<_, Option<String>>(2)?,
                "title": row.get::<_, String>(3)?,
                "updatedAt": row.get::<_, i64>(4)?,
                "ageMs": now_ms().saturating_sub(row.get::<_, i64>(4)?),
            }))
        })
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let items: Vec<Value> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"cutoff": cutoff, "items": items}))
}

fn retention_apply(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let max_age_ms = params.get("maxAgeMs").and_then(Value::as_i64).ok_or_else(
        || json!({"code":-32602,"message":"maxAgeMs must be an integer (milliseconds)"}),
    )?;
    let cutoff = now_ms().saturating_sub(max_age_ms);
    // We need a separate read-only connection here: archive_session takes
    // &mut HostState, so we cannot hold the runtime stmt borrow across the
    // loop. Cloning the connection would be wrong (each Connection owns its
    // file handle); instead we open a short-lived read-only connection to
    // the same SQLite file. WAL mode makes this safe.
    // Pull ids in a separate function so the immutable borrow on conn ends
    // before we mutably borrow state again.
    fn collect_ids(path: &str, cutoff: i64) -> rusqlite::Result<Vec<String>> {
        let conn = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut stmt = conn.prepare(
            "SELECT id FROM logical_sessions WHERE status != 'archived' AND updated_at < ?1",
        )?;
        let rows = stmt.query_map(params![cutoff], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    }
    let path = state
        .runtime
        .path()
        .ok_or_else(|| json!({"code":-32001,"message":"runtime connection has no path"}))?;
    let ids: Vec<String> =
        collect_ids(path, cutoff).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut archived: u64 = 0;
    for id in &ids {
        let _ = archive_session(state, &json!({"sessionId": id}));
        archived += 1;
    }
    Ok(json!({"cutoff": cutoff, "archived": archived}))
}

fn upsert_runtime_session(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let logical_session_id = param_string(params, "logicalSessionId", true)?.unwrap();
    let runtime = param_string(params, "runtime", true)?.unwrap();
    let native_session_id = param_string(params, "nativeSessionId", false)?;
    let id = format!("{}:{}", logical_session_id, runtime);
    let now = now_ms();
    state.runtime.execute("INSERT INTO runtime_sessions (id, logical_session_id, runtime, native_session_id, status, created_at, updated_at) VALUES (?1,?2,?3,?4,'active',?5,?5) ON CONFLICT(logical_session_id,runtime) DO UPDATE SET native_session_id=excluded.native_session_id,status='active',updated_at=excluded.updated_at", params![&id,&logical_session_id,&runtime,native_session_id,now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(
        json!({"session":{"id":id,"logicalSessionId":logical_session_id,"runtime":runtime,"nativeSessionId":native_session_id,"status":"active"}}),
    )
}

fn list_runtime_sessions(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let logical_session_id = param_string(params, "logicalSessionId", true)?.unwrap();
    let mut stmt = state.runtime.prepare("SELECT id, logical_session_id, runtime, native_session_id, status, created_at, updated_at FROM runtime_sessions WHERE logical_session_id=?1 ORDER BY runtime ASC").map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt.query_map(params![&logical_session_id], |row| Ok(json!({"id":row.get::<_,String>(0)?,"logicalSessionId":row.get::<_,String>(1)?,"runtime":row.get::<_,String>(2)?,"nativeSessionId":row.get::<_,Option<String>>(3)?,"status":row.get::<_,String>(4)?,"createdAt":row.get::<_,i64>(5)?,"updatedAt":row.get::<_,i64>(6)?}))).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let sessions: Vec<Value> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"sessions":sessions}))
}

fn begin_turn(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let session_id = param_string(params, "sessionId", true)?.unwrap();
    let turn_id = param_string(params, "turnId", true)?.unwrap();
    let provider_id = param_string(params, "providerId", false)?;
    let model_id = param_string(params, "modelId", false)?;
    if let Ok(existing) = state.runtime.query_row(
        "SELECT status FROM turns WHERE id = ?1",
        params![turn_id],
        |row| row.get::<_, String>(0),
    ) {
        return Ok(
            json!({ "turnId": turn_id, "status": existing, "duplicate": existing == "completed" }),
        );
    }
    let now = now_ms();
    let changed = state
        .runtime
        .execute(
            "UPDATE logical_sessions SET status='running', updated_at=?2 WHERE id=?1",
            params![session_id, now],
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if changed == 0 {
        return Err(json!({"code":-32004,"message":"session not found"}));
    }
    // The turn goes through the store so it lands in the branch tree: a raw
    // `INSERT` here leaves `parent_turn_id` NULL, which makes every subsequent
    // turn a second *root* rather than a continuation — and a root no branch
    // head points at is invisible to the transcript, unreachable by
    // `session.fork`, and impossible to roll back to.
    session::store::resolve_turn(&state.runtime, &session_id, Some(&turn_id), now)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state.runtime.execute("INSERT INTO turns (id, session_id, status, provider_id, model_id, started_at) VALUES (?1, ?2, 'running', ?3, ?4, ?5) ON CONFLICT(id) DO UPDATE SET status='running'", params![turn_id, session_id, provider_id, model_id, now])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if let Ok(mut writer) = session::rollout::RolloutWriter::open(&state.rollout_root, &session_id)
    {
        let _ = writer.append(&session::rollout::RolloutEvent::TurnBegin {
            turn_id: turn_id.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            at: now,
        });
    }
    Ok(json!({ "turnId": turn_id, "status": "running" }))
}

fn upsert_turn_origin(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let turn_id = param_string(params, "turnId", true)?.unwrap();
    let source_type = param_string(params, "sourceType", true)?.unwrap();
    let source_id = param_string(params, "sourceId", true)?.unwrap();
    let runtime = param_string(params, "runtime", true)?.unwrap();
    let native_session_id = param_string(params, "nativeSessionId", false)?;
    let prompt_hash = param_string(params, "promptHash", false)?;
    let event_id = param_string(params, "eventId", false)?;
    let now = now_ms();
    let duplicate = state.runtime.query_row("SELECT turn_id FROM turn_origins WHERE source_type=?1 AND source_id=?2 OR event_id IS NOT NULL AND event_id=?3", params![&source_type, &source_id, event_id.as_deref()], |row| row.get::<_, String>(0)).optional()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?.is_some();
    if duplicate {
        return Ok(json!({"turnId": turn_id, "duplicate": true}));
    }
    let session_id =
        param_string(params, "sessionId", false)?.unwrap_or_else(|| format!("runtime:{}", runtime));
    state.runtime.execute("INSERT OR IGNORE INTO logical_sessions (id,runtime,status,created_at,updated_at) VALUES (?1,?2,'idle',?3,?3)", params![&session_id,&runtime,now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state.runtime.execute("INSERT OR IGNORE INTO turns (id,session_id,status,started_at) VALUES (?1,?2,'running',?3)", params![&turn_id,&session_id,now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state.runtime.execute("INSERT INTO turn_origins (turn_id,source_type,source_id,runtime,native_session_id,prompt_hash,event_id,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8)", params![&turn_id,&source_type,&source_id,&runtime,native_session_id,prompt_hash,event_id,now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"turnId": turn_id, "duplicate": false}))
}

fn capture_turn(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let event_id = param_string(params, "eventId", true)?.unwrap();
    let session_id = param_string(params, "sessionId", true)?.unwrap();
    let turn_id = param_string(params, "turnId", true)?.unwrap();
    let role = param_string(params, "role", true)?.unwrap();
    let content_json = param_string(params, "contentJson", true)?.unwrap();
    let seq = params
        .get("seq")
        .and_then(Value::as_i64)
        .ok_or_else(|| json!({"code":-32602,"message":"seq must be an integer"}))?;
    let source_type =
        param_string(params, "sourceType", false)?.unwrap_or_else(|| "runtime".to_string());
    let source_id = param_string(params, "sourceId", false)?.unwrap_or_else(|| event_id.clone());
    let runtime = param_string(params, "runtime", false)?.unwrap_or_else(|| "unknown".to_string());
    let native_session_id = param_string(params, "nativeSessionId", false)?;
    let now = now_ms();
    let exists: Option<String> = state
        .runtime
        .query_row(
            "SELECT turn_id FROM runtime_ingest_events WHERE event_id=?1",
            params![&event_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if exists.is_some() {
        return Ok(
            json!({"captured": false, "duplicate": true, "turnId": turn_id, "status": "partial"}),
        );
    }
    state.runtime.execute("INSERT OR IGNORE INTO logical_sessions (id,runtime,status,created_at,updated_at) VALUES (?1,?2,'idle',?3,?3)", params![&session_id,&runtime,now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state.runtime.execute("INSERT OR IGNORE INTO turns (id,session_id,status,started_at) VALUES (?1,?2,'running',?3)", params![&turn_id,&session_id,now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let effective_session_id: String = state
        .runtime
        .query_row(
            "SELECT session_id FROM turns WHERE id=?1",
            params![&turn_id],
            |row| row.get(0),
        )
        .unwrap_or(session_id.clone());
    state.runtime.execute("INSERT OR IGNORE INTO turn_origins (turn_id,source_type,source_id,runtime,native_session_id,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?6)", params![&turn_id,&source_type,&source_id,&runtime,native_session_id,now]).ok();
    state.runtime.execute("INSERT INTO runtime_ingest_events (event_id,session_id,turn_id,role,source_type,source_id,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)", params![&event_id,&effective_session_id,&turn_id,&role,&source_type,&source_id,now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let message_id = format!("ingest:{}", event_id);
    let mut writer =
        session::rollout::RolloutWriter::open(&state.rollout_root, &effective_session_id)
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    writer
        .append(&session::rollout::RolloutEvent::Message {
            id: message_id.clone(),
            turn_id: turn_id.clone(),
            seq,
            role: role.clone(),
            content_json: content_json.clone(),
            at: now,
        })
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // Same reason as `message.append`: the transcript store is what the count
    // and the chat panel read, so a capture that skips it is invisible to both.
    session::store::resolve_turn(&state.runtime, &effective_session_id, Some(&turn_id), now)
        .and_then(|resolved| {
            session::store::upsert_message(
                &state.runtime,
                &message_id,
                &effective_session_id,
                &resolved,
                &role,
                &content_json,
                now,
            )
        })
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // Count user/assistant messages for this turn by replaying the JSONL. The
    // file is small (per-session) so a full scan is acceptable here.
    let replay = session::rollout::replay(&session::rollout::rollout_path(
        &state.rollout_root,
        &effective_session_id,
    ))
    .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut users = 0i64;
    let mut assistants = 0i64;
    for m in &replay.messages {
        if m.turn_id.as_deref() != Some(turn_id.as_str()) {
            continue;
        }
        if m.role == "user" {
            users += 1;
        } else if m.role == "assistant" {
            assistants += 1;
        }
    }
    let status = if users > 0 && assistants > 0 {
        "completed"
    } else {
        "partial"
    };
    if status == "completed" {
        state
            .runtime
            .execute(
                "UPDATE turns SET status='completed',ended_at=?2 WHERE id=?1",
                params![&turn_id, now],
            )
            .ok();
        let _ = rebuild_history(state, &json!({"sessionId":effective_session_id}));
        let _ = state.runtime.execute("INSERT OR IGNORE INTO embedding_jobs (id,resource_kind,resource_id,content_hash,content,status,created_at,updated_at) SELECT 'history:'||id,'history',id,content_hash,content,'pending',?1,?1 FROM history_chunks WHERE turn_id=?2", params![now,&turn_id]);
    }
    Ok(json!({"captured": true, "duplicate": false, "turnId": turn_id, "status": status}))
}

fn append_message(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let id = param_string(params, "id", true)?.unwrap();
    let session_id = param_string(params, "sessionId", true)?.unwrap();
    let turn_id = param_string(params, "turnId", false)?;
    let role = param_string(params, "role", true)?.unwrap();
    let content_json = param_string(params, "contentJson", true)?.unwrap();
    /*
     * `seq` 缺省时**自己取下一个**。
     *
     * append 的语义就是"追加到末尾"，而唯一的调用方（团队频道把成员的发言镜像进
     * 群聊会话）并不知道这个会话里已经写到第几条；要求它先查再写，等于给一个
     * 内部序号加一层外部协议。显式给的 seq 仍然优先（导入/回放需要固定序号）。
     */
    let seq = match params.get("seq").and_then(Value::as_i64) {
        Some(seq) => seq,
        None => state
            .runtime
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM session_messages WHERE session_id = ?1",
                rusqlite::params![&session_id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?,
    };
    let now = now_ms();
    // The transcript store's `turns.session_id` is a foreign key, so the
    // session row has to exist before a turn can hang off it. The rollout
    // writer created a file for any id it was handed; SQLite will not, and the
    // error would surface as a bare constraint failure on `insert turn`.
    state
        .runtime
        .execute(
            "INSERT OR IGNORE INTO logical_sessions (id, runtime, status, created_at, updated_at)
             VALUES (?1, 'opencot', 'idle', ?2, ?2)",
            params![&session_id, now],
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut writer = session::rollout::RolloutWriter::open(&state.rollout_root, &session_id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    writer
        .append(&session::rollout::RolloutEvent::Message {
            id: id.clone(),
            turn_id: turn_id.clone().unwrap_or_default(),
            seq,
            role: role.clone(),
            content_json: content_json.clone(),
            at: now,
        })
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // …and into the transcript store, which is what `durable_message_count` and
    // the chat panel read. Writing only the JSONL is the bug that made every
    // session look empty to the composition freeze once the rollout files were
    // retired: the read side moved, the write side did not.
    let resolved_turn =
        session::store::resolve_turn(&state.runtime, &session_id, turn_id.as_deref(), now)
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    session::store::upsert_message(
        &state.runtime,
        &id,
        &session_id,
        &resolved_turn,
        &role,
        &content_json,
        now,
    )
    .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // The parts are written with the row, in the same call, because the panel
    // draws an assistant message from `parts` alone. A row without them is
    // durable and unreadable at once — every word present in SQLite, a blank
    // bubble on screen — which is how a delegated subagent's transcript came
    // back empty while the store held all of it.
    let parts = message_parts(params, &role, &content_json)?;
    if !parts.is_empty() {
        session::store::replace_parts(&state.runtime, &id, &parts)
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    }
    // A durable message is the freeze trigger: the composition this session was
    // created with becomes authoritative here and is never re-pinned. Sessions
    // that never had a usable pin stay `legacy` rather than gaining one.
    if let Ok(count) = session::composition::durable_message_count(state, &session_id) {
        let _ =
            session::composition::observe_durable_content(&state.runtime, &session_id, count, now);
    }
    Ok(json!({ "messageId": id, "seq": seq }))
}

/// The part list `session.get` will report for a message appended right now.
///
/// ## Why the write side owes this
///
/// A message has two views: the flat `text`, and the ordered `parts` that say
/// what the chat panel draws (thinking collapsed above the answer, then the
/// answer, then the tools it called). The agent-run path gets that shape for
/// free — `session/agent_capture.rs` folds `assistant.completed` into it. A
/// caller that appends directly has to say it, or the panel has nothing to draw.
///
/// ## Why text alone is enough sometimes
///
/// Only the assistant half of a turn is drawn from parts; a request bubble comes
/// from the flat `text`. So a caller that supplies nothing gets the one part its
/// text obviously is, and a user message (or an answer with no text) gets none —
/// deriving parts there would fill the panel with blank rows.
fn message_parts(
    params: &Value,
    role: &str,
    content_json: &str,
) -> Result<Vec<session::store::Part>, Value> {
    if let Some(entries) = params
        .get("parts")
        .and_then(Value::as_array)
        .filter(|entries| !entries.is_empty())
    {
        let mut parts = Vec::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            let kind = entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if kind.is_empty() {
                return Err(json!({
                    "code":-32602,
                    "message": format!("parts[{idx}].kind is required"),
                }));
            }
            // An unknown kind is kept verbatim: the panel already renders one as
            // a collapsible, and dropping it here would look like data loss to
            // whoever opens the session later.
            let data = entry.get("data").cloned().unwrap_or_else(|| json!({}));
            parts.push(session::store::Part {
                idx: idx as i64,
                kind: kind.to_owned(),
                data_json: data.to_string(),
            });
        }
        return Ok(parts);
    }
    if role != "assistant" {
        return Ok(Vec::new());
    }
    let text = serde_json::from_str::<Value>(content_json)
        .ok()
        .map(|content| match content.get("content") {
            Some(Value::String(text)) => text.clone(),
            _ => content
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .unwrap_or_default();
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![session::store::Part {
        idx: 0,
        kind: "markdownContent".to_owned(),
        data_json: json!({ "content": text }).to_string(),
    }])
}

fn finish_turn(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let turn_id = param_string(params, "turnId", true)?.unwrap();
    let status = param_string(params, "status", true)?.unwrap();
    let input_tokens = params
        .get("inputTokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output_tokens = params
        .get("outputTokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let error_code = params.get("errorCode").and_then(Value::as_str);
    let memory_usage_json = params.get("memoryUsageJson").and_then(Value::as_str);
    let now = now_ms();
    let session_id: String = state
        .runtime
        .query_row(
            "SELECT session_id FROM turns WHERE id = ?1",
            params![turn_id],
            |row| row.get(0),
        )
        .map_err(|e| json!({"code":-32004,"message":e.to_string()}))?;
    state.runtime.execute("UPDATE turns SET status=?2, input_tokens=?3, output_tokens=?4, error_code=?5, memory_usage_json=?6, ended_at=?7 WHERE id=?1", params![turn_id, status, input_tokens, output_tokens, error_code, memory_usage_json, now])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let session_changes = state
        .runtime
        .execute(
            "UPDATE logical_sessions SET status='idle', updated_at=?2 WHERE id=?1",
            params![session_id, now],
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if let Ok(mut writer) = session::rollout::RolloutWriter::open(&state.rollout_root, &session_id)
    {
        let _ = // memory_usage_json was previously dual-written here. The SQLite
            // turns.memory_usage_json column is the source of truth (read by
            // session.info), so we no longer serialize it into the JSONL.
            writer.append(&session::rollout::RolloutEvent::TurnEnd {
                turn_id: turn_id.clone(),
                status: status.clone(),
                input_tokens,
                output_tokens,
                memory_usage_json: None,
                at: now,
            });
    }
    Ok(json!({ "turnId": turn_id, "status": status, "sessionChanges": session_changes }))
}

fn task_record(state: &mut HostState, task_id: &str) -> Result<Value, Value> {
    state.runtime.query_row(
        "SELECT id, parent_session_id, child_session_id, parent_turn_id, mode, agent_name, prompt, context_mode, status, cancel_requested, attempt, lease_until, result_json, error_code, error_message, created_at, started_at, completed_at, updated_at FROM tasks WHERE id=?1",
        params![task_id],
        |row| Ok(json!({
            "id": row.get::<_, String>(0)?,
            "parentSessionId": row.get::<_, String>(1)?,
            "childSessionId": row.get::<_, String>(2)?,
            "parentTurnId": row.get::<_, Option<String>>(3)?,
            "mode": row.get::<_, String>(4)?,
            "agentName": row.get::<_, String>(5)?,
            "prompt": row.get::<_, String>(6)?,
            "contextMode": row.get::<_, String>(7)?,
            "status": row.get::<_, String>(8)?,
            "cancelRequested": row.get::<_, i64>(9)? != 0,
            "attempt": row.get::<_, i64>(10)?,
            "leaseUntil": row.get::<_, Option<i64>>(11)?,
            "resultJson": row.get::<_, Option<String>>(12)?,
            "errorCode": row.get::<_, Option<String>>(13)?,
            "errorMessage": row.get::<_, Option<String>>(14)?,
            "createdAt": row.get::<_, i64>(15)?,
            "startedAt": row.get::<_, Option<i64>>(16)?,
            "completedAt": row.get::<_, Option<i64>>(17)?,
            "updatedAt": row.get::<_, i64>(18)?
        })),
    ).map_err(|e| json!({"code": if matches!(e, rusqlite::Error::QueryReturnedNoRows) {-32007} else {-32001}, "message": e.to_string()}))
}

fn create_task(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let parent_session_id = param_string(params, "parentSessionId", true)?.unwrap();
    let agent_name = param_string(params, "agentName", true)?.unwrap();
    let prompt = param_string(params, "prompt", true)?.unwrap();
    let mode = param_string(params, "mode", false)?.unwrap_or_else(|| "run".to_string());
    let context_mode =
        param_string(params, "contextMode", false)?.unwrap_or_else(|| "fresh".to_string());
    if mode != "run" && mode != "spawn" {
        return Err(json!({"code":-32602,"message":"mode must be run or spawn"}));
    }
    if context_mode != "fresh" && context_mode != "parent" {
        return Err(json!({"code":-32602,"message":"contextMode must be fresh or parent"}));
    }
    if prompt.chars().count() > 64_000 {
        return Err(json!({"code":-32602,"message":"prompt exceeds 64000 characters"}));
    }
    let task_id =
        param_string(params, "taskId", false)?.unwrap_or_else(|| format!("task-{}", now_ms()));
    if state
        .runtime
        .query_row(
            "SELECT count(*) FROM tasks WHERE id=?1",
            params![&task_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
        > 0
    {
        return Ok(json!({"task": task_record(state, &task_id)?}));
    }
    let parent_exists: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM logical_sessions WHERE id=?1",
            params![&parent_session_id],
            |row| row.get(0),
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if parent_exists == 0 {
        return Err(json!({"code":-32004,"message":"parent session not found"}));
    }
    let child_session_id = format!("{}:subagent:{}", parent_session_id, task_id);
    let now = now_ms();
    let tx = state
        .runtime
        .transaction()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // `workspace_id` comes across with the rest of the parent's identity, and it
    // is not cosmetic: `session.list` is scoped by it, so a child that does not
    // carry the workspace of the conversation that spawned it never appears in
    // the rail. The delegation runs, its transcript lands, and there is no row to
    // click — the failure is a silently missing session, not an error.
    tx.execute(
        "INSERT INTO logical_sessions (id, workspace_id, runtime, project_path, title, status, parent_session_id, kind, owner_task_id, created_at, updated_at) SELECT ?1, workspace_id, runtime, project_path, ?2, 'idle', id, 'subagent', ?3, ?4, ?4 FROM logical_sessions WHERE id=?5",
        params![&child_session_id, format!("subagent:{agent_name}"), &task_id, now, &parent_session_id],
    ).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let parent_turn_id = param_string(params, "parentTurnId", false)?;
    tx.execute(
        "INSERT INTO tasks (id, parent_session_id, child_session_id, parent_turn_id, mode, agent_name, prompt, context_mode, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'planned', ?9, ?9)",
        params![&task_id, &parent_session_id, &child_session_id, parent_turn_id, &mode, &agent_name, &prompt, &context_mode, now],
    ).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    tx.commit()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(
        json!({"task": task_record(state, &task_id)?, "session": {"id": child_session_id, "parentSessionId": parent_session_id, "kind": "subagent"}}),
    )
}

fn get_task(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    Ok(json!({"task": task_record(state, &task_id)?}))
}

fn start_task(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    let lease_ms = params
        .get("leaseMs")
        .and_then(Value::as_i64)
        .unwrap_or(60_000)
        .clamp(1_000, 3_600_000);
    let now = now_ms();
    let lease_until = now.saturating_add(lease_ms);
    let changed = state.runtime.execute(
        "UPDATE tasks SET status='running', attempt=attempt+1, cancel_requested=0, lease_until=?2, started_at=COALESCE(started_at, ?3), updated_at=?3 WHERE id=?1 AND (status='planned' OR (status='running' AND COALESCE(lease_until,0)<=?3))",
        params![&task_id, lease_until, now],
    ).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if changed == 0 {
        let task = task_record(state, &task_id)?;
        if task["status"] == "running" {
            return Err(json!({"code":-32009,"message":"task has a live lease"}));
        }
        return Err(
            json!({"code":-32008,"message":format!("task cannot start from status {}", task["status"])}),
        );
    }
    Ok(json!({"task": task_record(state, &task_id)?}))
}

fn list_tasks(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let parent = param_string(params, "parentSessionId", false)?;
    let status = param_string(params, "status", false)?;
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(50)
        .clamp(1, 200);
    let mut sql = "SELECT id, parent_session_id, child_session_id, parent_turn_id, mode, agent_name, prompt, context_mode, status, cancel_requested, attempt, lease_until, result_json, error_code, error_message, created_at, started_at, completed_at, updated_at FROM tasks WHERE 1=1".to_string();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(value) = parent {
        sql.push_str(" AND parent_session_id=?");
        values.push(rusqlite::types::Value::Text(value));
    }
    if let Some(value) = status {
        sql.push_str(" AND status=?");
        values.push(rusqlite::types::Value::Text(value));
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");
    values.push(rusqlite::types::Value::Integer(limit));
    let mut stmt = state
        .runtime
        .prepare(&sql)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| Ok(json!({
        "id": row.get::<_, String>(0)?, "parentSessionId": row.get::<_, String>(1)?, "childSessionId": row.get::<_, String>(2)?,
        "parentTurnId": row.get::<_, Option<String>>(3)?, "mode": row.get::<_, String>(4)?, "agentName": row.get::<_, String>(5)?,
        "prompt": row.get::<_, String>(6)?, "contextMode": row.get::<_, String>(7)?, "status": row.get::<_, String>(8)?,
        "cancelRequested": row.get::<_, i64>(9)? != 0, "attempt": row.get::<_, i64>(10)?, "leaseUntil": row.get::<_, Option<i64>>(11)?,
        "resultJson": row.get::<_, Option<String>>(12)?, "errorCode": row.get::<_, Option<String>>(13)?, "errorMessage": row.get::<_, Option<String>>(14)?,
        "createdAt": row.get::<_, i64>(15)?, "startedAt": row.get::<_, Option<i64>>(16)?, "completedAt": row.get::<_, Option<i64>>(17)?, "updatedAt": row.get::<_, i64>(18)?
    }))).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let tasks: Vec<Value> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"tasks": tasks}))
}

fn send_task_input(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    let prompt = param_string(params, "prompt", true)?.unwrap();
    if prompt.chars().count() > 64_000 {
        return Err(json!({"code":-32602,"message":"prompt exceeds 64000 characters"}));
    }
    let task = task_record(state, &task_id)?;
    if matches!(task["status"].as_str(), Some("done" | "failed" | "aborted")) {
        return Err(json!({"code":-32008,"message":"task is terminal"}));
    }
    let input_id =
        param_string(params, "inputId", false)?.unwrap_or_else(|| format!("input-{}", now_ms()));
    let created_at = now_ms();
    state.runtime.execute("INSERT OR IGNORE INTO task_inputs (id, task_id, prompt, status, created_at) VALUES (?1, ?2, ?3, 'queued', ?4)", params![&input_id, &task_id, &prompt, created_at])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(
        json!({"task": task, "input": {"id": input_id, "taskId": task_id, "prompt": prompt, "status": "queued", "createdAt": created_at}}),
    )
}

fn consume_task_input(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    let input_id = param_string(params, "inputId", true)?.unwrap();
    let input = state.runtime.query_row("SELECT id, task_id, prompt, status, created_at, consumed_at FROM task_inputs WHERE id=?1 AND task_id=?2", params![&input_id, &task_id], |row| Ok(json!({
        "id": row.get::<_, String>(0)?, "taskId": row.get::<_, String>(1)?, "prompt": row.get::<_, String>(2)?,
        "status": row.get::<_, String>(3)?, "createdAt": row.get::<_, i64>(4)?, "consumedAt": row.get::<_, Option<i64>>(5)?
    }))).map_err(|e| json!({"code": if matches!(e, rusqlite::Error::QueryReturnedNoRows) {-32007} else {-32001}, "message": e.to_string()}))?;
    if input["status"] == "consumed" {
        return Ok(json!({"input": input, "duplicate": true}));
    }
    let now = now_ms();
    state.runtime.execute("UPDATE task_inputs SET status='consumed', consumed_at=?3 WHERE id=?1 AND task_id=?2 AND status='queued'", params![&input_id, &task_id, now])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut consumed = input;
    consumed["status"] = json!("consumed");
    consumed["consumedAt"] = json!(now);
    Ok(json!({"input": consumed, "duplicate": false}))
}

fn list_task_inputs(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(20)
        .clamp(1, 100);
    let mut stmt = state.runtime.prepare("SELECT id, task_id, prompt, status, created_at, consumed_at FROM task_inputs WHERE task_id=?1 AND status='queued' ORDER BY created_at ASC LIMIT ?2")
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt.query_map(params![&task_id, limit], |row| Ok(json!({
        "id": row.get::<_, String>(0)?, "taskId": row.get::<_, String>(1)?, "prompt": row.get::<_, String>(2)?,
        "status": row.get::<_, String>(3)?, "createdAt": row.get::<_, i64>(4)?, "consumedAt": row.get::<_, Option<i64>>(5)?
    }))).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let inputs: Vec<Value> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"inputs": inputs}))
}

fn stop_task(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    let task = task_record(state, &task_id)?;
    if matches!(task["status"].as_str(), Some("done" | "failed" | "aborted")) {
        return Ok(json!({"task": task, "duplicate": true}));
    }
    if task["status"] == "planned" {
        state.runtime.execute("UPDATE tasks SET status='aborted', cancel_requested=1, completed_at=?2, updated_at=?2 WHERE id=?1", params![&task_id, now_ms()])
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    } else {
        state
            .runtime
            .execute(
                "UPDATE tasks SET cancel_requested=1, updated_at=?2 WHERE id=?1",
                params![&task_id, now_ms()],
            )
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    }
    Ok(json!({"task": task_record(state, &task_id)?}))
}

fn complete_task(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    let status = param_string(params, "status", true)?.unwrap();
    if !matches!(status.as_str(), "done" | "failed" | "aborted") {
        return Err(json!({"code":-32602,"message":"status must be done, failed, or aborted"}));
    }
    let task = task_record(state, &task_id)?;
    if task["status"].as_str() == Some(status.as_str()) {
        return Ok(json!({"task": task, "duplicate": true}));
    }
    if task["status"] != "running" {
        return Err(json!({"code":-32008,"message":"task is not running"}));
    }
    let result = params.get("result").cloned().unwrap_or(Value::Null);
    let result_json = serde_json::to_string(&result)
        .map_err(|e| json!({"code":-32602,"message":e.to_string()}))?;
    if result_json.len() > 128_000 {
        return Err(json!({"code":-32602,"message":"result exceeds 128000 bytes"}));
    }
    let error_code = params.get("errorCode").and_then(Value::as_str);
    let error_message = params.get("errorMessage").and_then(Value::as_str);
    let now = now_ms();
    state.runtime.execute("UPDATE tasks SET status=?2, result_json=?3, error_code=?4, error_message=?5, lease_until=NULL, completed_at=?6, updated_at=?6 WHERE id=?1 AND status='running'", params![&task_id, &status, &result_json, error_code, error_message, now])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state.runtime.execute("UPDATE logical_sessions SET status='idle', updated_at=?2 WHERE id=(SELECT child_session_id FROM tasks WHERE id=?1)", params![&task_id, now])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"task": task_record(state, &task_id)?}))
}

fn append_task_event(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let task_id = param_string(params, "taskId", true)?.unwrap();
    let session_id = param_string(params, "sessionId", true)?.unwrap();
    let event_type = param_string(params, "eventType", true)?.unwrap();
    let seq = params
        .get("seq")
        .and_then(Value::as_i64)
        .ok_or_else(|| json!({"code":-32602,"message":"seq must be an integer"}))?;
    if seq < 1 {
        return Err(json!({"code":-32602,"message":"seq must be positive"}));
    }
    let payload = params.get("payload").cloned().unwrap_or_else(|| json!({}));
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| json!({"code":-32602,"message":e.to_string()}))?;
    if payload_json.len() > 64_000 {
        return Err(json!({"code":-32602,"message":"event payload exceeds 64000 bytes"}));
    }
    let exists: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM tasks WHERE id=?1 AND child_session_id=?2",
            params![&task_id, &session_id],
            |row| row.get(0),
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    if exists == 0 {
        return Err(json!({"code":-32007,"message":"task/session not found"}));
    }
    let changed = state.runtime.execute("INSERT OR IGNORE INTO task_events (task_id, session_id, event_type, payload_json, seq, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![&task_id, &session_id, &event_type, &payload_json, seq, now_ms()])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"accepted": true, "duplicate": changed == 0, "taskId": task_id, "seq": seq}))
}

fn looks_sensitive(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    lower.contains("-----begin ") && lower.contains("private key-----")
        || lower.contains("api_key=")
        || lower.contains("api-key=")
        || lower.contains("access_token=")
        || lower.contains("bearer ")
        || lower.contains("password=")
        || lower.contains("client_secret=")
}

fn memory_id(content: &str, namespace: &str, scope_type: &str, scope_id: Option<&str>) -> String {
    let input = format!(
        "{namespace}\n{scope_type}\n{}\n{content}",
        scope_id.unwrap_or_default()
    );
    let digest = hex::encode(Sha256::digest(input.as_bytes()));
    format!("mem_{}", &digest[..24])
}

fn record_memory_candidates(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let candidates = params
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or_else(|| json!({"code":-32602,"message":"candidates must be an array"}))?;
    let source_session = params.get("sessionId").and_then(Value::as_str);
    let source_turn = params.get("turnId").and_then(Value::as_str);
    let tx = state
        .memory
        .transaction()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut inserted = 0i64;
    let mut items = Vec::new();
    for candidate in candidates {
        let content = candidate
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| json!({"code":-32602,"message":"memory content is required"}))?;
        if content.chars().count() > crate::memory::validation::MAX_MEMORY_CONTENT_CHARS {
            return Err(json!({"code":-32602,"message":"memory content exceeds 64000 characters"}));
        }
        if looks_sensitive(content) {
            return Err(
                json!({"code":-32003,"message":"memory content contains sensitive material"}),
            );
        }
        let namespace = candidate
            .get("namespace")
            .and_then(Value::as_str)
            .unwrap_or("default");
        let scope_type = candidate
            .get("scopeType")
            .and_then(Value::as_str)
            .unwrap_or("global");
        let scope_id = candidate.get("scopeId").and_then(Value::as_str);
        let memory_type = candidate
            .get("memoryType")
            .and_then(Value::as_str)
            .unwrap_or("fact");
        let canonical_key = candidate.get("canonicalKey").and_then(Value::as_str);
        let confidence = candidate
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.5);
        let importance = candidate
            .get("importance")
            .and_then(Value::as_i64)
            .unwrap_or(3);
        let hash = hex::encode(Sha256::digest(content.as_bytes()));
        let id = memory_id(content, namespace, scope_type, scope_id);
        let changed = tx.execute("INSERT OR IGNORE INTO memory_items (id, namespace, scope_type, scope_id, memory_type, canonical_key, content, normalized_content, confidence, importance, status, sensitivity, content_hash, source_session_id, source_turn_id, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?8,?9,'active','normal',?10,?11,?12,?13,?13)", params![id, namespace, scope_type, scope_id, memory_type, canonical_key, content, confidence, importance, hash, source_session, source_turn, now_ms()]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        if changed == 1 {
            tx.execute(
                "INSERT INTO memory_items_fts (memory_id, namespace, content) VALUES (?1,?2,?3)",
                params![id, namespace, content],
            )
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
            inserted += 1;
            items.push(json!({"id": id, "content": content, "contentHash": hash, "namespace": namespace, "scopeType": scope_type, "scopeId": scope_id}));
        }
    }
    tx.commit()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(
        json!({"inserted": inserted, "deduplicated": candidates.len() as i64 - inserted, "items": items}),
    )
}

fn history_chunk_record(state: &mut HostState, chunk_id: &str) -> Result<Value, Value> {
    state.runtime.query_row(
        "SELECT id, session_id, turn_id, user_text, assistant_summary, content, content_hash, scope_type, scope_id, importance, status, created_at, updated_at FROM history_chunks WHERE id=?1",
        params![chunk_id],
        |row| Ok(json!({
            "id": row.get::<_, String>(0)?, "sessionId": row.get::<_, String>(1)?, "turnId": row.get::<_, Option<String>>(2)?,
            "userText": row.get::<_, String>(3)?, "assistantSummary": row.get::<_, String>(4)?, "content": row.get::<_, String>(5)?,
            "contentHash": row.get::<_, String>(6)?, "scopeType": row.get::<_, Option<String>>(7)?, "scopeId": row.get::<_, Option<String>>(8)?,
            "importance": row.get::<_, i64>(9)?, "status": row.get::<_, String>(10)?, "createdAt": row.get::<_, i64>(11)?, "updatedAt": row.get::<_, i64>(12)?
        })),
    ).map_err(|e| json!({"code": if matches!(e, rusqlite::Error::QueryReturnedNoRows) {-32007} else {-32001}, "message": e.to_string()}))
}

fn index_history(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let session_id = param_string(params, "sessionId", true)?.unwrap();
    let user_text = param_string(params, "userText", false)?.unwrap_or_default();
    let assistant_summary = param_string(params, "assistantSummary", false)?.unwrap_or_default();
    let content = param_string(params, "content", true)?.unwrap();
    if content.chars().count() > 64_000 {
        return Err(json!({"code":-32602,"message":"history content exceeds 64000 characters"}));
    }
    let turn_id = param_string(params, "turnId", false)?;
    let chunk_id = param_string(params, "chunkId", false)?.unwrap_or_else(|| {
        format!(
            "history_{}",
            &hex::encode(Sha256::digest(content.as_bytes()))[..24]
        )
    });
    let content_hash = hex::encode(Sha256::digest(content.as_bytes()));
    let scope_type = param_string(params, "scopeType", false)?;
    let scope_id = param_string(params, "scopeId", false)?;
    let importance = params
        .get("importance")
        .and_then(Value::as_i64)
        .unwrap_or(3)
        .clamp(1, 5);
    let now = now_ms();
    state.runtime.execute("INSERT INTO history_chunks (id, session_id, turn_id, user_text, assistant_summary, content, content_hash, scope_type, scope_id, importance, status, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'active',?11,?11) ON CONFLICT(id) DO UPDATE SET user_text=excluded.user_text, assistant_summary=excluded.assistant_summary, content=excluded.content, content_hash=excluded.content_hash, scope_type=excluded.scope_type, scope_id=excluded.scope_id, importance=excluded.importance, status='active', updated_at=excluded.updated_at", params![&chunk_id, &session_id, turn_id, &user_text, &assistant_summary, &content, &content_hash, scope_type, scope_id, importance, now])
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state
        .runtime
        .execute(
            "DELETE FROM history_chunks_fts WHERE chunk_id=?1",
            params![&chunk_id],
        )
        .ok();
    state
        .runtime
        .execute(
            "INSERT INTO history_chunks_fts (chunk_id, session_id, content) VALUES (?1,?2,?3)",
            params![&chunk_id, &session_id, &content],
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"chunk": history_chunk_record(state, &chunk_id)?}))
}

fn message_text(value: &Value) -> String {
    match value.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn rebuild_history(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let session_filter = param_string(params, "sessionId", false)?;
    // Pull every session's rollout JSONL (optionally filtered), then join the
    // replayed messages with the SQL turns table for `status='completed'`.
    let session_ids: Vec<String> = if let Some(filter) = session_filter.as_deref() {
        vec![filter.to_string()]
    } else {
        let mut stmt = state
            .runtime
            .prepare("SELECT id FROM logical_sessions")
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        let ids: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        ids
    };
    let mut rows: Vec<(String, String, Option<String>, String, String)> = Vec::new();
    for sid in &session_ids {
        let replay_path = session::rollout::rollout_path(&state.rollout_root, sid);
        let replay = match session::rollout::replay(&replay_path) {
            Ok(r) => r,
            Err(_) => continue,
        };
        // project_path is nullable in the schema; FromSql errors on NULL
        // (when inferred as String) are absorbed by unwrap_or(None).
        let project_path: Option<String> = state
            .runtime
            .query_row(
                "SELECT project_path FROM logical_sessions WHERE id=?1",
                params![sid],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap_or(None);
        for m in &replay.messages {
            let turn_id = match m.turn_id.as_deref() {
                Some(t) => t,
                None => continue,
            };
            rows.push((
                turn_id.to_string(),
                sid.clone(),
                project_path.clone(),
                m.role.clone(),
                m.content_json.clone(),
            ));
        }
    }
    // Keep only turns whose SQL status is 'completed', then sort like the old
    // JOIN did: by turn started_at then message seq.
    let mut turn_order: std::collections::BTreeMap<(i64, String), i64> =
        std::collections::BTreeMap::new();
    let mut started_by_turn: std::collections::HashMap<String, i64> =
        std::collections::HashMap::new();
    {
        let mut stmt = state
            .runtime
            .prepare("SELECT id, session_id, started_at, status FROM turns")
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        let tuples: Vec<(String, String, i64, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        for (turn_id, _sid, started_at, status) in tuples {
            if status != "completed" {
                continue;
            }
            started_by_turn.insert(turn_id.clone(), started_at);
            turn_order.insert((started_at, turn_id.clone()), 0);
        }
    }
    rows.retain(|r| started_by_turn.contains_key(&r.0));
    rows.sort_by(|a, b| {
        let ka = (started_by_turn.get(&a.0).copied().unwrap_or(0), a.0.clone());
        let kb = (started_by_turn.get(&b.0).copied().unwrap_or(0), b.0.clone());
        ka.cmp(&kb)
    });
    let mut grouped: BTreeMap<String, (String, Option<String>, String, String)> = BTreeMap::new();
    for (turn_id, session_id, project_path, role, content_json) in rows {
        let parsed = serde_json::from_str::<Value>(&content_json)
            .unwrap_or_else(|_| json!({"content":content_json}));
        let text = message_text(&parsed);
        if text.is_empty() {
            continue;
        }
        let entry = grouped.entry(turn_id.clone()).or_insert((
            session_id,
            project_path,
            String::new(),
            String::new(),
        ));
        if role == "user" && entry.2.is_empty() {
            entry.2 = text;
        } else if role == "assistant" {
            if !entry.3.is_empty() {
                entry.3.push('\n');
            }
            entry.3.push_str(&text);
        }
    }
    let mut indexed = 0i64;
    for (turn_id, (session_id, project_path, user_text, assistant_summary)) in grouped {
        let content = [user_text.clone(), assistant_summary.clone()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if content.is_empty() {
            continue;
        }
        let result = index_history(
            state,
            &json!({"chunkId":format!("history:{}:{}", session_id, turn_id), "sessionId":session_id, "turnId":turn_id, "userText":user_text, "assistantSummary":assistant_summary, "content":content, "scopeType":if project_path.is_some(){"project"}else{"global"}, "scopeId":project_path}),
        )?;
        if result.get("chunk").is_some() {
            indexed += 1;
        }
    }
    Ok(json!({"indexed": indexed}))
}

fn search_history(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let query = param_string(params, "query", true)?.unwrap();
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(5)
        .clamp(1, 100);
    let scope_type = params.get("scopeType").and_then(Value::as_str);
    let scope_id = params.get("scopeId").and_then(Value::as_str);
    let sql = "SELECT h.id, h.session_id, h.turn_id, h.user_text, h.assistant_summary, h.content, h.content_hash, h.scope_type, h.scope_id, h.importance, h.created_at, h.updated_at, bm25(history_chunks_fts), COALESCE(r.temperature, 'unseen') FROM history_chunks_fts f JOIN history_chunks h ON h.id=f.chunk_id LEFT JOIN retrieval_stats r ON r.resource_kind='history' AND r.resource_id=h.id WHERE f.history_chunks_fts MATCH ?1 AND h.status='active' ORDER BY bm25(history_chunks_fts) ASC, h.importance ASC, h.created_at DESC LIMIT ?2";
    let mut stmt = state
        .runtime
        .prepare(sql)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt.query_map(params![&query, limit], |row| {
        Ok((json!({
            "id": row.get::<_, String>(0)?, "sessionId": row.get::<_, String>(1)?, "turnId": row.get::<_, Option<String>>(2)?,
            "userText": row.get::<_, String>(3)?, "assistantSummary": row.get::<_, String>(4)?, "content": row.get::<_, String>(5)?,
            "contentHash": row.get::<_, String>(6)?, "scopeType": row.get::<_, Option<String>>(7)?, "scopeId": row.get::<_, Option<String>>(8)?,
            "importance": row.get::<_, i64>(9)?, "createdAt": row.get::<_, i64>(10)?, "updatedAt": row.get::<_, i64>(11)?
        }), row.get::<_, f64>(12)?, row.get::<_, String>(13)?))
    }).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mut items = Vec::new();
    for row in rows {
        let (mut item, rank, temperature) =
            row.map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        if scope_type.is_some_and(|scope| item["scopeType"] != scope)
            || scope_id.is_some_and(|scope| item["scopeId"] != scope)
        {
            continue;
        }
        item["keywordScore"] = json!(-rank);
        item["temperature"] = json!(temperature);
        items.push(item);
    }
    Ok(
        json!({"items": items, "retrieval": {"mode":"fts","ftsEnabled":true,"ftsMatched":!items.is_empty(),"vectorEnabled":false,"vectorMatched":false}}),
    )
}

fn upsert_history_embedding(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let chunk_id = param_string(params, "chunkId", true)?.unwrap();
    let model = param_string(params, "model", true)?.unwrap();
    let content_hash = param_string(params, "contentHash", true)?.unwrap();
    let vector = embedding_array(params)?;
    state
        .embedding_store
        .upsert(
            embedding::ResourceKind::History,
            &chunk_id,
            &model,
            &content_hash,
            &vector,
        )
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("not found") {
                json!({"code":-32007,"message":"history chunk not found"})
            } else {
                json!({"code":-32001,"message":msg})
            }
        })?;
    Ok(json!({"chunkId":chunk_id,"model":model,"dimensions":vector.len()}))
}

fn search_history_embedding(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let query = embedding_array(params)?;
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(5)
        .clamp(1, 100) as usize;
    let scope_type = params.get("scopeType").and_then(Value::as_str);
    let scope_id = params.get("scopeId").and_then(Value::as_str);
    let scope = match (scope_type, scope_id) {
        (Some(st), Some(sid)) => Some((st, sid)),
        _ => None,
    };
    let hits = state
        .embedding_store
        .search(embedding::ResourceKind::History, &query, limit, scope)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let vector_matched = !hits.is_empty();
    let items: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            let mut item = h.metadata;
            item["semanticScore"] = json!(h.score);
            item
        })
        .collect();
    Ok(json!({
        "items": items,
        "retrieval": {
            "mode": "vector",
            "ftsEnabled": true,
            "ftsMatched": false,
            "vectorEnabled": true,
            "vectorMatched": vector_matched,
        }
    }))
}

fn observe_retrieval(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let candidates = params
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let selected: Vec<String> = params
        .get("selected")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let explicit = params
        .get("explicit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let now = now_ms();
    let tx = state
        .runtime
        .transaction()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    for candidate in candidates {
        let kind = candidate
            .get("resourceKind")
            .and_then(Value::as_str)
            .unwrap_or("history");
        let id = candidate
            .get("resourceId")
            .and_then(Value::as_str)
            .ok_or_else(|| json!({"code":-32602,"message":"resourceId is required"}))?;
        let score = candidate
            .get("score")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let is_selected = selected.iter().any(|value| value == id);
        // Temperature transitions (post-update values):
        //   hot:    selected >= 3 times lifetime, OR selected >= 2 AND prior candidate_count >= 3
        //   cold:   candidate_count >= 5 AND never selected
        //   warm:   everything else (including single selection; was wrongly hot)
        // The CASE order matters: cold must precede hot so the unselected-but-
        // frequently-cited case is not mis-classified.
        tx.execute(
            "INSERT INTO retrieval_stats                (resource_kind, resource_id, candidate_count, selected_count,                 explicit_count, score_sum, last_candidate_at, last_selected_at,                 temperature, updated_at)              VALUES (?1,?2,1,?3,?4,?5,?6,?7,?8,?6)              ON CONFLICT(resource_kind, resource_id) DO UPDATE SET                candidate_count = candidate_count + 1,                selected_count  = selected_count + excluded.selected_count,                explicit_count  = explicit_count + excluded.explicit_count,                score_sum       = score_sum + excluded.score_sum,                last_candidate_at = excluded.last_candidate_at,                last_selected_at  = CASE WHEN excluded.last_selected_at IS NOT NULL                                         THEN excluded.last_selected_at                                         ELSE last_selected_at END,                temperature = CASE                  WHEN (selected_count + excluded.selected_count) = 0                       AND (candidate_count + 1) >= 3 THEN 'cold'                  WHEN (selected_count + excluded.selected_count) >= 2 THEN 'hot'                  WHEN (selected_count + excluded.selected_count) >= 1 THEN 'warm'                  WHEN (candidate_count + 1) >= 3 THEN 'warm'                  ELSE 'warm'                END,                updated_at = excluded.updated_at",
            params![kind, id,
                    if is_selected {1} else {0},
                    if explicit && is_selected {1} else {0},
                    score, now,
                    if is_selected {Some(now)} else {None::<i64>},
                    "warm"],
        ).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    }
    tx.commit()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"accepted":true,"candidates":selected.len()}))
}

fn memory_stats(state: &mut HostState, _params: &Value) -> Result<Value, Value> {
    let total: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM memory_items WHERE status='active'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let mut temperature = serde_json::Map::new();
    // Cross-DB: count retrieval_stats rows whose resource_id is an active
    // memory item. With runtime and memory on independent connections, the
    // JOIN becomes two queries: gather active memory ids from the memory
    // connection, then count matching retrieval_stats rows on the runtime
    // connection.
    let active_memory_ids: Vec<String> = {
        let mut stmt = state
            .memory
            .prepare("SELECT id FROM memory_items WHERE status='active'")
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        rows
    };
    for label in ["unseen", "warm", "hot", "cold"] {
        let count: i64 = if active_memory_ids.is_empty() {
            0
        } else {
            let placeholders = std::iter::repeat_n("?", active_memory_ids.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT count(*) FROM retrieval_stats WHERE resource_kind='memory' AND temperature=?1 AND resource_id IN ({})",
                placeholders
            );
            let mut params_vec: Vec<&dyn rusqlite::ToSql> = vec![&label];
            for id in &active_memory_ids {
                params_vec.push(id);
            }
            state
                .runtime
                .query_row(&sql, &params_vec[..], |row| row.get(0))
                .unwrap_or(0)
        };
        temperature.insert(label.to_string(), json!(count));
    }
    let cold = temperature.get("cold").and_then(Value::as_i64).unwrap_or(0);
    let pending: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM embedding_jobs WHERE status IN ('pending','running')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    Ok(json!({"total":total,"cold":cold,"temperature":temperature,"pendingEmbeddingJobs":pending}))
}

fn history_stats(state: &mut HostState, _params: &Value) -> Result<Value, Value> {
    let total: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM history_chunks WHERE status='active'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let mut temperature = serde_json::Map::new();
    for label in ["unseen", "warm", "hot", "cold"] {
        let count: i64 = state.runtime.query_row("SELECT count(*) FROM retrieval_stats WHERE resource_kind='history' AND temperature=?1", params![label], |row| row.get(0)).unwrap_or(0);
        temperature.insert(label.to_string(), json!(count));
    }
    let pending: i64 = state.runtime.query_row("SELECT count(*) FROM embedding_jobs WHERE resource_kind='history' AND status IN ('pending','running')", [], |row| row.get(0)).unwrap_or(0);
    Ok(json!({"total":total,"temperature":temperature,"pendingEmbeddingJobs":pending}))
}

fn retrieval_stats_summary(state: &mut HostState, _params: &Value) -> Result<Value, Value> {
    let mut out = serde_json::Map::new();
    for kind in ["memory", "history"] {
        let mut temperature = serde_json::Map::new();
        for label in ["unseen", "warm", "hot", "cold"] {
            let count: i64 = state.runtime.query_row("SELECT count(*) FROM retrieval_stats WHERE resource_kind=?1 AND temperature=?2", params![kind, label], |row| row.get(0)).unwrap_or(0);
            temperature.insert(label.to_string(), json!(count));
        }
        out.insert(kind.to_string(), json!({"temperature":temperature}));
    }
    let pending: i64 = state
        .runtime
        .query_row(
            "SELECT count(*) FROM embedding_jobs WHERE status IN ('pending','running')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    Ok(json!({"resources":out,"pendingEmbeddingJobs":pending}))
}

fn embedding_job_record(state: &mut HostState, job_id: &str) -> Result<Value, Value> {
    state.runtime.query_row("SELECT id, resource_kind, resource_id, content_hash, content, status, attempt, lease_until, error_code, error_message, created_at, started_at, completed_at, updated_at FROM embedding_jobs WHERE id=?1", params![job_id], |row| Ok(json!({
        "id": row.get::<_, String>(0)?, "resourceKind": row.get::<_, String>(1)?, "resourceId": row.get::<_, String>(2)?, "contentHash": row.get::<_, String>(3)?, "content": row.get::<_, String>(4)?, "status": row.get::<_, String>(5)?, "attempt": row.get::<_, i64>(6)?, "leaseUntil": row.get::<_, Option<i64>>(7)?, "errorCode": row.get::<_, Option<String>>(8)?, "errorMessage": row.get::<_, Option<String>>(9)?, "createdAt": row.get::<_, i64>(10)?, "startedAt": row.get::<_, Option<i64>>(11)?, "completedAt": row.get::<_, Option<i64>>(12)?, "updatedAt": row.get::<_, i64>(13)?
    }))).map_err(|e| json!({"code":if matches!(e, rusqlite::Error::QueryReturnedNoRows){-32007}else{-32001},"message":e.to_string()}))
}

fn enqueue_embedding_job(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let resource_kind = param_string(params, "resourceKind", true)?.unwrap();
    let resource_id = param_string(params, "resourceId", true)?.unwrap();
    let content_hash = param_string(params, "contentHash", true)?.unwrap();
    let job_id = param_string(params, "jobId", false)?
        .unwrap_or_else(|| format!("embedding-{}-{}", resource_kind, resource_id));
    let now = now_ms();
    let content = param_string(params, "content", false)?.unwrap_or_default();
    if content.chars().count() > 64_000 {
        return Err(json!({"code":-32602,"message":"embedding content exceeds 64000 characters"}));
    }
    state.runtime.execute("INSERT OR IGNORE INTO embedding_jobs (id, resource_kind, resource_id, content_hash, content, status, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,'pending',?6,?6)", params![&job_id, &resource_kind, &resource_id, &content_hash, &content, now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"job":embedding_job_record(state,&job_id)?}))
}

fn list_embedding_jobs(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(20)
        .clamp(1, 100);
    let ids: Vec<String> = {
        let mut stmt = state.runtime.prepare("SELECT id FROM embedding_jobs WHERE status IN ('pending','running') ORDER BY created_at ASC LIMIT ?1").map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        let rows = stmt
            .query_map(params![limit], |row| row.get(0))
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?
    };
    let jobs = ids
        .into_iter()
        .filter_map(|id| embedding_job_record(state, &id).ok())
        .collect::<Vec<_>>();
    Ok(json!({"jobs":jobs}))
}

fn claim_embedding_job(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let now = now_ms();
    let lease_ms = params
        .get("leaseMs")
        .and_then(Value::as_i64)
        .unwrap_or(60_000)
        .clamp(1_000, 3_600_000);
    let id: Option<String> = state.runtime.query_row("SELECT id FROM embedding_jobs WHERE status='pending' OR (status='running' AND COALESCE(lease_until,0)<=?1) ORDER BY created_at ASC LIMIT 1", params![now], |row| row.get(0)).optional().map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let id = id.ok_or_else(|| json!({"code":-32007,"message":"no embedding job available"}))?;
    state.runtime.execute("UPDATE embedding_jobs SET status='running', attempt=attempt+1, lease_until=?2, started_at=COALESCE(started_at,?3), updated_at=?3 WHERE id=?1", params![&id, now + lease_ms, now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"job":embedding_job_record(state,&id)?}))
}

fn complete_embedding_job(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let job_id = param_string(params, "jobId", true)?.unwrap();
    let status = param_string(params, "status", true)?.unwrap();
    if !matches!(status.as_str(), "done" | "failed" | "pending") {
        return Err(
            json!({"code":-32602,"message":"embedding job status must be done, failed, or pending"}),
        );
    }
    let now = now_ms();
    state.runtime.execute("UPDATE embedding_jobs SET status=?2, lease_until=NULL, error_code=?3, error_message=?4, completed_at=CASE WHEN ?2='pending' THEN NULL ELSE ?5 END, updated_at=?5 WHERE id=?1", params![&job_id, &status, params.get("errorCode").and_then(Value::as_str), params.get("errorMessage").and_then(Value::as_str), now]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"job":embedding_job_record(state,&job_id)?}))
}

fn delete_memory(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let memory_id = param_string(params, "memoryId", true)?.unwrap();
    let changed = state.memory.execute("UPDATE memory_items SET status='archived', updated_at=?2 WHERE id=?1 AND status='active'", params![&memory_id, now_ms()]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state
        .memory
        .execute(
            "DELETE FROM memory_items_fts WHERE memory_id=?1",
            params![&memory_id],
        )
        .ok();
    state
        .memory
        .execute(
            "DELETE FROM memory_embeddings WHERE memory_id=?1",
            params![&memory_id],
        )
        .ok();
    Ok(json!({"memoryId":memory_id,"deleted":changed == 1}))
}

fn delete_history(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let chunk_id = param_string(params, "chunkId", true)?.unwrap();
    let changed = state.runtime.execute("UPDATE history_chunks SET status='deleted', updated_at=?2 WHERE id=?1 AND status='active'", params![&chunk_id, now_ms()]).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    state
        .runtime
        .execute(
            "DELETE FROM history_chunks_fts WHERE chunk_id=?1",
            params![&chunk_id],
        )
        .ok();
    state
        .runtime
        .execute(
            "DELETE FROM history_embeddings WHERE chunk_id=?1",
            params![&chunk_id],
        )
        .ok();
    Ok(json!({"chunkId":chunk_id,"deleted":changed == 1}))
}

fn cleanup_preview(state: &mut HostState, params: &Value, kind: &str) -> Result<Value, Value> {
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(50)
        .clamp(1, 200);
    let sql = if kind == "memory" {
        "SELECT r.resource_id, r.temperature, r.candidate_count, r.selected_count FROM retrieval_stats r JOIN memory_items m ON m.id=r.resource_id WHERE r.resource_kind='memory' AND r.temperature='cold' AND m.status='active' ORDER BY r.updated_at ASC LIMIT ?1"
    } else {
        "SELECT r.resource_id, r.temperature, r.candidate_count, r.selected_count FROM retrieval_stats r JOIN history_chunks h ON h.id=r.resource_id WHERE r.resource_kind='history' AND r.temperature='cold' AND h.status='active' ORDER BY r.updated_at ASC LIMIT ?1"
    };
    let mut stmt = state
        .runtime
        .prepare(sql)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let rows = stmt.query_map(params![limit], |row| Ok(json!({"id":row.get::<_,String>(0)?,"temperature":row.get::<_,String>(1)?,"candidateCount":row.get::<_,i64>(2)?,"selectedCount":row.get::<_,i64>(3)?}))).map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let items: Vec<Value> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    Ok(json!({"resourceKind":kind,"items":items}))
}

fn cleanup_apply(state: &mut HostState, params: &Value, kind: &str) -> Result<Value, Value> {
    let ids = params
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(|| json!({"code":-32602,"message":"ids must be an array"}))?;
    let mut changed = 0i64;
    for value in ids {
        let id = value
            .as_str()
            .ok_or_else(|| json!({"code":-32602,"message":"ids must contain strings"}))?;
        if kind == "memory" {
            changed += state.memory.execute("UPDATE memory_items SET status='archived', updated_at=?2 WHERE id=?1 AND status='active'", params![id, now_ms()]).unwrap_or(0) as i64;
            state
                .memory
                .execute(
                    "DELETE FROM memory_items_fts WHERE memory_id=?1",
                    params![id],
                )
                .ok();
            state
                .memory
                .execute(
                    "DELETE FROM memory_embeddings WHERE memory_id=?1",
                    params![id],
                )
                .ok();
        } else {
            changed += state.runtime.execute("UPDATE history_chunks SET status='deleted', updated_at=?2 WHERE id=?1 AND status='active'", params![id, now_ms()]).unwrap_or(0) as i64;
            state
                .runtime
                .execute(
                    "DELETE FROM history_chunks_fts WHERE chunk_id=?1",
                    params![id],
                )
                .ok();
            state
                .runtime
                .execute(
                    "DELETE FROM history_embeddings WHERE chunk_id=?1",
                    params![id],
                )
                .ok();
        }
    }
    Ok(json!({"resourceKind":kind,"deleted":changed}))
}

fn embedding_array(params: &Value) -> Result<Vec<f32>, Value> {
    let values = params
        .get("embedding")
        .and_then(Value::as_array)
        .ok_or_else(|| json!({"code":-32602,"message":"embedding must be an array"}))?;
    if values.is_empty() {
        return Err(json!({"code":-32602,"message":"embedding must not be empty"}));
    }
    values
        .iter()
        .map(|value| {
            value
                .as_f64()
                .map(|number| number as f32)
                .ok_or_else(|| json!({"code":-32602,"message":"embedding values must be numeric"}))
        })
        .collect()
}

fn upsert_memory_embedding(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let memory_id = param_string(params, "memoryId", true)?.unwrap();
    let model = param_string(params, "model", true)?.unwrap();
    let content_hash = param_string(params, "contentHash", true)?.unwrap();
    let vector = embedding_array(params)?;
    state
        .embedding_store
        .upsert(
            embedding::ResourceKind::Memory,
            &memory_id,
            &model,
            &content_hash,
            &vector,
        )
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    // Pre-refactor behavior: ON CONFLICT DO UPDATE always changes the row, so
    // `changed` was always 1. Preserve that.
    Ok(json!({
        "memoryId": memory_id,
        "model": model,
        "dimensions": vector.len(),
        "changed": 1i64,
    }))
}

fn get_memory_embedding(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let memory_id = param_string(params, "memoryId", true)?.unwrap();
    let stored = state
        .embedding_store
        .get(embedding::ResourceKind::Memory, &memory_id)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let Some(stored) = stored else {
        return Err(json!({"code":-32004,"message":"memory embedding not found"}));
    };
    Ok(json!({
        "memoryId": memory_id,
        "model": stored.model,
        "dimensions": stored.dimensions,
        "embedding": stored.vector,
        "contentHash": stored.content_hash,
        "createdAt": stored.created_at,
        "updatedAt": stored.updated_at,
    }))
}

fn search_memory_embedding(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let query = embedding_array(params)?;
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(20)
        .clamp(1, 100) as usize;
    let scope_type = params.get("scopeType").and_then(Value::as_str);
    let scope_id = params.get("scopeId").and_then(Value::as_str);
    let scope = match (scope_type, scope_id) {
        (Some(st), Some(sid)) => Some((st, sid)),
        _ => None,
    };
    let hits = state
        .embedding_store
        .search(embedding::ResourceKind::Memory, &query, limit, scope)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let temperature_by_id = fetch_temperatures(&state.runtime, &hits)
        .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let vector_matched = !hits.is_empty();
    let items: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            let mut item = h.metadata;
            let temperature = item
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| temperature_by_id.get(id))
                .cloned()
                .unwrap_or_else(|| "unseen".to_string());
            item["temperature"] = json!(temperature);
            item["score"] = json!(h.score);
            item
        })
        .collect();
    Ok(json!({
        "items": items,
        "retrieval": {
            "mode": "vector",
            "ftsEnabled": true,
            "ftsMatched": false,
            "vectorEnabled": true,
            "vectorMatched": vector_matched,
        }
    }))
}

/// Batch-fetch `retrieval_stats.temperature` for a list of hits (memory side).
/// Returns a `resource_id -> temperature` map; missing rows default to
/// `unseen` in the caller.
fn fetch_temperatures(
    runtime: &Connection,
    hits: &[embedding::ScoredHit],
) -> anyhow::Result<std::collections::HashMap<String, String>> {
    use rusqlite::params_from_iter;
    let ids: Vec<&str> = hits
        .iter()
        .filter_map(|h| h.metadata.get("id").and_then(Value::as_str))
        .collect();
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT resource_id, temperature FROM retrieval_stats WHERE resource_kind=\'memory\' AND resource_id IN ({})",
        placeholders
    );
    let mut stmt = runtime.prepare(&sql)?;
    let pairs: Vec<(String, String)> = stmt
        .query_map(params_from_iter(ids.iter().copied()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(pairs.into_iter().collect())
}

fn search_memory(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let query = param_string(params, "query", true)?.unwrap();
    let limit = params
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(20)
        .clamp(1, 100);
    let mut rows: Vec<Value> = Vec::new();
    let mut result_rows: Vec<Value> = Vec::new();
    let mut retrieval_mode = "none";
    let scope_type = params.get("scopeType").and_then(Value::as_str);
    let scope_id = params.get("scopeId").and_then(Value::as_str);
    let mut stmt = state.memory.prepare("SELECT m.id, m.namespace, m.scope_type, m.scope_id, m.memory_type, m.canonical_key, m.content, m.confidence, m.importance, m.updated_at, m.source_session_id FROM memory_items_fts f JOIN memory_items m ON m.id=f.memory_id WHERE f.content MATCH ?1 AND m.status='active' ORDER BY m.importance ASC, m.confidence DESC, m.updated_at DESC LIMIT ?2").map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
    let mapped = stmt.query_map(params![query, limit], memory_row);
    if let Ok(iter) = mapped {
        rows = iter.filter_map(|row| row.ok()).collect();
        if !rows.is_empty() {
            retrieval_mode = "fts";
        }
    }
    if rows.is_empty() {
        let like = format!("%{}%", query);
        let mut fallback = state.memory.prepare("SELECT m.id, m.namespace, m.scope_type, m.scope_id, m.memory_type, m.canonical_key, m.content, m.confidence, m.importance, m.updated_at, m.source_session_id FROM memory_items m WHERE m.status='active' AND m.content LIKE ?1 ORDER BY m.importance ASC, m.confidence DESC, m.updated_at DESC LIMIT ?2").map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        rows = fallback
            .query_map(params![like, limit], memory_row)
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        if !rows.is_empty() {
            retrieval_mode = "like";
        }
    }
    if let Some(scope) = scope_type {
        rows.retain(|row| row["scopeType"] == scope);
    }
    if let Some(scope) = scope_id {
        rows.retain(|row| row["scopeId"] == scope);
    }
    // Cross-DB temperature enrichment. Same pattern as search_memory_embedding:
    // gather ids from rows, batch-fetch their retrieval_stats temperatures.
    let temperature_by_id: std::collections::HashMap<String, String> = if rows.is_empty() {
        std::collections::HashMap::new()
    } else {
        let top_ids: Vec<&str> = rows.iter().filter_map(|item| item["id"].as_str()).collect();
        let placeholders = std::iter::repeat_n("?", top_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT resource_id, temperature FROM retrieval_stats WHERE resource_kind=\'memory\' AND resource_id IN ({})",
            placeholders
        );
        let mut params_vec: Vec<&dyn rusqlite::ToSql> = Vec::new();
        for id in &top_ids {
            params_vec.push(id);
        }
        let mut stmt = state
            .runtime
            .prepare(&sql)
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        let pairs = stmt
            .query_map(&params_vec[..], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| json!({"code":-32001,"message":e.to_string()}))?;
        pairs.into_iter().collect()
    };
    for mut row in rows {
        let temperature = row
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| temperature_by_id.get(id))
            .cloned()
            .unwrap_or_else(|| "unseen".to_string());
        row["temperature"] = json!(temperature);
        result_rows.push(row);
    }
    Ok(
        json!({"items": result_rows, "retrieval": {"mode": retrieval_mode, "ftsEnabled": true, "ftsMatched": retrieval_mode == "fts", "vectorEnabled": false, "vectorMatched": false}}),
    )
}

fn memory_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"id": row.get::<_, String>(0)?, "namespace": row.get::<_, String>(1)?, "scopeType": row.get::<_, String>(2)?, "scopeId": row.get::<_, Option<String>>(3)?, "memoryType": row.get::<_, String>(4)?, "canonicalKey": row.get::<_, Option<String>>(5)?, "content": row.get::<_, String>(6)?, "confidence": row.get::<_, f64>(7)?, "importance": row.get::<_, i64>(8)?, "updatedAt": row.get::<_, i64>(9)?, "sourceSessionId": row.get::<_, Option<String>>(10)?}),
    )
}

pub fn run_stdio() -> Result<()> {
    // Environment variables:
    //   OPENCOT_HOME       - root for everything (overrides every other OPENCOT_* path)
    //   OPENCOT_RUNTIME_DB - explicit runtime.sqlite path
    //   OPENCOT_MEMORY_DB  - explicit memory.sqlite path
    // Legacy ZYLOS_* names are still honored for backwards compatibility with
    // older launchers; they only apply when the OPENCOT_* counterpart is unset.
    let opencot_home = std::env::var_os("OPENCOT_HOME")
        .or_else(|| std::env::var_os("ZYLOS_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let runtime_db_path = std::env::var_os("OPENCOT_RUNTIME_DB")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("ZYLOS_RUNTIME_DB").map(PathBuf::from))
        .unwrap_or_else(|| opencot_home.join("host").join("runtime.sqlite"));
    let memory_db_path = std::env::var_os("OPENCOT_MEMORY_DB")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("ZYLOS_MEMORY_DB").map(PathBuf::from))
        .unwrap_or_else(|| opencot_home.join("memory").join("memory.sqlite"));
    let mut state = HostState::open_split(runtime_db_path, memory_db_path)?;
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout());
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = serde_json::from_str(&line).context("parse JSON-RPC request")?;
        let response = dispatch(&mut state, request)?;
        writeln!(stdout, "{}", response)?;
        stdout.flush()?;
    }
    Ok(())
}
