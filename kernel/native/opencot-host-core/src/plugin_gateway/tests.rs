// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use super::*;
use crate::{adapters::SharedHostState, HostState};
use std::{collections::BTreeMap, sync::Mutex};

fn input(name: &str, generation: u64) -> PluginToolRegistration {
    serde_json::from_value(json!({"packageId":"pkg","pluginId":"p","runtime":"mcp","generation":generation,"mountToken":format!("mount-{generation}"),"connectorId":"p/c","toolName":name,"description":"test","inputSchema":{},"capability":"read"})).unwrap()
}

fn snapshot(gateway: &PluginGateway, state: &SharedHostState) -> Value {
    let mut broker = gateway.broker.list();
    broker.sort_by(|a, b| a.name.cmp(&b.name));
    let definitions: BTreeMap<_, _> = broker
        .iter()
        .filter(|tool| tool.plugin_id.is_some())
        .map(|tool| {
            (
                tool.name.clone(),
                (tool.plugin_id.clone().unwrap(), tool.clone()),
            )
        })
        .collect();
    let connectors: BTreeMap<_, _> = gateway
        .tool_connectors
        .read()
        .unwrap()
        .clone()
        .into_iter()
        .collect();
    let registrations: BTreeMap<_, _> = gateway
        .connectors
        .read()
        .unwrap()
        .clone()
        .into_iter()
        .collect();
    let generations: BTreeMap<_, _> = gateway
        .generations
        .read()
        .unwrap()
        .iter()
        .map(|(key, value)| {
            (
                key.clone(),
                json!([value.generation.value(), value.mount_token, value.active]),
            )
        })
        .collect();
    let tools = catalog::route(&mut state.lock().unwrap(), "plugin.tool.list", &json!({}))
        .unwrap()
        .unwrap();
    let packages = catalog::route(
        &mut state.lock().unwrap(),
        "plugin.package.list",
        &json!({}),
    )
    .unwrap()
    .unwrap();
    let persisted_connectors = catalog::route(
        &mut state.lock().unwrap(),
        "plugin.connector.list",
        &json!({}),
    )
    .unwrap()
    .unwrap();
    let events = catalog::route(&mut state.lock().unwrap(), "plugin.event.list", &json!({}))
        .unwrap()
        .unwrap();
    json!({"broker":broker,"definitions":definitions,"connectors":connectors,"registrations":registrations,"generations":generations,"tools":tools,"packages":packages,"persistedConnectors":persisted_connectors,"events":events})
}

#[test]
fn final_gate_failure_preserves_all_gateway_state_and_original_batch() {
    for existing in [false, true] {
        for change in ["UPDATE plugin_packages SET trust='untrusted'", "UPDATE plugin_generations SET generation=4", "UPDATE plugin_connector_generations SET mount_token='revoked'", "CREATE TRIGGER reject_tool BEFORE INSERT ON plugin_tools BEGIN INSERT INTO plugin_events(package_id,event_type,payload_json,created_at) VALUES ('pkg','should_rollback','{}',1); SELECT RAISE(FAIL, 'forced failure'); END"] {
            let dir = tempfile::tempdir().unwrap();
            let state: SharedHostState = Arc::new(Mutex::new(HostState::open(dir.path().join("host.sqlite")).unwrap()));
            let gateway = PluginGateway::new(Arc::new(ToolBroker::new()), TrustPolicy::default());
            catalog::route(&mut state.lock().unwrap(), "plugin.package.register", &json!({"packageId":"pkg","pluginId":"p","version":"1.0.0","runtime":"agent-plugins","format":"agent-plugins","source":{},"manifest":{},"permissions":[],"enabled":true,"trust":"trusted","generation":2,"status":"enabled"})).unwrap().unwrap();
            let connector = json!({"connectorId":"p/c","packageId":"pkg","pluginId":"p","generation":2,"mountToken":"mount-2","spec":{},"status":"ready"});
            catalog::connector_upsert(&mut state.lock().unwrap(), &connector).unwrap();
            gateway.register_connector(serde_json::from_value(connector).unwrap()).unwrap();
            if existing { gateway.register_persisted_tool(&state, input("keep", 2)).unwrap(); }
            let mut connector = json!({"connectorId":"p/c","packageId":"pkg","pluginId":"p","generation":3,"mountToken":"mount-3","spec":{},"status":"ready"});
            // Stage a new generation while preserving the previous tool batch.
            if !existing { connector["generation"]=json!(2); connector["mountToken"]=json!("mount-2"); }
            catalog::connector_upsert(&mut state.lock().unwrap(), &connector).unwrap();
            gateway.register_connector(serde_json::from_value(connector).unwrap()).unwrap();
            let generation = if existing {3} else {2};
            let prepared = gateway.prepare_persisted_tool(&state, input("new", generation)).unwrap();
            state.lock().unwrap().runtime.execute(change, []).unwrap();
            let before = snapshot(&gateway, &state);
            let db_changes = state.lock().unwrap().runtime.total_changes();
            assert!(gateway.publish_persisted_tool(&state, prepared).is_err(), "{change}");
            assert_eq!(snapshot(&gateway, &state), before, "{change}");
            if !change.starts_with("CREATE TRIGGER") { assert_eq!(state.lock().unwrap().runtime.total_changes(), db_changes); }
            if existing { gateway.broker.plugins.check_generation(&PluginId::new("p"), PluginGeneration::new(2)).unwrap(); }
            else { assert!(matches!(gateway.broker.plugins.check_generation(&PluginId::new("p"), PluginGeneration::new(2)), Err(opencot_tool_broker::ToolError::PluginGenerationUnknown { .. }))); }
        }
    }
}

