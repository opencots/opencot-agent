// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

pub mod apply_patch;
pub mod browser;
pub mod camera;
pub mod computer;
pub mod create_directory;
pub mod create_file;
pub mod create_new_jupyter_notebook;
pub mod create_new_workspace;
pub mod fetch_webpage;
pub mod file_search;
pub mod find_test_files;
pub mod get_changed_files;
pub mod get_errors;
pub mod get_terminal_output;
pub mod github_repo;
pub mod github_text_search;
pub mod grep_search;
pub mod insert_edit_into_file;
pub mod list_dir;
pub mod matching;
pub mod memory;
pub mod multi_replace_string_in_file;
pub mod notebook;
pub mod read;
pub mod serial;
pub mod skill;
pub mod read_project_structure;
pub mod replace_string_in_file;
pub mod resolve_memory_file_uri;
pub mod run_in_terminal;
pub mod run_tests;
pub mod run_vscode_command;
pub mod search_workspace_symbols;
pub mod subagent;
pub mod view_image;

pub use apply_patch::{ApplyPatchTool, APPLY_PATCH_SCHEMA};
pub use browser::{
    tool_specs as browser_tool_specs, BrowserError, BrowserErrorKind, BrowserOp, BrowserSession,
    BrowserToolExecutor, BrowserToolSpec, BROWSER_OPERATION_NAMES, BROWSER_TOOL_NAMES,
    ERROR_LOCATOR_UNSTABLE, ERROR_STALE_REF, RELAY_ERROR_CODES, RELAY_TOOL_MAPPING,
};
pub use computer::{
    tool_specs as computer_tool_specs, BridgeClient, ComputerOp, ComputerToolExecutor,
    ComputerToolSpec, SightRegistry, COMPUTER_TOOL_NAMES, ERROR_APPROVAL_REQUIRED,
    ERROR_STALE_REF as COMPUTER_ERROR_STALE_REF,
};
pub use create_directory::{CreateDirectoryTool, CREATE_DIRECTORY_SCHEMA};
pub use create_file::{CreateFileTool, CREATE_FILE_SCHEMA};
pub use create_new_jupyter_notebook::CreateNewJupyterNotebookTool;
pub use create_new_workspace::CreateNewWorkspaceTool;
pub use fetch_webpage::{FetchWebpageTool, FETCH_WEBPAGE_SCHEMA};
pub use file_search::{FileSearchTool, FILE_SEARCH_SCHEMA};
pub use find_test_files::{FindTestFilesTool, FIND_TEST_FILES_SCHEMA};
pub use get_changed_files::{GetChangedFilesTool, GET_CHANGED_FILES_SCHEMA};
pub use get_errors::{GetErrorsTool, GET_ERRORS_SCHEMA};
pub use get_terminal_output::{GetTerminalOutputTool, GET_TERMINAL_OUTPUT_SCHEMA};
pub use github_repo::{GitHubRepoTool, GITHUB_REPO_SCHEMA};
pub use github_text_search::{GitHubTextSearchTool, GITHUB_TEXT_SEARCH_SCHEMA};
pub use grep_search::{GrepSearchTool, GREP_SEARCH_SCHEMA};
pub use insert_edit_into_file::{InsertEditIntoFileTool, INSERT_EDIT_SCHEMA};
pub use list_dir::{ListDirTool, LIST_DIR_SCHEMA};
pub use matching::{
    apply_edits, count_occurrences, detect_conflicts, find_unique_match,
    telemetry_attrs as match_telemetry_attrs, MatchLayer, MatchResult, TextMatch,
};
pub use memory::{MemoryTool, MemoryNote, MEMORY_SCHEMA};
pub use multi_replace_string_in_file::{MultiReplaceStringInFileTool, MULTI_REPLACE_SCHEMA};
pub use notebook::{
    edit_notebook_file::{EditNotebookFileTool, EDIT_NOTEBOOK_FILE_SCHEMA},
    get_notebook_summary::{GetNotebookSummaryTool, GET_NOTEBOOK_SUMMARY_SCHEMA},
    read_notebook_cell_output::{ReadNotebookCellOutputTool, READ_NOTEBOOK_CELL_OUTPUT_SCHEMA},
    run_notebook_cell::{RunNotebookCellTool, RUN_NOTEBOOK_CELL_SCHEMA},
};
pub use read::{ReadTool, READ_FILE_SCHEMA};
pub use skill::{
    checked_skill_id, read_skill_document, SkillDocument, MAX_SKILL_BYTES, SKILL_BODY,
    SKILL_DOCUMENT, SKILL_LOAD_SCHEMA,
};
pub use read_project_structure::{ReadProjectStructureTool, READ_PROJECT_STRUCTURE_SCHEMA};
pub use replace_string_in_file::{ReplaceStringInFileTool, REPLACE_STRING_SCHEMA};
pub use resolve_memory_file_uri::{
    ResolveMemoryFileUriTool, RESOLVE_MEMORY_FILE_URI_SCHEMA,
};
pub use run_in_terminal::{RunInTerminalTool, TerminalPolicy, DEFAULT_DENY_LIST as RUN_IN_TERMINAL_DENY_LIST, RUN_IN_TERMINAL_SCHEMA};
pub use run_tests::{RunTestsTool, TestRunner, RUN_TESTS_SCHEMA};
pub use run_vscode_command::{
    CommandRegistry, RunVscodeCommandTool, DEFAULT_DENY_LIST, RUN_VSCODE_COMMAND_SCHEMA,
};
pub use search_workspace_symbols::{
    SearchWorkspaceSymbolsTool, SEARCH_WORKSPACE_SYMBOLS_SCHEMA,
};
pub use subagent::{
    ExecutionSubagentTool, SearchSubagentTool, EXECUTION_SUBAGENT_SCHEMA, SEARCH_SUBAGENT_SCHEMA,
};
pub use view_image::{ViewImageTool, VIEW_IMAGE_SCHEMA};
pub use serial::{
    parse_hex, validate_port, PowerShellSerial, SerialPortsTool, SerialReadTool, SerialTransport,
    SerialWriteTool, DEFAULT_BAUD, DEFAULT_READ_MS, MAX_READ_MS, MAX_WRITE_BYTES, SERIAL_PORTS_SCHEMA,
    SERIAL_READ_SCHEMA, SERIAL_TOOL_NAMES, SERIAL_WRITE_SCHEMA,
};
pub use camera::{
    CameraBridge, CameraDevice, CameraDevicesTool, CameraFrame, CameraSnapshotTool, CapturedAudio,
    MicRecordTool, RecordRequest, SnapshotRequest, UnavailableCameraBridge, CAMERA_DEVICES_SCHEMA,
    CAMERA_SNAPSHOT_SCHEMA, CAMERA_TOOL_NAMES, MAX_RECORD_MS, MIC_RECORD_SCHEMA,
};
