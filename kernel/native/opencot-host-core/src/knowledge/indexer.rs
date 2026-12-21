// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Knowledge source indexing: local folders/files, fetched URLs and pasted
//! text. All indexing is model-free and runs in host-core so it keeps working
//! without the desktop UI.

use super::chunk::{chunk_document, ChunkDraft, DEFAULT_CHUNK_CHARS};
use super::extract;
use super::ocr::{self, OcrRecognizer};
use super::store::{self, now_ms, KnowledgeSettings, SourceRow};
use super::text::{html_title, html_to_text};
use anyhow::{anyhow, Context, Result};
use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_URL_BYTES: u64 = 16 * 1024 * 1024;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".cache",
    ".venv",
    "__pycache__",
    ".opencot",
    ".workbuddy",
    ".codex",
    ".agents",
    ".pi",
];

const TEXT_EXTENSIONS: &[&str] = &[
    "md", "markdown", "txt", "rst", "adoc", "org", "tex", "html", "htm", "xml", "json", "jsonl",
    "yaml", "yml", "toml", "ini", "conf", "csv", "tsv", "log", "rs", "ts", "tsx", "js", "jsx",
    "mjs", "cjs", "py", "go", "java", "kt", "c", "h", "cc", "cpp", "hpp", "cs", "rb", "php", "sh",
    "bash", "zsh", "ps1", "sql", "css", "scss", "vue", "svelte", "graphql", "proto",
];

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
}

fn supported_file(path: &Path) -> bool {
    extension(path)
        .map(|ext| {
            TEXT_EXTENSIONS.contains(&ext.as_str()) || extract::supports_document_or_image(&ext)
        })
        .unwrap_or(false)
}

fn mime_for(extension: &str) -> &'static str {
    match extension {
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "json" | "jsonl" => "application/json",
        "yaml" | "yml" => "text/yaml",
        "csv" | "tsv" => "text/csv",
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "epub" => "application/epub+zip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        other if TEXT_EXTENSIONS.contains(&other) => "text/plain",
        _ => "text/plain",
    }
}

fn title_from_text(path: &Path, text: &str) -> String {
    if extension(path).as_deref() == Some("md") || extension(path).as_deref() == Some("markdown") {
        for line in text.lines().take(20) {
            if let Some(rest) = line.trim().strip_prefix("# ") {
                let title = rest.trim();
                if !title.is_empty() {
                    return title.chars().take(160).collect();
                }
            }
        }
    }
    path.file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("Untitled")
        .to_string()
}

fn text_from_bytes(
    extension: &str,
    bytes: &[u8],
    recognizer: Option<&dyn OcrRecognizer>,
    ocr_enabled: bool,
) -> Result<Option<String>> {
    if extract::is_document_extension(extension) {
        let text = extract::extract_document(
            bytes,
            extension,
            if ocr_enabled { recognizer } else { None },
        )
        .with_context(|| format!("extract {extension} text"))?;
        return Ok(Some(text));
    }
    if extract::is_image_extension(extension) {
        if !ocr_enabled {
            return Ok(None);
        }
        let Some(recognizer) = recognizer else {
            // Images without an OCR backend are skipped, not marked as errors:
            // a folder source may legitimately contain incidental screenshots.
            return Ok(None);
        };
        let text = extract::extract_document(bytes, extension, Some(recognizer))
            .with_context(|| format!("OCR {extension} image"))?;
        return Ok(Some(text));
    }
    let Ok(raw) = String::from_utf8(bytes.to_vec()) else {
        return Ok(None);
    };
    if extension == "html" || extension == "htm" {
        Ok(Some(html_to_text(&raw)))
    } else {
        Ok(Some(raw))
    }
}

fn settings_recognizer(conn: &Connection) -> (KnowledgeSettings, Option<Box<dyn OcrRecognizer>>) {
    let settings = store::get_settings(conn).unwrap_or_default();
    let recognizer = if settings.ocr_enabled {
        ocr::system_recognizer()
    } else {
        None
    };
    (settings, recognizer)
}

