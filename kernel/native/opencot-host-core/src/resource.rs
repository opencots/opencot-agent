// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::HostState;
use opencot_protocol::{
    ids::{DocumentId, EditorId, ResourceId, WorkspaceId},
    resources::{
        DocumentRead, DocumentReload, DocumentUpdate, DocumentWrite, EditorClose, EditorGet,
        EditorList, EditorOpen, EditorUpdateViewState, ResourceList, ResourceOpen,
        ResourceReconcile, WorkspaceOpen,
    },
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

const MAX_TEXT_BYTES: u64 = 1024 * 1024;
const MAX_HASH_BYTES: u64 = 64 * 1024 * 1024;
const WORKSPACE_METADATA_DIRECTORY: &str = ".opencot";
const WORKSPACE_METADATA_FILE: &str = "workspace.json";
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 文件名后缀粗判 binary。
/// 用于 `observe_path_metadata_only` —— 不读文件内容,只看后缀。
/// 误判(把 .png 当 text 等)不影响 list 性能,后续 reconcile / open 时
/// `observe_path_with_hash` 会纠正 `is_binary` 字段。
fn is_binary_extension(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" | "tiff"
            | "pdf" | "zip" | "tar" | "gz" | "bz2" | "xz" | "7z" | "rar"
            | "exe" | "dll" | "so" | "dylib" | "class" | "jar" | "war"
            | "mp3" | "mp4" | "mov" | "webm" | "ogg" | "wav" | "flac" | "m4a"
            | "ttf" | "otf" | "woff" | "woff2")
    )
}

pub fn route(state: &mut HostState, method: &str, params: &Value) -> Option<Result<Value, Value>> {
    let result = match method {
        "workspace.open" => workspace_open(state, params),
        "workspace.list" => workspace_list(state),
        "resource.list" => resource_list(state, params),
        "resource.open" => resource_open(state, params),
        "resource.reconcile" => resource_reconcile(state, params),
        "document.read" => document_read(state, params),
        "document.update" => document_update(state, params),
        "document.reload" => document_reload(state, params),
        "document.write" => document_write(state, params),
        "editor.open" => editor_open(state, params),
        "editor.close" => editor_close(state, params),
        "editor.get" => editor_get(state, params),
        "editor.list" => editor_list(state, params),
        "editor.updateViewState" => editor_update_view_state(state, params),
        _ => return None,
    };
    Some(result)
}

fn invalid(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32602,
        "errorCode": "INVALID_ARGUMENT",
        "message": message.into(),
        "retryable": false
    }))
}

fn storage(error: impl ToString) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32001,
        "errorCode": "STORAGE_ERROR",
        "message": error.to_string(),
        "retryable": false
    }))
}

fn not_found(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32004,
        "errorCode": "NOT_FOUND",
        "message": message.into(),
        "retryable": false
    }))
}

fn unsupported(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32011,
        "errorCode": "UNSUPPORTED_RESOURCE",
        "message": message.into(),
        "retryable": false
    }))
}

fn resource_too_large(message: impl Into<String>) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32012,
        "errorCode": "RESOURCE_TOO_LARGE",
        "message": message.into(),
        "retryable": false
    }))
}

fn conflict(message: impl Into<String>, actual_version: i64) -> Result<Value, Value> {
    conflict_with_details(message, json!({ "actualVersion": actual_version }))
}

fn conflict_with_details(message: impl Into<String>, details: Value) -> Result<Value, Value> {
    Err(json!({
        "rpcCode": -32010,
        "errorCode": "CONFLICT",
        "message": message.into(),
        "retryable": false,
        "details": details
    }))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn stable_id(prefix: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    format!(
        "{prefix}-{}",
        hex::encode(hasher.finalize())[..32].to_owned()
    )
}

fn normalize_path(path: &Path) -> Result<PathBuf, Value> {
    fs::canonicalize(path).map_err(|error| {
        storage(format!("cannot resolve path {}: {error}", path.display())).unwrap_err()
    })
}

fn is_inside(root: &Path, candidate: &Path) -> bool {
    candidate == root || candidate.starts_with(root)
}

fn file_uri(path: &Path) -> String {
    let mut value = path.to_string_lossy().replace('\\', "/");
    if let Some(stripped) = value.strip_prefix("//?/") {
        value = stripped.to_owned();
    }
    let encoded = value
        .as_bytes()
        .iter()
        .copied()
        .flat_map(|byte| {
            if byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':')
            {
                vec![byte]
            } else {
                format!("%{byte:02X}").into_bytes()
            }
        })
        .collect::<Vec<_>>();
    let encoded = String::from_utf8(encoded).unwrap_or_default();
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn workspace_metadata_path(root: &Path) -> PathBuf {
    root.join(WORKSPACE_METADATA_DIRECTORY)
        .join(WORKSPACE_METADATA_FILE)
}

fn workspace_metadata_root_path(root: &Path) -> String {
    root.to_string_lossy().replace('\\', "/")
}

// Lock a stable sibling: atomic replacement of workspace.json changes its inode.
fn registration_lock(root: &Path) -> Result<fs::File, Value> {
    let dir = root.join(WORKSPACE_METADATA_DIRECTORY);
    fs::create_dir_all(&dir).map_err(|e| storage(e).unwrap_err())?;
    if normalize_path(&dir)? != dir {
        return Err(invalid("workspace metadata directory cannot be redirected").unwrap_err());
    }
    let lock = dir.join("workspace.lock");
    if lock.is_symlink() || workspace_metadata_path(root).is_symlink() {
        return Err(invalid("workspace registration cannot be a symbolic link").unwrap_err());
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)
        .map_err(|e| storage(e).unwrap_err())?;
    file.try_lock().map_err(|_| {
        conflict_with_details(
            "工作区正在由另一个进程登记，请稍后重试",
            json!({"reason":"workspace_busy"}),
        )
        .unwrap_err()
    })?;
    Ok(file)
}

fn read_metadata(root: &Path) -> Result<Value, Value> {
    match fs::read_to_string(workspace_metadata_path(root)) {
        Ok(contents) => serde_json::from_str::<Value>(&contents)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| storage("invalid .opencot/workspace.json").unwrap_err()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(storage(e).unwrap_err()),
    }
}

fn registration_conflict() -> Value {
    conflict_with_details(
        "工作区已由其他实例管理或登记信息不一致，请使用原实例打开，或选择其他目录。",
        json!({"reason":"workspace_ownership"}),
    )
    .unwrap_err()
}

pub(crate) fn check_registration(
    conn: &rusqlite::Connection,
    workspace: &str,
    root: &Path,
) -> Result<(), Value> {
    let registration: Option<String> = conn
        .query_row(
            "SELECT registration_id FROM workspace_claims WHERE workspace_id=?1",
            [workspace],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage(e).unwrap_err())?;
    if registration.is_some() {
        let dir = root.join(WORKSPACE_METADATA_DIRECTORY);
        if normalize_path(&dir)? != dir || workspace_metadata_path(root).is_symlink() {
            return Err(registration_conflict());
        }
    }
    let metadata = read_metadata(root)?;
    if metadata.get("registrationId") != registration.map(Value::String).as_ref()
        || metadata.get("id").is_some_and(|id| id != workspace)
    {
        return Err(registration_conflict());
    }
    Ok(())
}

fn ensure_workspace_metadata(
    root: &Path,
    workspace_id: &str,
    name: &str,
    now: i64,
    registration: &str,
    mut metadata: Value,
) -> Result<(), Value> {
    let path = workspace_metadata_path(root);
    metadata["registrationId"] = json!(registration);
    let object = metadata
        .as_object_mut()
        .ok_or_else(|| storage("workspace metadata must be a JSON object").unwrap_err())?;
    object.insert("schemaVersion".to_owned(), json!(1));
    object.insert("id".to_owned(), json!(workspace_id));
    object.insert("name".to_owned(), json!(name));
    object.insert(
        "rootPath".to_owned(),
        json!(workspace_metadata_root_path(root)),
    );
    if !object
        .get("createdAt")
        .is_some_and(|value| value.as_i64().is_some())
    {
        object.insert("createdAt".to_owned(), json!(now));
    }
    object.insert("updatedAt".to_owned(), json!(now));

    let mut bytes = serde_json::to_vec_pretty(&metadata)
        .map_err(|error| storage(format!("serialize workspace metadata: {error}")).unwrap_err())?;
    bytes.push(b'\n');
    atomic_write_bytes(&path, &bytes).map_err(|error| {
        storage(format!(
            "cannot write workspace metadata {}: {error}",
            path.display()
        ))
        .unwrap_err()
    })?;
    Ok(())
}

fn is_opencot_internal_path(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root)
        .ok()
        .and_then(|relative| relative.components().next())
        .and_then(|component| component.as_os_str().to_str())
        == Some(WORKSPACE_METADATA_DIRECTORY)
}