#[test]
fn preflight_releases_database_before_publication_and_commit_holds_no_gateway_maps() {
    let dir = tempfile::tempdir().unwrap();
    let state: SharedHostState = Arc::new(Mutex::new(
        HostState::open(dir.path().join("host.sqlite")).unwrap(),
    ));
    let gateway = PluginGateway::new(Arc::new(ToolBroker::new()), TrustPolicy::default());
    catalog::route(&mut state.lock().unwrap(), "plugin.package.register", &json!({"packageId":"pkg","pluginId":"p","version":"1.0.0","runtime":"agent-plugins","format":"agent-plugins","source":{},"manifest":{},"permissions":[],"enabled":true,"trust":"trusted","generation":2,"status":"enabled"})).unwrap().unwrap();
    let mut registration = input("new", 2);
    registration.connector_id = None;
    registration.runtime = "cordis".into();
    let mutation = gateway.mutation.lock().unwrap();
    let prepared = gateway
        .prepare_persisted_tool(&state, registration)
        .unwrap();
    drop(mutation);
    assert!(state.try_lock().is_ok());
    gateway
        .register_tool_with_commit(prepared.input, prepared.actual_trust, || {
            // Broker locks were acquired before entering this commit phase. Gateway
            // maps must remain available while the final DB gate is evaluated.
            let state = state.try_lock().expect("preflight retained the DB guard");
            assert!(gateway.generations.try_write().is_ok());
            assert!(gateway.tool_connectors.try_write().is_ok());
            assert!(gateway.connectors.try_write().is_ok());
            catalog::tool_upsert_with_policy(&state, &prepared.value, &TrustPolicy::default())?;
            Ok(())
        })
        .unwrap();
    assert_eq!(gateway.broker.list().len(), 1);
}

#[test]
fn registration_keeps_the_three_state_read_only_hint_on_the_definition() {
    let dir = tempfile::tempdir().unwrap();
    let state: SharedHostState = Arc::new(Mutex::new(
        HostState::open(dir.path().join("host.sqlite")).unwrap(),
    ));
    let gateway = PluginGateway::new(Arc::new(ToolBroker::new()), TrustPolicy::default());
    catalog::route(&mut state.lock().unwrap(), "plugin.package.register", &json!({"packageId":"pkg","pluginId":"p","version":"1.0.0","runtime":"agent-plugins","format":"agent-plugins","source":{},"manifest":{},"permissions":[],"enabled":true,"trust":"trusted","generation":2,"status":"enabled"})).unwrap().unwrap();
    let connector = json!({"connectorId":"p/c","packageId":"pkg","pluginId":"p","generation":2,"mountToken":"mount-2","spec":{},"status":"ready"});
    catalog::connector_upsert(&mut state.lock().unwrap(), &connector).unwrap();
    gateway
        .register_connector(serde_json::from_value(connector).unwrap())
        .unwrap();
    for (name, hint) in [
        ("write_tool", Some(false)),
        ("read_tool", Some(true)),
        ("unhinted_tool", None),
    ] {
        let mut value = json!({"packageId":"pkg","pluginId":"p","runtime":"mcp","generation":2,"mountToken":"mount-2","connectorId":"p/c","toolName":name,"description":"test","inputSchema":{},"capability":"read"});
        if let Some(hint) = hint {
            // Wire name stays camelCase, exactly as the desktop sends it.
            value["readOnlyHint"] = json!(hint);
        }
        gateway
            .register_persisted_tool(&state, serde_json::from_value(value).unwrap())
            .unwrap();
    }
    let broker = gateway.broker.list();
    let hint_of = |name: &str| {
        broker
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("tool {name} was not registered"))
            .read_only_hint
    };
    assert_eq!(hint_of("write_tool"), Some(false));
    assert_eq!(hint_of("read_tool"), Some(true));
    // Absent must stay unknown rather than defaulting to a write or read tool.
    assert_eq!(hint_of("unhinted_tool"), None);
}
