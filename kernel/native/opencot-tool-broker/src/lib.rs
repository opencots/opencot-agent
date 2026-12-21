// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Tool registration, policy, approval, and execution contracts for OpenCoT.

pub mod approval;
pub mod bridges;
pub mod broker;
pub mod definition;
pub mod error;
pub mod execution;
pub mod intent_policy;
pub mod invocation;
pub mod output;
pub mod plugins;
pub mod policy;
pub mod progress;
pub mod registry;
pub mod schema;
pub mod security;
pub mod telemetry;
pub mod tools;

pub use approval::{Approval, ApprovalDecision, ApprovalRecord};
pub use bridges::{
    AgentCoreHandle, HostCommandBridge, LspBridge, LspDiagnostic, NoopHostCommandBridge,
    NoopLspBridge, SubagentResult, SubagentSpec, MAX_NESTING_DEPTH,
};
pub use broker::{NoopProgressSink, ProgressSink, ToolBroker};
pub use definition::{ToolCapability, ToolDefinition, ToolRequirements};
pub use error::ToolError;
pub use execution::{ExternalToolExecutor, ToolExecutor};
pub use intent_policy::capabilities_from_names;
pub use invocation::{
    ExternalToolRequest, InvocationScope, ToolDefinitionRef, ToolInvocation, ToolResult,
};
pub use output::truncate_output;
pub use plugins::{
    generation::{bump_generation, current_generation, set_generation},
    registration::{load_plugins_from_dir, PluginDescriptor},
    sandbox::{PluginIntentManifest, PluginManifest, PluginManifestCore, PluginManifestFile, PluginProcess, PluginToolManifest, SandboxConfig, SandboxRunner},
    PluginRegistry,
};
pub use policy::{ToolPermissions, ToolPolicy};
pub use progress::{tool_completed, tool_executing, tool_failed, tool_proposed};
pub use registry::ToolRegistry;
pub use schema::{
    safe_unflatten, SafeUnflattenError, SchemaValidator, ValidationFailure, MAX_ARRAY_INDEX,
};
pub use security::{IgnorePatternSet, ToolInvocationCounter, DEFAULT_IGNORES};
pub use telemetry::{
    count_paths, edit_type_for, EditType, NoopTelemetry, Telemetry, TelemetrySink,
    ToolTelemetryRecord,
};
pub use tools::{
    ApplyPatchTool, browser_tool_specs, checked_skill_id, computer_tool_specs, read_skill_document, BridgeClient, ComputerOp, ComputerToolExecutor, ComputerToolSpec, 
    COMPUTER_TOOL_NAMES, SightRegistry, BrowserError,
    BrowserErrorKind, BrowserOp, BrowserSession, BrowserToolExecutor, BrowserToolSpec,
    CommandRegistry, CreateDirectoryTool,
    CreateFileTool, EditNotebookFileTool,
    ExecutionSubagentTool, FetchWebpageTool, FileSearchTool, FindTestFilesTool,
    GetChangedFilesTool, GetErrorsTool, GetNotebookSummaryTool, GetTerminalOutputTool,
    GitHubRepoTool, GitHubTextSearchTool, GrepSearchTool, InsertEditIntoFileTool,
    ListDirTool, MemoryNote, MemoryTool, MultiReplaceStringInFileTool,
    ReadNotebookCellOutputTool, ReadProjectStructureTool, ReadTool, ReplaceStringInFileTool,
    ResolveMemoryFileUriTool, RunInTerminalTool, RunNotebookCellTool, RunTestsTool,
    RunVscodeCommandTool, SearchSubagentTool, SearchWorkspaceSymbolsTool, SkillDocument,
    TestRunner,
    ViewImageTool, BROWSER_OPERATION_NAMES, BROWSER_TOOL_NAMES, EDIT_NOTEBOOK_FILE_SCHEMA,
    CameraBridge, CameraDevice, CameraDevicesTool, CameraFrame, CameraSnapshotTool, CapturedAudio,
    MicRecordTool, RecordRequest, SnapshotRequest, UnavailableCameraBridge, CAMERA_DEVICES_SCHEMA,
    CAMERA_SNAPSHOT_SCHEMA, CAMERA_TOOL_NAMES, MAX_RECORD_MS, MIC_RECORD_SCHEMA,
    parse_hex, validate_port, PowerShellSerial, SerialPortsTool, SerialReadTool, SerialTransport,
    SerialWriteTool, DEFAULT_BAUD, DEFAULT_READ_MS, MAX_READ_MS, MAX_WRITE_BYTES, SERIAL_PORTS_SCHEMA,
    SERIAL_READ_SCHEMA, SERIAL_TOOL_NAMES, SERIAL_WRITE_SCHEMA,
    ERROR_LOCATOR_UNSTABLE, ERROR_STALE_REF, FETCH_WEBPAGE_SCHEMA,
    GET_NOTEBOOK_SUMMARY_SCHEMA, GET_TERMINAL_OUTPUT_SCHEMA, GITHUB_REPO_SCHEMA,
    GITHUB_TEXT_SEARCH_SCHEMA, GREP_SEARCH_SCHEMA, MEMORY_SCHEMA,
    READ_NOTEBOOK_CELL_OUTPUT_SCHEMA, RELAY_ERROR_CODES, RELAY_TOOL_MAPPING,
    RESOLVE_MEMORY_FILE_URI_SCHEMA,
    RUN_IN_TERMINAL_SCHEMA, RUN_NOTEBOOK_CELL_SCHEMA, RUN_TESTS_SCHEMA,
    SEARCH_WORKSPACE_SYMBOLS_SCHEMA, SKILL_BODY, SKILL_DOCUMENT, SKILL_LOAD_SCHEMA,
    VIEW_IMAGE_SCHEMA,
};

/// Returns the stable crate identifier used by smoke tests and diagnostics.
pub const fn crate_name() -> &'static str {
    "opencot-tool-broker"
}