fn decode_uri_path(value: &str) -> Result<String, Value> {
    let mut output = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16).ok_or_else(|| {
                invalid("resource URI contains invalid percent encoding").unwrap_err()
            })?;
            let low = (bytes[index + 2] as char).to_digit(16).ok_or_else(|| {
                invalid("resource URI contains invalid percent encoding").unwrap_err()
            })?;
            output.push(((high << 4) | low) as u8);
            index += 3;
            continue;
        }
        if bytes[index] == b'%' {
            return Err(invalid("resource URI contains incomplete percent encoding").unwrap_err());
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(output).map_err(|_| invalid("resource URI is not valid UTF-8").unwrap_err())
}

fn path_from_uri(uri: &str) -> Result<PathBuf, Value> {
    let raw = uri
        .strip_prefix("file:///")
        .ok_or_else(|| invalid("resource URI must use file:///").unwrap_err())?;
    let decoded = decode_uri_path(raw)?;
    #[cfg(windows)]
    {
        Ok(PathBuf::from(decoded.replace('/', "\\")))
    }
    #[cfg(not(windows))]
    {
        Ok(PathBuf::from(format!("/{decoded}")))
    }
}

#[derive(Debug, Clone)]
struct DiskObservation {
    kind: String,
    size: i64,
    modified_at: i64,
    content_hash: String,
    present: bool,
    is_binary: bool,
    is_large: bool,
    read_only: bool,
}

#[derive(Debug, Clone)]
struct ResourceState {
    id: String,
    workspace_id: String,
    uri: String,
    kind: String,
    name: String,
    relative_path: String,
    size: i64,
    modified_at: i64,
    content_hash: String,
    present: bool,
    is_binary: bool,
    is_large: bool,
}

fn modified_at(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn hash_file(path: &Path) -> io::Result<(String, bool)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut is_binary = false;
    let mut total: u64 = 0;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        // 单读合并 binary 检测:发现 NUL 字节立即标记,继续读完整个文件算 hash
        // (hash 在外部变化检测里仍需要) —— 但对超大文件 (>MAX_HASH_BYTES)
        // 早期跳过,只记录 partial hash + is_binary,以保护 scan 大目录的性能。
        if buffer[..read].contains(&0) {
            is_binary = true;
        }
        hasher.update(&buffer[..read]);
        if total >= MAX_HASH_BYTES && is_binary {
            // 大 binary 早退:hash 不再关键(用于 change detect 的精度有 partial hash 也够)
            // 但仍把 buffer 吃完保证 hash 包含已读部分
            break;
        }
    }
    Ok((hex::encode(hasher.finalize()), is_binary))
}

/// 仅 metadata 探测 —— 不读文件内容。
///
/// 用于 `resource.list` 高频路径:列目录时只关心 size / mtime / 类型,
/// 不需要 SHA-256。change detection 用 mtime + size 已经够,真正的 hash
/// 留给 `resource.open` / `document.write` 等真正需要时再算。
///
/// `content_hash` 字段返回空串 —— 调用方应把它当 None。
/// `is_binary` 用文件名后缀粗判,后续 reconcile / open 时会被覆盖。
fn observe_path_metadata_only(path: &Path) -> io::Result<Option<DiskObservation>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let file_type = metadata.file_type();
    if file_type.is_symlink() || (!file_type.is_dir() && !file_type.is_file()) {
        return Ok(None);
    }
    if file_type.is_dir() {
        return Ok(Some(DiskObservation {
            kind: "directory".to_owned(),
            size: 0,
            modified_at: modified_at(&metadata),
            content_hash: String::new(),
            present: true,
            is_binary: false,
            is_large: false,
            read_only: metadata.permissions().readonly(),
        }));
    }
    let size = metadata.len();
    let is_large = size > MAX_TEXT_BYTES;
    let is_binary = is_large || is_binary_extension(path);
    Ok(Some(DiskObservation {
        kind: "file".to_owned(),
        size: size as i64,
        modified_at: modified_at(&metadata),
        content_hash: String::new(), // 延迟到 open/reconcile/save
        present: true,
        is_binary,
        is_large,
        read_only: metadata.permissions().readonly(),
    }))
}

/// 完整探测 (含 hash) —— 旧 `observe_path` 的等价行为。
///
/// 用于 `document.update` / `document.reload` / `resource.open` /
/// `resource_reconcile_observation` 等需要精确变化检测的路径。
fn observe_path_with_hash(path: &Path) -> io::Result<Option<DiskObservation>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let file_type = metadata.file_type();
    if file_type.is_symlink() || (!file_type.is_dir() && !file_type.is_file()) {
        return Ok(None);
    }
    if file_type.is_dir() {
        return Ok(Some(DiskObservation {
            kind: "directory".to_owned(),
            size: 0,
            modified_at: modified_at(&metadata),
            content_hash: String::new(),
            present: true,
            is_binary: false,
            is_large: false,
            read_only: metadata.permissions().readonly(),
        }));
    }
    let is_large = metadata.len() > MAX_TEXT_BYTES;
    let (content_hash, is_binary) = hash_file(path)?;
    Ok(Some(DiskObservation {
        kind: "file".to_owned(),
        size: metadata.len() as i64,
        modified_at: modified_at(&metadata),
        content_hash,
        present: true,
        is_binary,
        is_large,
        read_only: metadata.permissions().readonly(),
    }))
}

/// 读取小型文本文件一次,同时生成磁盘观察结果和编辑器内容。
///
/// `editor.open` / `document.reload` 需要这两个结果。把 hash、UTF-8/binary
/// 判定和文本转换放在同一次字节读取中,避免先完整 hash 再重复
/// `read_to_string`。
fn read_text_observation(path: &Path) -> io::Result<(DiskObservation, String)> {
    let metadata = fs::symlink_metadata(path)?;
    let file_type = metadata.file_type();
    if !file_type.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }

    let bytes = fs::read(path)?;
    let size = bytes.len() as u64;
    let is_large = size > MAX_TEXT_BYTES;
    let content_hash = hex::encode(Sha256::digest(&bytes));
    let is_binary = is_large
        || bytes.contains(&0)
        || std::str::from_utf8(&bytes).is_err();
    let content = if is_binary {
        String::new()
    } else {
        String::from_utf8(bytes).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not valid UTF-8: {error}", path.display()),
            )
        })?
    };

    Ok((
        DiskObservation {
            kind: "file".to_owned(),
            size: size as i64,
            modified_at: modified_at(&metadata),
            content_hash,
            present: true,
            is_binary,
            is_large,
            read_only: metadata.permissions().readonly(),
        },
        content,
    ))
}