struct Progress<'a> {
    source_id: &'a str,
    processed: usize,
    total: usize,
    changed: usize,
    skipped: usize,
    errors: Vec<String>,
    last_flush_ms: i64,
}

impl<'a> Progress<'a> {
    fn new(source_id: &'a str, total: usize) -> Self {
        Self {
            source_id,
            processed: 0,
            total,
            changed: 0,
            skipped: 0,
            errors: Vec::new(),
            last_flush_ms: 0,
        }
    }

    fn value(&self) -> serde_json::Value {
        json!({
            "processed": self.processed,
            "total": self.total,
            "changed": self.changed,
            "skipped": self.skipped,
            "errors": self.errors.iter().take(8).collect::<Vec<_>>(),
        })
    }

    fn flush(&mut self, conn: &Connection, force: bool) -> Result<()> {
        let now = now_ms();
        if force || now - self.last_flush_ms >= 300 {
            store::set_source_status(
                conn,
                self.source_id,
                "indexing",
                Some(&self.value()),
                None,
                false,
            )?;
            self.last_flush_ms = now;
        }
        Ok(())
    }

    fn record_error(&mut self, message: String) {
        if self.errors.len() < 8 {
            self.errors.push(message);
        }
    }
}

fn chunks_for(content: &str) -> Vec<ChunkDraft> {
    chunk_document(content, DEFAULT_CHUNK_CHARS)
}

fn index_local_file(
    conn: &Connection,
    source_id: &str,
    path: &Path,
    progress: &mut Progress<'_>,
    keep: &mut HashSet<String>,
    recognizer: Option<&dyn OcrRecognizer>,
    ocr_enabled: bool,
) {
    let uri = path.to_string_lossy().to_string();
    keep.insert(uri.clone());
    let ext = extension(path).unwrap_or_default();
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            progress.record_error(format!("{uri}: {error}"));
            progress.processed += 1;
            return;
        }
    };
    if metadata.len() > MAX_FILE_BYTES {
        progress.skipped += 1;
        progress.processed += 1;
        return;
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            progress.record_error(format!("{uri}: {error}"));
            progress.processed += 1;
            return;
        }
    };
    let content_hash = sha256_hex(&bytes);
    let existing = store::document_hash(conn, source_id, &uri).ok().flatten();
    if existing.as_deref() == Some(content_hash.as_str()) {
        progress.processed += 1;
        return;
    }
    let text = match text_from_bytes(&ext, &bytes, recognizer, ocr_enabled) {
        Ok(Some(text)) => text,
        Ok(None) => {
            progress.skipped += 1;
            progress.processed += 1;
            return;
        }
        Err(error) => {
            progress.record_error(format!("{uri}: {error}"));
            progress.skipped += 1;
            progress.processed += 1;
            return;
        }
    };
    if text.trim().is_empty() {
        progress.skipped += 1;
        progress.processed += 1;
        return;
    }
    let title = title_from_text(path, &text);
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0);
    let chunks = chunks_for(&text);
    match store::replace_document(
        conn,
        source_id,
        &uri,
        &title,
        Some(mime_for(&ext)),
        &content_hash,
        metadata.len() as i64,
        mtime_ns,
        &chunks,
    ) {
        Ok(_) => progress.changed += 1,
        Err(error) => progress.record_error(format!("{uri}: {error}")),
    }
    progress.processed += 1;
}