// 旧 API 的兼容 shim —— 调用方需要 hash 时显式用 observe_path_with_hash,
// 仅需要 metadata 时用 observe_path_metadata_only。
// 直接保留 observe_path 名字引用,编译期会逼着把所有调用点都更新过一遍。
#[inline]
fn observe_path(path: &Path) -> io::Result<Option<DiskObservation>> {
    observe_path_with_hash(path)
}

fn capabilities(
    kind: &str,
    present: bool,
    is_binary: bool,
    is_large: bool,
    read_only: bool,
) -> Value {
    json!({
        "readOnly": read_only,
        "binary": is_binary,
        "largeFile": is_large,
        "textEditable": present && kind == "file" && !is_binary && !is_large && !read_only,
        "externalChange": present && kind == "file"
    })
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "target has no parent directory",
        )
    })?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no file name"))?;
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".{file_name}.opencot-tmp-{}-{counter}",
        std::process::id()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_target(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(not(windows))]
fn replace_target(temporary: &Path, target: &Path) -> io::Result<()> {
    fs::rename(temporary, target)
}

#[cfg(windows)]
fn replace_target(temporary: &Path, target: &Path) -> io::Result<()> {
    if !target.exists() {
        return fs::rename(temporary, target);
    }
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};

    #[link(name = "kernel32")]
    extern "system" {
        fn ReplaceFileW(
            replaced_file_name: *const u16,
            replacement_file_name: *const u16,
            backup_file_name: *const u16,
            replace_flags: u32,
            exclude: *mut c_void,
            reserved: *mut c_void,
        ) -> i32;
    }

    let target_wide: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
    let temporary_wide: Vec<u16> = temporary.as_os_str().encode_wide().chain([0]).collect();
    let replaced = unsafe {
        ReplaceFileW(
            target_wide.as_ptr(),
            temporary_wide.as_ptr(),
            ptr::null(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if replaced == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn workspace_row(
    state: &HostState,
    workspace_id: &WorkspaceId,
) -> Result<(String, PathBuf), Value> {
    let row: (String, PathBuf) = state
        .runtime
        .query_row(
            "SELECT id, root_path FROM workspaces WHERE id=?1",
            params![workspace_id.as_str()],
            |row| Ok((row.get(0)?, PathBuf::from(row.get::<_, String>(1)?))),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("workspace {} not found", workspace_id)).unwrap_err())?;
    check_registration(&state.runtime, &row.0, &row.1)?;
    Ok(row)
}

fn resource_path(state: &HostState, resource: &ResourceState) -> Result<(PathBuf, PathBuf), Value> {
    let (_, root) = workspace_row(state, &WorkspaceId::new(resource.workspace_id.clone()))?;
    let raw_path = path_from_uri(&resource.uri)?;
    let path = normalize_path(&raw_path)?;
    if !is_inside(&root, &path) {
        return Err(invalid("resource URI must be inside the workspace").unwrap_err());
    }
    Ok((root, path))
}

fn resource_row(state: &HostState, resource_id: &ResourceId) -> Result<ResourceState, Value> {
    state
        .runtime
        .query_row(
            "SELECT id, workspace_id, uri, kind, name, relative_path, size, modified_at,
                    content_hash, present, is_binary, is_large
             FROM resources WHERE id=?1",
            params![resource_id.as_str()],
            |row| {
                Ok(ResourceState {
                    id: row.get(0)?,
                    workspace_id: row.get(1)?,
                    uri: row.get(2)?,
                    kind: row.get(3)?,
                    name: row.get(4)?,
                    relative_path: row.get(5)?,
                    size: row.get(6)?,
                    modified_at: row.get(7)?,
                    content_hash: row.get(8)?,
                    present: row.get::<_, i64>(9)? == 1,
                    is_binary: row.get::<_, i64>(10)? == 1,
                    is_large: row.get::<_, i64>(11)? == 1,
                })
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("resource {} not found", resource_id)).unwrap_err())
}

fn resource_json(resource: &ResourceState, read_only: bool) -> Value {
    json!({
        "id": resource.id,
        "workspaceId": resource.workspace_id,
        "uri": resource.uri,
        "kind": resource.kind,
        "name": resource.name,
        "relativePath": resource.relative_path,
        "size": resource.size,
        "modifiedAt": resource.modified_at,
        "exists": resource.present,
        "contentHash": if resource.content_hash.is_empty() {
            Value::Null
        } else {
            Value::String(resource.content_hash.clone())
        },
        "capabilities": capabilities(
            &resource.kind,
            resource.present,
            resource.is_binary,
            resource.is_large,
            read_only,
        )
    })
}

fn upsert_resource(state: &mut HostState, resource: &ResourceState) -> Result<(), Value> {
    state
        .runtime
        .execute(
            "INSERT INTO resources
                (id,workspace_id,uri,kind,name,relative_path,size,modified_at,content_hash,present,is_binary,is_large,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13)
             ON CONFLICT(id) DO UPDATE SET kind=excluded.kind,name=excluded.name,
                relative_path=excluded.relative_path,size=excluded.size,modified_at=excluded.modified_at,
                content_hash=excluded.content_hash,present=excluded.present,is_binary=excluded.is_binary,
                is_large=excluded.is_large,updated_at=excluded.updated_at",
            params![
                resource.id,
                resource.workspace_id,
                resource.uri,
                resource.kind,
                resource.name,
                resource.relative_path,
                resource.size,
                resource.modified_at,
                resource.content_hash,
                resource.present as i64,
                resource.is_binary as i64,
                resource.is_large as i64,
                now_ms(),
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(())
}

fn workspace_open(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: WorkspaceOpen = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid workspace.open params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let root = normalize_path(Path::new(&input.root_path))?;
    if !root.is_dir() {
        return invalid("rootPath must be a directory");
    }
    let now = now_ms();
    let name = input
        .name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            root.file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("Workspace")
                .to_owned()
        });
    let root_path = root.to_string_lossy().into_owned();
    let requested_workspace_id = input.workspace_id.map(|id| id.into_inner());
    if let Some(workspace_id) = requested_workspace_id.as_deref() {
        let existing_by_id = state
            .runtime
            .query_row(
                "SELECT id, root_path FROM workspaces WHERE id=?1",
                params![workspace_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| storage(error).unwrap_err())?;

        if let Some((existing_id, existing_root)) = existing_by_id.as_ref() {
            if existing_root != &root_path {
                return conflict_with_details(
                    format!("workspace {existing_id} is already bound to a different root path"),
                    json!({
                        "workspaceId": existing_id,
                        "rootPath": existing_root,
                        "requestedRootPath": root_path,
                    }),
                );
            }
        }
    }

    let existing_by_root = state
        .runtime
        .query_row(
            "SELECT id, root_path FROM workspaces WHERE root_path=?1",
            params![root_path],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?;

    let _lock = registration_lock(&root)?;
    let metadata = read_metadata(&root)?;
    // A pre-registration workspace is upgraded only by a database already
    // tracking its canonical path. A foreign client knowing its old id is
    // insufficient evidence of ownership.
    if existing_by_root.is_none() && metadata.get("id").is_some() {
        return Err(registration_conflict());
    }
    // A requested id is a hint on first open. Inside the owning database
    // the canonical root keeps its existing id, including across renames.
    let workspace_id = existing_by_root
        .as_ref()
        .map(|(id, _)| id.clone())
        .or(requested_workspace_id)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if metadata.get("id").is_some_and(|v| v != &workspace_id) {
        return Err(registration_conflict());
    }
    let tx = state
        .runtime
        .transaction()
        .map_err(|e| storage(e).unwrap_err())?;
    let claim: Option<String> = tx
        .query_row(
            "SELECT registration_id FROM workspace_claims WHERE workspace_id=?1",
            [&workspace_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage(e).unwrap_err())?;
    let registration = match (claim, metadata.get("registrationId")) {
        (Some(own), Some(on_disk)) if on_disk == &own && existing_by_root.is_some() => own,
        // Recovery after the database commit but before the metadata rename.
        (Some(own), None) if existing_by_root.is_some() => own,
        (None, None) => Uuid::new_v4().to_string(),
        _ => return Err(registration_conflict()),
    };
    if existing_by_root.is_some() {
        tx.execute(
            "UPDATE workspaces SET name=?1, updated_at=?2 WHERE id=?3",
            params![name, now, workspace_id],
        )
        .map_err(|e| storage(e).unwrap_err())?;
    } else {
        tx.execute(
            "INSERT INTO workspaces (id,name,root_path,created_at,updated_at)
            VALUES (?1,?2,?3,?4,?4)",
            params![workspace_id, name, root_path, now],
        )
        .map_err(|_| registration_conflict())?;
    }
    tx.execute(
        "INSERT INTO workspace_claims(workspace_id,registration_id) VALUES (?1,?2)
                ON CONFLICT(workspace_id) DO NOTHING",
        params![workspace_id, registration],
    )
    .map_err(|e| storage(e).unwrap_err())?;
    crate::agents::identity::migrate(&tx, &workspace_id, &root)
        .map_err(|e| storage(e).unwrap_err())?;
    // Persist the claim before publishing its token. The sibling lock is
    // held through both operations so a failed write can be retried.
    tx.commit().map_err(|e| storage(e).unwrap_err())?;
    ensure_workspace_metadata(&root, &workspace_id, &name, now, &registration, metadata)?;
    Ok(json!({"workspace": {
        "id": workspace_id, "name": name, "rootPath": root_path, "uri": file_uri(&root)
    }}))
}

fn workspace_list(state: &HostState) -> Result<Value, Value> {
    let mut stmt = state
        .runtime
        .prepare(
            "SELECT w.id,w.name,w.root_path FROM workspaces w JOIN workspace_claims c
         ON c.workspace_id=w.id ORDER BY w.updated_at DESC, w.id",
        )
        .map_err(|e| storage(e).unwrap_err())?;
    let rows = stmt
        .query_map([], |row| {
            let path: String = row.get(2)?;
            Ok(
                json!({"id":row.get::<_,String>(0)?, "name":row.get::<_,String>(1)?,
                  "rootPath":path, "uri":file_uri(Path::new(&path))}),
            )
        })
        .map_err(|e| storage(e).unwrap_err())?;
    let workspaces = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| storage(e).unwrap_err())?;
    Ok(json!({"workspaces":workspaces}))
}

fn resource_list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: ResourceList = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid resource.list params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let workspace_id = input.workspace_id;
    let (_, root) = workspace_row(state, &workspace_id)?;
    let base = if let Some(relative) = input
        .relative_path
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        let candidate = normalize_path(&root.join(relative))?;
        if !is_inside(&root, &candidate) || !candidate.is_dir() {
            return invalid("relativePath must point inside the workspace directory");
        }
        candidate
    } else {
        root.clone()
    };
    // 目录浏览是瞬时查询:只读取当前目录,不把可见项写入资源状态表。
    // 资源只有在打开、编辑或 reconcile 时才需要进入 SQLite。
    let entries: Vec<_> = fs::read_dir(&base)
        .map_err(|error| storage(error).unwrap_err())?
        .filter_map(|entry| entry.ok())
        .filter(|entry| !is_opencot_internal_path(&entry.path(), &root))
        .collect();
    // 收集 (observation, resource) 对,仅用于构造返回 JSON。
    let pairs: Vec<(DiskObservation, ResourceState)> = entries
        .iter()
        .filter_map(|entry| {
            let observation = observe_path_metadata_only(&entry.path()).ok().flatten()?;
            let uri = file_uri(&entry.path());
            let relative_path = entry
                .path()
                .strip_prefix(&root)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            let id = stable_id("resource", &format!("{}:{uri}", workspace_id));
            let resource = ResourceState {
                id,
                workspace_id: workspace_id.to_string(),
                uri,
                kind: observation.kind.clone(),
                name: entry.file_name().to_string_lossy().into_owned(),
                relative_path,
                size: observation.size,
                modified_at: observation.modified_at,
                content_hash: observation.content_hash.clone(),
                present: observation.present,
                is_binary: observation.is_binary,
                is_large: observation.is_large,
            };
            Some((observation, resource))
        })
        .collect();

    let mut resources: Vec<Value> = pairs
        .iter()
        .map(|(observation, resource)| resource_json(resource, observation.read_only))
        .collect();
    resources.sort_by(|left, right| {
        let left_dir = left["kind"] == "directory";
        let right_dir = right["kind"] == "directory";
        let left_name = left["name"].as_str().unwrap_or_default();
        let right_name = right["name"].as_str().unwrap_or_default();
        right_dir
            .cmp(&left_dir)
            .then_with(|| left_name.cmp(right_name))
    });
    Ok(json!({
        "workspaceId": workspace_id,
        "relativePath": input.relative_path.unwrap_or_default(),
        "resources": resources
    }))
}

fn resource_open(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: ResourceOpen = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid resource.open params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let (workspace_key, root) = workspace_row(state, &input.workspace_id)?;
    let resource = if let Some(resource_id) = input.resource_id {
        resource_row(state, &resource_id)?
    } else {
        let uri = input.uri.unwrap();
        let path = normalize_path(&path_from_uri(&uri)?)?;
        if !is_inside(&root, &path) {
            return invalid("resource URI must be inside the workspace");
        }
        let observation = observe_path_metadata_only(&path)
            .map_err(|error| storage(error).unwrap_err())?
            .ok_or_else(|| not_found(format!("resource {} is missing", uri)).unwrap_err())?;
        let resource = resource_from_path(&workspace_key, &root, &path, observation)?;
        // Only the resource explicitly opened by the user becomes durable state.
        upsert_resource(state, &resource)?;
        resource
    };
    if resource.workspace_id != workspace_key {
        return invalid("resource does not belong to workspace");
    }
    let (_, path) = resource_path(state, &resource)?;
    let read_only = fs::symlink_metadata(path)
        .ok()
        .map(|metadata| metadata.permissions().readonly())
        .unwrap_or(false);
    Ok(json!({ "resource": resource_json(&resource, read_only) }))
}

pub(crate) fn document_record(state: &HostState, document_id: &DocumentId) -> Result<Value, Value> {
    state
        .runtime
        .query_row(
            "SELECT id,resource_id,content,version,language_id,dirty,updated_at,content_hash,
                    observed_content_hash,observed_modified_at,observed_size,external_change
             FROM documents WHERE id=?1",
            params![document_id.as_str()],
            |row| {
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "resourceId": row.get::<_, String>(1)?,
                    "content": row.get::<_, String>(2)?,
                    "version": row.get::<_, i64>(3)?,
                    "languageId": row.get::<_, String>(4)?,
                    "dirty": row.get::<_, i64>(5)? == 1,
                    "updatedAt": row.get::<_, i64>(6)?,
                    "contentHash": row.get::<_, String>(7)?,
                    "observedContentHash": row.get::<_, String>(8)?,
                    "observedModifiedAt": row.get::<_, i64>(9)?,
                    "observedSize": row.get::<_, i64>(10)?,
                    "externalChange": row.get::<_, String>(11)?
                }))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("document {} not found", document_id)).unwrap_err())
}

fn document_read(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: DocumentRead = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid document.read params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    Ok(json!({ "document": document_record(state, &input.document_id)? }))
}

pub(crate) fn document_update(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: DocumentUpdate = serde_json::from_value(params.clone()).map_err(|error| {
        invalid(format!("invalid document.update params: {error}")).unwrap_err()
    })?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    if input.content.len() as u64 > MAX_TEXT_BYTES {
        return resource_too_large("document content exceeds the text editor limit");
    }
    let updated = state
        .runtime
        .execute(
            "UPDATE documents SET content=?2,dirty=1,updated_at=?3 WHERE id=?1",
            params![input.document_id.as_str(), input.content, now_ms()],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    if updated == 0 {
        return not_found(format!("document {} not found", input.document_id));
    }
    Ok(json!({ "document": document_record(state, &input.document_id)? }))
}

fn document_reload(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: DocumentReload = serde_json::from_value(params.clone()).map_err(|error| {
        invalid(format!("invalid document.reload params: {error}")).unwrap_err()
    })?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let (resource_id, current_version, current_hash): (String, i64, String) = state
        .runtime
        .query_row(
            "SELECT resource_id,version,content_hash FROM documents WHERE id=?1",
            params![input.document_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| {
            not_found(format!("document {} not found", input.document_id)).unwrap_err()
        })?;
    let resource = resource_row(state, &ResourceId::new(resource_id))?;
    let (_, path) = resource_path(state, &resource)?;
    let metadata_observation = observe_path_metadata_only(&path)
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("resource {} is missing", resource.id)).unwrap_err())?;
    if metadata_observation.kind != "file" {
        return invalid("document resource is not a file");
    }
    if metadata_observation.is_binary || metadata_observation.is_large {
        return unsupported("resource is binary or too large for the text editor");
    }
    let (observation, content) = read_text_observation(&path)
        .map_err(|error| storage(error).unwrap_err())?;
    if observation.is_binary || observation.is_large {
        return unsupported("resource is binary or too large for the text editor");
    }
    let next_version = if current_hash == observation.content_hash {
        current_version
    } else {
        current_version + 1
    };
    let transaction = state
        .runtime
        .transaction()
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .execute(
            "UPDATE resources SET kind=?2,size=?3,modified_at=?4,content_hash=?5,present=1,is_binary=?6,is_large=?7,updated_at=?8 WHERE id=?1",
            params![
                resource.id,
                observation.kind,
                observation.size,
                observation.modified_at,
                observation.content_hash,
                observation.is_binary as i64,
                observation.is_large as i64,
                now_ms()
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .execute(
            "UPDATE documents SET content=?2,version=?3,dirty=0,updated_at=?4,
                    content_hash=?5,observed_content_hash=?5,observed_modified_at=?6,
                    observed_size=?7,external_change='none' WHERE id=?1",
            params![
                input.document_id.as_str(),
                content,
                next_version,
                now_ms(),
                observation.content_hash,
                observation.modified_at,
                observation.size,
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .commit()
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({ "document": document_record(state, &input.document_id)? }))
}

fn document_write(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: DocumentWrite = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid document.write params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    if input.content.len() as u64 > MAX_TEXT_BYTES {
        return resource_too_large("document content exceeds the text editor limit");
    }
    let (resource_id, current_version, observed_content_hash): (String, i64, String) = state
        .runtime
        .query_row(
            "SELECT resource_id,version,observed_content_hash FROM documents WHERE id=?1",
            params![input.document_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| {
            not_found(format!("document {} not found", input.document_id)).unwrap_err()
        })?;
    if current_version != input.expected_version {
        return conflict(
            format!(
                "document version is {}, expected {}",
                current_version, input.expected_version
            ),
            current_version,
        );
    }
    let resource = resource_row(state, &ResourceId::new(resource_id))?;
    let (_, path) = resource_path(state, &resource)?;
    let observation_before = observe_path(&path)
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| {
            conflict_with_details(
                "document resource is no longer a regular file",
                json!({ "state": "missing-or-unsupported" }),
            )
            .unwrap_err()
        })?;
    if observation_before.kind != "file" {
        return conflict_with_details(
            "document resource is no longer a regular file",
            json!({ "state": "missing-or-unsupported" }),
        );
    }
    if observation_before.content_hash != observed_content_hash {
        return conflict_with_details(
            "document changed on disk since it was last observed",
            json!({
                "state": "external-change",
                "expectedContentHash": observed_content_hash,
                "actualContentHash": observation_before.content_hash,
                "actualModifiedAt": observation_before.modified_at,
                "actualSize": observation_before.size
            }),
        );
    }
    if observation_before.is_binary || observation_before.is_large {
        return unsupported("resource is binary or too large for the text editor");
    }
    if observation_before.read_only {
        return invalid("resource is read-only");
    }
    atomic_write_bytes(&path, input.content.as_bytes())
        .map_err(|error| storage(error).unwrap_err())?;
    let observation = observe_path(&path)
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| storage("document disappeared after atomic write").unwrap_err())?;
    let next_version = current_version + 1;
    let transaction = state
        .runtime
        .transaction()
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .execute(
            "UPDATE resources SET kind=?2,size=?3,modified_at=?4,content_hash=?5,present=1,is_binary=?6,is_large=?7,updated_at=?8 WHERE id=?1",
            params![
                resource.id,
                observation.kind,
                observation.size,
                observation.modified_at,
                observation.content_hash,
                observation.is_binary as i64,
                observation.is_large as i64,
                now_ms()
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .execute(
            "UPDATE documents SET content=?2,version=?3,dirty=0,updated_at=?4,
                    content_hash=?5,observed_content_hash=?5,observed_modified_at=?6,
                    observed_size=?7,external_change='none' WHERE id=?1",
            params![
                input.document_id.as_str(),
                input.content,
                next_version,
                now_ms(),
                observation.content_hash,
                observation.modified_at,
                observation.size,
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    transaction
        .commit()
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(json!({ "document": document_record(state, &input.document_id)? }))
}

fn language_id(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| match value {
            "ts" | "tsx" => "typescript",
            "js" | "jsx" => "javascript",
            "rs" => "rust",
            "json" => "json",
            "md" => "markdown",
            "css" => "css",
            "html" => "html",
            other => other,
        })
        .unwrap_or("plaintext")
        .to_owned()
}

fn default_editor_view_state() -> Value {
    json!({
        "cursor": { "line": 1, "column": 1 },
        "selection": {
            "startLine": 1,
            "startColumn": 1,
            "endLine": 1,
            "endColumn": 1
        },
        "scrollTop": 0,
        "scrollLeft": 0
    })
}

fn editor_view_state(selection_json: &str) -> (Value, Value) {
    let stored = serde_json::from_str::<Value>(selection_json).unwrap_or_else(|_| json!({}));
    let view_state = stored
        .get("viewState")
        .filter(|value| value.is_object())
        .cloned()
        .or_else(|| {
            if stored.get("cursor").is_some() {
                Some(stored.clone())
            } else {
                None
            }
        })
        .unwrap_or_else(default_editor_view_state);
    let selection = stored
        .get("selection")
        .filter(|value| value.is_object())
        .cloned()
        .or_else(|| view_state.get("selection").cloned())
        .unwrap_or_else(|| json!({}));
    (selection, view_state)
}

fn editor_json(state: &HostState, editor_id: &EditorId) -> Result<Value, Value> {
    let (workspace_id, resource_id, document_id, language, selection_json):
        (String, String, String, String, String) = state
        .runtime
        .query_row(
            "SELECT workspace_id,resource_id,document_id,language_id,selection_json
             FROM editors WHERE id=?1",
            params![editor_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("editor {} not found", editor_id)).unwrap_err())?;
    let resource = resource_row(state, &ResourceId::new(resource_id.clone()))?;
    let document = document_record(state, &DocumentId::new(document_id.clone()))?;
    let (_, path) = resource_path(state, &resource)?;
    let read_only = fs::symlink_metadata(path)
        .ok()
        .map(|metadata| metadata.permissions().readonly())
        .unwrap_or(false);
    let (selection, view_state) = editor_view_state(&selection_json);
    let dirty = document.get("dirty").and_then(Value::as_bool).unwrap_or(false);
    Ok(json!({
        "id": editor_id,
        "workspaceId": workspace_id,
        "resourceId": resource.id,
        "documentId": document_id,
        "editorType": "text",
        "languageId": language,
        "title": resource.name,
        "dirty": dirty,
        "saving": false,
        "capabilities": {
            "readonly": read_only,
            "untitled": false,
            "singleton": true,
            "canSplit": true,
            "scratchpad": false,
            "forceReveal": true
        },
        "selection": selection,
        "viewState": view_state
    }))
}

fn editor_get(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: EditorGet = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid editor.get params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    Ok(json!({ "editor": editor_json(state, &input.editor_id)? }))
}

fn editor_list(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: EditorList = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid editor.list params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let editor_ids: Vec<String> = {
        let mut statement = state
            .runtime
            .prepare("SELECT id FROM editors WHERE workspace_id=?1 ORDER BY updated_at ASC")
            .map_err(|error| storage(error).unwrap_err())?;
        let rows = statement
            .query_map(params![input.workspace_id.as_str()], |row| row.get(0))
            .map_err(|error| storage(error).unwrap_err())?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|error| storage(error).unwrap_err())?;
        rows
    };
    let editors = editor_ids
        .iter()
        .map(|id| editor_json(state, &EditorId::new(id.clone())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "workspaceId": input.workspace_id, "editors": editors }))
}

fn editor_update_view_state(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: EditorUpdateViewState = serde_json::from_value(params.clone()).map_err(|error| {
        invalid(format!("invalid editor.updateViewState params: {error}")).unwrap_err()
    })?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let selection = input
        .view_state
        .get("selection")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let stored = json!({ "selection": selection, "viewState": input.view_state });
    let updated = state
        .runtime
        .execute(
            "UPDATE editors SET selection_json=?2,updated_at=?3 WHERE id=?1",
            params![input.editor_id.as_str(), stored.to_string(), now_ms()],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    if updated == 0 {
        return not_found(format!("editor {} not found", input.editor_id));
    }
    Ok(json!({ "editor": editor_json(state, &input.editor_id)? }))
}

fn editor_open(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: EditorOpen = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid editor.open params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let resource = resource_row(state, &input.resource_id)?;
    if resource.workspace_id != input.workspace_id.as_str() {
        return invalid("resource does not belong to workspace");
    }
    if resource.kind != "file" {
        return invalid("only file resources can be opened in an editor");
    }
    let (_, path) = resource_path(state, &resource)?;
    let metadata_observation = observe_path_metadata_only(&path)
        .map_err(|error| storage(error).unwrap_err())?
        .ok_or_else(|| not_found(format!("resource {} is missing", resource.id)).unwrap_err())?;
    if metadata_observation.is_binary || metadata_observation.is_large {
        return unsupported("resource is binary or too large for the text editor");
    }
    let (observation, content) = read_text_observation(&path)
        .map_err(|error| storage(error).unwrap_err())?;
    if observation.is_binary || observation.is_large {
        return unsupported("resource is binary or too large for the text editor");
    }
    state
        .runtime
        .execute(
            "UPDATE resources SET kind=?2,size=?3,modified_at=?4,content_hash=?5,
                    present=1,is_binary=?6,is_large=?7,updated_at=?8 WHERE id=?1",
            params![
                resource.id,
                observation.kind,
                observation.size,
                observation.modified_at,
                observation.content_hash,
                observation.is_binary as i64,
                observation.is_large as i64,
                now_ms(),
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    let document_id = stable_id("document", &resource.id);
    let editor_id = stable_id("editor", &format!("{}:{}", input.workspace_id, resource.id));
    let language = language_id(&resource.relative_path);
    let now = now_ms();
    let existing_document = state
        .runtime
        .query_row(
            "SELECT version,dirty,observed_content_hash FROM documents WHERE resource_id=?1",
            params![resource.id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)? == 1,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?;
    match existing_document {
        None => {
            state
                .runtime
                .execute(
                    "INSERT INTO documents
                        (id,resource_id,content,version,language_id,dirty,updated_at,content_hash,
                         observed_content_hash,observed_modified_at,observed_size,external_change)
                     VALUES (?1,?2,?3,1,?4,0,?5,?6,?6,?7,?8,'none')",
                    params![
                        document_id,
                        resource.id,
                        content,
                        language,
                        now,
                        observation.content_hash,
                        observation.modified_at,
                        observation.size,
                    ],
                )
                .map_err(|error| storage(error).unwrap_err())?;
        }
        Some((version, dirty, observed_hash)) if !dirty => {
            let next_version = if observed_hash == observation.content_hash {
                version
            } else {
                version + 1
            };
            state
                .runtime
                .execute(
                    "UPDATE documents SET content=?2,version=?3,language_id=?4,dirty=0,
                            updated_at=?5,content_hash=?6,observed_content_hash=?6,
                            observed_modified_at=?7,observed_size=?8,external_change='none'
                     WHERE resource_id=?1",
                    params![
                        resource.id,
                        content,
                        next_version,
                        language,
                        now,
                        observation.content_hash,
                        observation.modified_at,
                        observation.size,
                    ],
                )
                .map_err(|error| storage(error).unwrap_err())?;
        }
        Some(_) => {
            state
                .runtime
                .execute(
                    "UPDATE documents SET language_id=?2,updated_at=?3 WHERE resource_id=?1",
                    params![resource.id, language, now],
                )
                .map_err(|error| storage(error).unwrap_err())?;
        }
    }
    state
        .runtime
        .execute(
            "INSERT INTO editors (id,workspace_id,resource_id,document_id,language_id,selection_json,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,'{}',?6,?6)
             ON CONFLICT(workspace_id,resource_id) DO UPDATE SET updated_at=excluded.updated_at",
            params![
                editor_id,
                resource.workspace_id,
                resource.id,
                document_id,
                language,
                now
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    let editor = editor_json(state, &EditorId::new(editor_id.clone()))?;
    let document = document_record(state, &DocumentId::new(document_id.clone()))?;
    Ok(json!({
        "editor": editor,
        "document": document
    }))
}

fn resource_event(
    resource: &ResourceState,
    event_type: &str,
    document_id: Option<&str>,
    details: Value,
) -> Value {
    json!({
        "type": event_type,
        "workspaceId": resource.workspace_id,
        "resourceId": resource.id,
        "documentId": document_id,
        "details": details,
        "resource": resource_json(resource, false)
    })
}

fn collect_workspace_paths(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut directories = vec![root.to_path_buf()];
    let mut paths = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if is_opencot_internal_path(&path, root) {
                continue;
            }
            if file_type.is_dir() {
                directories.push(path.clone());
            }
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn resource_from_path(
    workspace_id: &str,
    root: &Path,
    path: &Path,
    observation: DiskObservation,
) -> Result<ResourceState, Value> {
    let uri = file_uri(path);
    let relative_path = path
        .strip_prefix(root)
        .map_err(|error| storage(error).unwrap_err())?
        .to_string_lossy()
        .replace('\\', "/");
    Ok(ResourceState {
        id: stable_id("resource", &format!("{}:{uri}", workspace_id)),
        workspace_id: workspace_id.to_owned(),
        uri,
        kind: observation.kind,
        name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned(),
        relative_path,
        size: observation.size,
        modified_at: observation.modified_at,
        content_hash: observation.content_hash,
        present: observation.present,
        is_binary: observation.is_binary,
        is_large: observation.is_large,
    })
}

fn resource_changed(previous: &ResourceState, current: &ResourceState) -> bool {
    // 任一侧没有 hash 时,只使用 size / mtime / 类型字段判断变化。
    // 这是 resource.list / metadata-only reconcile 的零内容读取占位状态。
    let hash_known =
        !previous.content_hash.is_empty() && !current.content_hash.is_empty();
    let size_or_mtime_changed =
        previous.size != current.size || previous.modified_at != current.modified_at;
    if size_or_mtime_changed {
        return true;
    }
    if !hash_known {
        // 旧 entry 没有 hash(纯 list 占位),尺寸/mtime 也一致 → 没变。
        // 但其它字段(binary / large / present)不一致可能仍说明状态变了。
        return previous.kind != current.kind
            || previous.present != current.present
            || previous.is_binary != current.is_binary
            || previous.is_large != current.is_large;
    }
    previous.kind != current.kind
        || previous.content_hash != current.content_hash
        || previous.present != current.present
        || previous.is_binary != current.is_binary
        || previous.is_large != current.is_large
}

fn resource_has_document(state: &HostState, resource_id: &str) -> Result<bool, Value> {
    state
        .runtime
        .query_row(
            "SELECT 1 FROM documents WHERE resource_id=?1 LIMIT 1",
            params![resource_id],
            |_row| Ok(()),
        )
        .optional()
        .map(|value| value.is_some())
        .map_err(|error| storage(error).unwrap_err())
}

fn reconcile_document(
    state: &mut HostState,
    resource: &ResourceState,
    observation: &DiskObservation,
) -> Result<Option<Value>, Value> {
    if resource.kind != "file" || !resource.present {
        return Ok(None);
    }
    let document = state
        .runtime
        .query_row(
            "SELECT id,content,version,dirty,content_hash,observed_content_hash,external_change
             FROM documents WHERE resource_id=?1",
            params![resource.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)? == 1,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?;
    let Some((
        document_id,
        _content,
        version,
        dirty,
        _content_hash,
        observed_hash,
        external_change,
    )) = document
    else {
        return Ok(None);
    };

    if observed_hash == observation.content_hash {
        if external_change != "none" {
            state
                .runtime
                .execute(
                    "UPDATE documents SET observed_modified_at=?2,observed_size=?3 WHERE id=?1",
                    params![document_id, observation.modified_at, observation.size],
                )
                .map_err(|error| storage(error).unwrap_err())?;
        }
        return Ok(None);
    }

    if dirty {
        if external_change != "conflict" {
            state
                .runtime
                .execute(
                    "UPDATE documents SET observed_content_hash=?2,observed_modified_at=?3,
                            observed_size=?4,external_change='conflict' WHERE id=?1",
                    params![
                        document_id,
                        observation.content_hash,
                        observation.modified_at,
                        observation.size
                    ],
                )
                .map_err(|error| storage(error).unwrap_err())?;
            return Ok(Some(resource_event(
                resource,
                "document/external-change",
                Some(&document_id),
                json!({
                    "state": "conflict",
                    "dirty": true,
                    "contentHash": observation.content_hash,
                    "modifiedAt": observation.modified_at,
                    "size": observation.size,
                    "version": version
                }),
            )));
        }
        state
            .runtime
            .execute(
                "UPDATE documents SET observed_content_hash=?2,observed_modified_at=?3,
                        observed_size=?4 WHERE id=?1",
                params![
                    document_id,
                    observation.content_hash,
                    observation.modified_at,
                    observation.size
                ],
            )
            .map_err(|error| storage(error).unwrap_err())?;
        return Ok(None);
    }

    if observation.is_binary || observation.is_large {
        state
            .runtime
            .execute(
                "UPDATE documents SET observed_content_hash=?2,observed_modified_at=?3,
                        observed_size=?4,external_change='unsupported' WHERE id=?1",
                params![
                    document_id,
                    observation.content_hash,
                    observation.modified_at,
                    observation.size
                ],
            )
            .map_err(|error| storage(error).unwrap_err())?;
        return Ok(Some(resource_event(
            resource,
            "document/external-change",
            Some(&document_id),
            json!({
                "state": "unsupported",
                "dirty": false,
                "contentHash": observation.content_hash,
                "modifiedAt": observation.modified_at,
                "size": observation.size,
                "version": version
            }),
        )));
    }

    let (_, path) = resource_path(state, resource)?;
    let content = fs::read_to_string(path).map_err(|error| storage(error).unwrap_err())?;
    let next_version = version + 1;
    state
        .runtime
        .execute(
            "UPDATE documents SET content=?2,version=?3,dirty=0,updated_at=?4,
                    content_hash=?5,observed_content_hash=?5,observed_modified_at=?6,
                    observed_size=?7,external_change='none' WHERE id=?1",
            params![
                document_id,
                content,
                next_version,
                now_ms(),
                observation.content_hash,
                observation.modified_at,
                observation.size,
            ],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(Some(resource_event(
        resource,
        "document/external-change",
        Some(&document_id),
        json!({
            "state": "reloaded",
            "dirty": false,
            "contentHash": observation.content_hash,
            "modifiedAt": observation.modified_at,
            "size": observation.size,
            "version": next_version
        }),
    )))
}

fn reconcile_deleted_document(
    state: &mut HostState,
    resource: &ResourceState,
) -> Result<Option<Value>, Value> {
    let document = state
        .runtime
        .query_row(
            "SELECT id,version,dirty,external_change FROM documents WHERE resource_id=?1",
            params![resource.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)? == 1,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|error| storage(error).unwrap_err())?;
    let Some((document_id, version, dirty, external_change)) = document else {
        return Ok(None);
    };
    let state_name = if dirty { "conflict" } else { "deleted" };
    if external_change == state_name {
        return Ok(None);
    }
    state
        .runtime
        .execute(
            "UPDATE documents SET observed_content_hash='',observed_modified_at=0,
                    observed_size=0,external_change=?2 WHERE id=?1",
            params![document_id, state_name],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    Ok(Some(resource_event(
        resource,
        "document/external-change",
        Some(&document_id),
        json!({
            "state": state_name,
            "dirty": dirty,
            "contentHash": Value::Null,
            "modifiedAt": 0,
            "size": 0,
            "version": version
        }),
    )))
}

fn reconcile_workspace(
    state: &mut HostState,
    workspace_id: &str,
    root: &Path,
    opened_only: bool,
) -> Result<Vec<Value>, Value> {
    let known_rows = {
        let query = if opened_only {
            "SELECT id,workspace_id,uri,kind,name,relative_path,size,modified_at,
                    content_hash,present,is_binary,is_large
             FROM resources
             WHERE workspace_id=?1
               AND EXISTS (SELECT 1 FROM documents WHERE documents.resource_id=resources.id)"
        } else {
            "SELECT id,workspace_id,uri,kind,name,relative_path,size,modified_at,
                    content_hash,present,is_binary,is_large
             FROM resources WHERE workspace_id=?1"
        };
        let mut statement = state
            .runtime
            .prepare(query)
            .map_err(|error| storage(error).unwrap_err())?;
        let rows = statement
            .query_map(params![workspace_id], |row| {
                Ok(ResourceState {
                    id: row.get(0)?,
                    workspace_id: row.get(1)?,
                    uri: row.get(2)?,
                    kind: row.get(3)?,
                    name: row.get(4)?,
                    relative_path: row.get(5)?,
                    size: row.get(6)?,
                    modified_at: row.get(7)?,
                    content_hash: row.get(8)?,
                    present: row.get::<_, i64>(9)? == 1,
                    is_binary: row.get::<_, i64>(10)? == 1,
                    is_large: row.get::<_, i64>(11)? == 1,
                })
            })
            .map_err(|error| storage(error).unwrap_err())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| storage(error).unwrap_err())?;
        rows
    };
    let mut known = known_rows
        .into_iter()
        .map(|resource| (resource.id.clone(), resource))
        .collect::<BTreeMap<_, _>>();
    let paths = if opened_only {
        known
            .values()
            .map(|resource| {
                resource_path(state, resource)
                    .map(|(_, path)| path)
            })
            .collect::<Result<Vec<_>, Value>>()?
    } else {
        collect_workspace_paths(root).map_err(|error| storage(error).unwrap_err())?
    };
    let mut events = Vec::new();
    for path in paths {
        let Some(metadata_observation) =
            observe_path_metadata_only(&path).map_err(|error| storage(error).unwrap_err())?
        else {
            continue;
        };
        let metadata_resource =
            resource_from_path(workspace_id, root, &path, metadata_observation.clone())?;
        let previous = known.remove(&metadata_resource.id);
        let was_present = previous.as_ref().is_some_and(|item| item.present);
        let metadata_changed = previous
            .as_ref()
            .is_some_and(|item| resource_changed(item, &metadata_resource));
        let has_document =
            opened_only || resource_has_document(state, &metadata_resource.id)?;
        let previous_hash_empty = previous
            .as_ref()
            .is_some_and(|item| item.content_hash.is_empty());
        let should_reconcile_document =
            has_document && (previous.is_none() || metadata_changed || previous_hash_empty);
        let should_hash = metadata_observation.kind == "file"
            && !metadata_observation.is_binary
            && !metadata_observation.is_large
            && (should_reconcile_document
                || (metadata_changed
                    && previous
                        .as_ref()
                        .is_some_and(|item| !item.content_hash.is_empty())));
        let observation = if should_hash {
            observe_path_with_hash(&path)
                .map_err(|error| storage(error).unwrap_err())?
                .unwrap_or(metadata_observation.clone())
        } else {
            metadata_observation
        };
        let resource = resource_from_path(workspace_id, root, &path, observation.clone())?;
        let was_changed = previous
            .as_ref()
            .is_some_and(|item| resource_changed(item, &resource));
        upsert_resource(state, &resource)?;
        if previous.is_none() || !was_present {
            events.push(resource_event(
                &resource,
                "resource/created",
                None,
                json!({"reason": "disk-observed"}),
            ));
        } else if was_changed {
            events.push(resource_event(
                &resource,
                "resource/changed",
                None,
                json!({"reason": "disk-observed"}),
            ));
        }
        if should_reconcile_document {
            if let Some(document_event) = reconcile_document(state, &resource, &observation)? {
                events.push(document_event);
            }
        }
    }
    for (_, previous) in known {
        if !previous.present {
            continue;
        }
        let mut deleted = previous.clone();
        deleted.present = false;
        deleted.size = 0;
        deleted.modified_at = 0;
        deleted.content_hash.clear();
        upsert_resource(state, &deleted)?;
        events.push(resource_event(
            &deleted,
            "resource/deleted",
            None,
            json!({"reason": "disk-missing"}),
        ));
        if let Some(document_event) = reconcile_deleted_document(state, &deleted)? {
            events.push(document_event);
        }
    }
    Ok(events)
}

fn resource_reconcile(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: ResourceReconcile = serde_json::from_value(params.clone()).map_err(|error| {
        invalid(format!("invalid resource.reconcile params: {error}")).unwrap_err()
    })?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let workspaces = if let Some(workspace_id) = input.workspace_id.as_ref() {
        let (_, root) = workspace_row(state, workspace_id)?;
        vec![(workspace_id.to_string(), root)]
    } else {
        let mut statement = state
            .runtime
            .prepare("SELECT id,root_path FROM workspaces ORDER BY id")
            .map_err(|error| storage(error).unwrap_err())?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    PathBuf::from(row.get::<_, String>(1)?),
                ))
            })
            .map_err(|error| storage(error).unwrap_err())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| storage(error).unwrap_err())?;
        rows
    };
    let mut events = Vec::new();
    for (workspace_id, root) in workspaces {
        events.extend(reconcile_workspace(
            state,
            &workspace_id,
            &root,
            input.opened_only,
        )?);
    }
    Ok(json!({
        "workspaceId": input.workspace_id,
        "reconciledAt": now_ms(),
        "events": events
    }))
}

fn editor_close(state: &mut HostState, params: &Value) -> Result<Value, Value> {
    let input: EditorClose = serde_json::from_value(params.clone())
        .map_err(|error| invalid(format!("invalid editor.close params: {error}")).unwrap_err())?;
    input
        .validate()
        .map_err(|error| invalid(error).unwrap_err())?;
    let deleted = state
        .runtime
        .execute(
            "DELETE FROM editors WHERE id=?1",
            params![input.editor_id.as_str()],
        )
        .map_err(|error| storage(error).unwrap_err())?;
    if deleted == 0 {
        return not_found(format!("editor {} not found", input.editor_id));
    }
    Ok(json!({ "editorId": input.editor_id, "closed": true }))
}

#[cfg(test)]
mod atomic_write_tests {
    use super::atomic_write_bytes;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn replaces_target_using_same_directory_temporary_file() {
        let directory = tempdir().unwrap();
        let target = directory.path().join("document.txt");
        fs::write(&target, "before").unwrap();

        atomic_write_bytes(&target, b"after").unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "after");
        let temporary_files: Vec<_> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().contains(".opencot-tmp-"))
            .collect();
        assert!(temporary_files.is_empty());
    }

    #[test]
    fn failed_replacement_keeps_existing_target_and_cleans_temporary_file() {
        let directory = tempdir().unwrap();
        let target = directory.path().join("document.txt");
        fs::create_dir(&target).unwrap();

        assert!(atomic_write_bytes(&target, b"must fail").is_err());
        assert!(target.is_dir());
        let temporary_files: Vec<_> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().contains(".opencot-tmp-"))
            .collect();
        assert!(temporary_files.is_empty());
    }
}

#[cfg(test)]
mod text_observation_tests {
    use super::read_text_observation;
    use sha2::{Digest, Sha256};
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn reads_text_content_with_its_observation() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("document.txt");
        let content = "hello from one read\n";
        fs::write(&path, content).unwrap();

        let (observation, loaded) = read_text_observation(&path).unwrap();

        assert_eq!(loaded, content);
        assert_eq!(observation.kind, "file");
        assert!(!observation.is_binary);
        assert!(!observation.is_large);
        assert_eq!(
            observation.content_hash,
            hex::encode(Sha256::digest(content.as_bytes()))
        );
    }
}