fn collect_folder_files(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.is_dir() {
        return Err(anyhow!("folder does not exist: {}", root.display()));
    }
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = std::fs::read_dir(&directory)
            .with_context(|| format!("read directory {}", directory.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                let skip = entry
                    .file_name()
                    .to_str()
                    .map(|name| SKIP_DIRS.contains(&name))
                    .unwrap_or(false);
                if !skip {
                    stack.push(path);
                }
            } else if file_type.is_file() && supported_file(&path) {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn index_folder(conn: &Connection, source: &SourceRow) -> Result<()> {
    let root = PathBuf::from(&source.location);
    let files = collect_folder_files(&root)?;
    let mut progress = Progress::new(&source.id, files.len());
    progress.flush(conn, true)?;
    let (settings, recognizer) = settings_recognizer(conn);
    let mut keep = HashSet::new();
    for path in files {
        index_local_file(
            conn,
            &source.id,
            &path,
            &mut progress,
            &mut keep,
            recognizer.as_deref(),
            settings.ocr_enabled,
        );
        progress.flush(conn, false)?;
    }
    let removed = store::remove_missing_documents(conn, &source.id, &keep)?;
    let mut value = progress.value();
    value["removed"] = json!(removed);
    let error = if progress.errors.is_empty() {
        None
    } else {
        Some(progress.errors.join("; "))
    };
    store::set_source_status(
        conn,
        &source.id,
        "ready",
        Some(&value),
        error.as_deref(),
        true,
    )?;
    Ok(())
}

fn index_file(conn: &Connection, source: &SourceRow) -> Result<()> {
    let path = PathBuf::from(&source.location);
    if !path.is_file() {
        return Err(anyhow!("file does not exist: {}", path.display()));
    }
    let mut progress = Progress::new(&source.id, 1);
    progress.flush(conn, true)?;
    let (settings, recognizer) = settings_recognizer(conn);
    let mut keep = HashSet::new();
    index_local_file(
        conn,
        &source.id,
        &path,
        &mut progress,
        &mut keep,
        recognizer.as_deref(),
        settings.ocr_enabled,
    );
    let removed = store::remove_missing_documents(conn, &source.id, &keep)?;
    let mut value = progress.value();
    value["removed"] = json!(removed);
    let error = if progress.errors.is_empty() {
        None
    } else {
        Some(progress.errors.join("; "))
    };
    store::set_source_status(
        conn,
        &source.id,
        "ready",
        Some(&value),
        error.as_deref(),
        true,
    )?;
    Ok(())
}

fn url_extension(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or(path);
    let (_, ext) = last.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 8 {
        None
    } else {
        Some(ext)
    }
}

fn extension_from_content_type(content_type: &str) -> Option<String> {
    let value = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim();
    if value.ends_with("pdf") {
        return Some("pdf".to_string());
    }
    if value.contains("wordprocessingml") {
        return Some("docx".to_string());
    }
    if value.contains("presentationml") {
        return Some("pptx".to_string());
    }
    if value.contains("spreadsheetml") {
        return Some("xlsx".to_string());
    }
    if value.contains("epub") {
        return Some("epub".to_string());
    }
    for (needle, ext) in [
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/bmp", "bmp"),
        ("image/webp", "webp"),
        ("image/tiff", "tiff"),
    ] {
        if value == needle {
            return Some(ext.to_string());
        }
    }
    None
}

fn index_url(conn: &Connection, source: &SourceRow) -> Result<()> {
    let url = source.location.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(anyhow!("URL source must start with http:// or https://"));
    }
    let mut progress = Progress::new(&source.id, 1);
    progress.flush(conn, true)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("OpenCoT-Knowledge/0.1")
        .build()
        .map_err(|error| anyhow!("could not create URL client: {error}"))?;
    let response = client
        .get(url)
        .send()
        .map_err(|error| anyhow!("fetch failed: {error}"))?;
    if !response.status().is_success() {
        return Err(anyhow!("fetch returned HTTP {}", response.status()));
    }
    if response.content_length().unwrap_or(0) > MAX_URL_BYTES {
        return Err(anyhow!("document exceeds URL size limit"));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let final_url = response.url().to_string();
    let bytes = response
        .bytes()
        .map_err(|error| anyhow!("could not read response: {error}"))?;
    if bytes.len() as u64 > MAX_URL_BYTES {
        return Err(anyhow!("document exceeds URL size limit"));
    }
    let content_hash = sha256_hex(&bytes);
    let existing = store::document_hash(conn, &source.id, &final_url)
        .ok()
        .flatten();
    if existing.as_deref() != Some(content_hash.as_str()) {
        let binary_extension = url_extension(&final_url)
            .or_else(|| extension_from_content_type(&content_type))
            .filter(|ext| extract::supports_document_or_image(ext));
        let (title, text, mime) = if let Some(extension) = binary_extension {
            let (settings, recognizer) = settings_recognizer(conn);
            let recognizer = if settings.ocr_enabled {
                recognizer.as_deref()
            } else {
                None
            };
            let text = if extract::is_image_extension(&extension) && recognizer.is_none() {
                String::new()
            } else {
                extract::extract_document(&bytes, &extension, recognizer)
                    .with_context(|| format!("extract remote {extension} document"))?
            };
            (
                source
                    .config
                    .get("title")
                    .and_then(|value| value.as_str())
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        final_url
                            .rsplit('/')
                            .next()
                            .filter(|value| !value.is_empty())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| final_url.clone()),
                text,
                mime_for(&extension),
            )
        } else {
            let raw = String::from_utf8_lossy(&bytes).to_string();
            let is_html = content_type.contains("html")
                || (content_type.is_empty() && raw.to_ascii_lowercase().contains("<html"));
            if is_html {
                (
                    html_title(&raw).unwrap_or_else(|| final_url.clone()),
                    html_to_text(&raw),
                    "text/html",
                )
            } else {
                (
                    source
                        .config
                        .get("title")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| final_url.clone()),
                    raw,
                    "text/plain",
                )
            }
        };
        if text.trim().is_empty() {
            return Err(anyhow!("fetched document contained no readable text"));
        }
        let chunks = chunks_for(&text);
        store::replace_document(
            conn,
            &source.id,
            &final_url,
            &title,
            Some(mime),
            &content_hash,
            bytes.len() as i64,
            0,
            &chunks,
        )?;
        progress.changed = 1;
    }
    // Remove a previously indexed redirect/original URL if the final URL moved.
    let mut keep = HashSet::new();
    keep.insert(final_url);
    let removed = store::remove_missing_documents(conn, &source.id, &keep)?;
    progress.processed = 1;
    let mut value = progress.value();
    value["removed"] = json!(removed);
    store::set_source_status(conn, &source.id, "ready", Some(&value), None, true)?;
    Ok(())
}

fn index_text(conn: &Connection, source: &SourceRow) -> Result<()> {
    let mut progress = Progress::new(&source.id, 1);
    progress.flush(conn, true)?;
    let body = source
        .config
        .get("content")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if body.trim().is_empty() {
        return Err(anyhow!("text source has no content"));
    }
    let title = source
        .config
        .get("title")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| source.label.clone());
    let uri = format!("text://{}", source.id);
    let content_hash = sha256_hex(body.as_bytes());
    let existing = store::document_hash(conn, &source.id, &uri).ok().flatten();
    if existing.as_deref() != Some(content_hash.as_str()) {
        let chunks = chunks_for(body);
        store::replace_document(
            conn,
            &source.id,
            &uri,
            &title,
            Some("text/plain"),
            &content_hash,
            body.len() as i64,
            0,
            &chunks,
        )?;
        progress.changed = 1;
    }
    let mut keep = HashSet::new();
    keep.insert(uri);
    let removed = store::remove_missing_documents(conn, &source.id, &keep)?;
    progress.processed = 1;
    let mut value = progress.value();
    value["removed"] = json!(removed);
    store::set_source_status(conn, &source.id, "ready", Some(&value), None, true)?;
    Ok(())
}

pub fn index_source(conn: &Connection, source: &SourceRow) -> Result<()> {
    match source.kind.as_str() {
        "folder" => index_folder(conn, source),
        "file" => index_file(conn, source),
        "url" => index_url(conn, source),
        "text" => index_text(conn, source),
        other => Err(anyhow!("unsupported knowledge source kind: {other}")),
    }
}

/// Whether this index run is the first import of a source or a later sync.
///
/// It only decides which history action the completion commit records:
/// `import` always creates a version, while `sync` skips committing when the
/// document set did not change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexReason {
    Import,
    Sync,
}

impl IndexReason {
    fn action(self) -> &'static str {
        match self {
            IndexReason::Import => "import",
            IndexReason::Sync => "sync",
        }
    }
}

/// Mark the source indexing and run the work on a host thread. Failures are
/// recorded on the source row; callers never see an index error as a crash.
pub fn start_index(db_path: PathBuf, source_id: String) -> Result<()> {
    start_index_with_reason(db_path, source_id, IndexReason::Sync)
}

pub fn start_index_with_reason(
    db_path: PathBuf,
    source_id: String,
    reason: IndexReason,
) -> Result<()> {
    {
        let conn = store::open(&db_path)?;
        let source = store::get_source(&conn, &source_id)?
            .ok_or_else(|| anyhow!("knowledge source {source_id} not found"))?;
        if source.status == "indexing" {
            return Ok(());
        }
        store::set_source_status(
            &conn,
            &source_id,
            "indexing",
            Some(&json!({"processed": 0, "total": 0})),
            None,
            false,
        )?;
    }
    let thread_source_id = source_id.clone();
    std::thread::Builder::new()
        .name(format!(
            "knowledge-index-{}",
            &source_id[..source_id.len().min(8)]
        ))
        .spawn(move || {
            let outcome = (|| -> Result<()> {
                let conn = store::open(&db_path)?;
                let source = store::get_source(&conn, &thread_source_id)?
                    .ok_or_else(|| anyhow!("knowledge source not found"))?;
                index_source(&conn, &source)
            })();
            match outcome {
                Ok(()) => {
                    if let Ok(conn) = store::open(&db_path) {
                        if let Err(error) = super::version::commit_source_change(
                            &conn,
                            &thread_source_id,
                            reason.action(),
                            None,
                            None,
                        ) {
                            tracing::warn!(
                                source_id = %thread_source_id,
                                error = %error,
                                "could not record a knowledge version"
                            );
                        }
                    }
                }
                Err(error) => {
                    if let Ok(conn) = store::open(&db_path) {
                        let _ = store::set_source_status(
                            &conn,
                            &thread_source_id,
                            "error",
                            None,
                            Some(&error.to_string()),
                            true,
                        );
                    }
                }
            }
        })
        .map_err(|error| anyhow!("could not start knowledge indexer: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::store;

    #[test]
    fn folder_index_is_incremental_and_removes_deleted_files() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        std::fs::write(docs.join("alpha.md"), "# Alpha\nnebula first hop\n").unwrap();
        std::fs::write(docs.join("beta.txt"), "second hop evidence\n").unwrap();
        std::fs::write(docs.join("ignored.bin"), [0u8, 1, 2, 3]).unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let conn = store::open(&db).unwrap();
        let source =
            store::insert_source(&conn, "folder", "Docs", &docs.to_string_lossy(), &json!({}))
                .unwrap();
        index_source(&conn, &source).unwrap();
        let documents = store::list_documents(&conn, Some(&source.id)).unwrap();
        assert_eq!(documents.len(), 2);
        let updated = store::get_source(&conn, &source.id).unwrap().unwrap();
        assert_eq!(updated.status, "ready");
        let hash_alpha =
            store::document_hash(&conn, &source.id, &docs.join("alpha.md").to_string_lossy())
                .unwrap()
                .unwrap();

        // Unchanged files keep their hash; changed files are replaced.
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(docs.join("alpha.md"), "# Alpha\nnebula second version\n").unwrap();
        index_source(&conn, &source).unwrap();
        let new_hash =
            store::document_hash(&conn, &source.id, &docs.join("alpha.md").to_string_lossy())
                .unwrap()
                .unwrap();
        assert_ne!(hash_alpha, new_hash);

        // Deleted files disappear from the index and the FTS table.
        std::fs::remove_file(docs.join("beta.txt")).unwrap();
        index_source(&conn, &source).unwrap();
        let remaining = store::list_documents(&conn, Some(&source.id)).unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(remaining[0].uri.ends_with("alpha.md"));
        let hits = store::retrieve_fts(
            &conn,
            &crate::knowledge::text::match_query("evidence"),
            None,
            &HashSet::new(),
            &[],
            10,
        )
        .unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn text_source_indexes_pasted_content() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let conn = store::open(&db).unwrap();
        let source = store::insert_source(
            &conn,
            "text",
            "Pasted",
            "",
            &json!({"content": "pasted knowledge fragment", "title": "Pasted"}),
        )
        .unwrap();
        index_source(&conn, &source).unwrap();
        let hits = store::retrieve_fts(
            &conn,
            &crate::knowledge::text::match_query("fragment"),
            None,
            &HashSet::new(),
            &[],
            10,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Pasted");
    }

    #[test]
    fn folder_index_extracts_pdf_docx_and_xlsx_text() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir(&docs).unwrap();

        // Minimal DOCX package.
        let mut docx = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        docx.start_file("word/document.xml", options).unwrap();
        docx.write_all(br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Alpha office engineering handbook</w:t></w:r></w:p></w:body></w:document>"#)
            .unwrap();
        let docx_bytes = docx.finish().unwrap().into_inner();
        std::fs::write(docs.join("handbook.docx"), docx_bytes).unwrap();

        // Minimal XLSX package.
        let mut xlsx = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        xlsx.start_file("xl/sharedStrings.xml", options).unwrap();
        xlsx.write_all(br#"<sst><si><t>BudgetSpreadsheetMarker</t></si></sst>"#)
            .unwrap();
        xlsx.start_file("xl/worksheets/sheet1.xml", options)
            .unwrap();
        xlsx.write_all(
            br#"<worksheet><sheetData><row><c t="s"><v>0</v></c></row></sheetData></worksheet>"#,
        )
        .unwrap();
        let xlsx_bytes = xlsx.finish().unwrap().into_inner();
        std::fs::write(docs.join("budget.xlsx"), xlsx_bytes).unwrap();

        // Minimal text PDF built with lopdf.
        use lopdf::{dictionary, Document, Object, Stream};
        let mut pdf = Document::with_version("1.5");
        let pages_id = pdf.new_object_id();
        let font_id = pdf.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let content_id = pdf.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 18 Tf 72 720 Td (PdfManualMarker) Tj ET".to_vec(),
        ));
        let page_id = pdf.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        });
        pdf.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1,
            }),
        );
        let catalog_id = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        pdf.trailer.set("Root", catalog_id);
        let mut pdf_bytes = Vec::new();
        pdf.save_to(&mut pdf_bytes).unwrap();
        std::fs::write(docs.join("manual.pdf"), pdf_bytes).unwrap();

        let db = dir.path().join("knowledge.sqlite");
        let conn = store::open(&db).unwrap();
        let source =
            store::insert_source(&conn, "folder", "Docs", &docs.to_string_lossy(), &json!({}))
                .unwrap();
        index_source(&conn, &source).unwrap();
        let documents = store::list_documents(&conn, Some(&source.id)).unwrap();
        assert_eq!(documents.len(), 3, "documents: {documents:?}");
        for (query, expected) in [
            ("Alpha office engineering handbook", "handbook.docx"),
            ("BudgetSpreadsheetMarker", "budget.xlsx"),
            ("PdfManualMarker", "manual.pdf"),
        ] {
            let hits = store::retrieve_fts(
                &conn,
                &crate::knowledge::text::match_query(query),
                None,
                &HashSet::new(),
                &[],
                10,
            )
            .unwrap();
            assert!(
                hits.iter().any(|hit| hit.uri.ends_with(expected)),
                "missing {expected} for {query}: {hits:?}"
            );
        }
    }

    #[test]
    fn ocr_disabled_skips_images_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        let image = image::RgbImage::from_pixel(4, 4, image::Rgb([255, 255, 255]));
        image.save(docs.join("scan.png")).unwrap();
        let db = dir.path().join("knowledge.sqlite");
        let conn = store::open(&db).unwrap();
        let mut settings = store::get_settings(&conn).unwrap();
        settings.ocr_enabled = false;
        store::set_settings(&conn, settings).unwrap();
        let source = store::insert_source(
            &conn,
            "folder",
            "Scans",
            &docs.to_string_lossy(),
            &json!({}),
        )
        .unwrap();
        index_source(&conn, &source).unwrap();
        let documents = store::list_documents(&conn, Some(&source.id)).unwrap();
        assert!(documents.is_empty());
        let stored = store::get_source(&conn, &source.id).unwrap().unwrap();
        assert_eq!(stored.status, "ready");
        assert_eq!(stored.progress["skipped"], 1);
    }
}
