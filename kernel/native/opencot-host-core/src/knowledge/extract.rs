// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Text extraction for binary documents in the knowledge base.
//!
//! Supported formats:
//! - PDF: lopdf text extraction, with OCR fallback for image-only pages
//! - DOCX / PPTX / XLSX: pure Rust OOXML parsing (zip + quick-xml)
//! - EPUB: container → OPF spine → HTML-to-text in reading order
//! - images (png/jpg/bmp/webp/tiff): OCR via an injected/system recognizer

use super::ocr::{normalize_ocr_text, OcrRecognizer};
use super::text::{html_title, html_to_text};
use anyhow::{anyhow, bail, Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;
use std::io::{Cursor, Read};

const MAX_ZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: usize = 16 * 1024 * 1024;
const MAX_PDF_OCR_PAGES: usize = 20;
const MAX_OCR_IMAGES: usize = 20;

const DOCUMENT_EXTENSIONS: &[&str] = &["pdf", "docx", "pptx", "xlsx", "epub"];
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "bmp", "webp", "tif", "tiff"];

pub fn is_document_extension(extension: &str) -> bool {
    DOCUMENT_EXTENSIONS.contains(&extension)
}

pub fn is_image_extension(extension: &str) -> bool {
    IMAGE_EXTENSIONS.contains(&extension)
}

pub fn supports_document_or_image(extension: &str) -> bool {
    is_document_extension(extension) || is_image_extension(extension)
}

/// Extract plain text from a binary document or image.
pub fn extract_document(
    bytes: &[u8],
    extension: &str,
    ocr: Option<&dyn OcrRecognizer>,
) -> Result<String> {
    let extension = extension.to_ascii_lowercase();
    let text = match extension.as_str() {
        "pdf" => extract_pdf(bytes, ocr)?,
        "docx" => extract_docx(bytes, ocr)?,
        "pptx" => extract_pptx(bytes, ocr)?,
        "xlsx" => extract_xlsx(bytes)?,
        "epub" => extract_epub(bytes, ocr)?,
        other if is_image_extension(other) => extract_image(bytes, ocr)?,
        other => bail!("unsupported document extension: {other}"),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("no readable text extracted from {extension} document");
    }
    if trimmed.len() > MAX_EXTRACTED_BYTES {
        Ok(trimmed.chars().take(MAX_EXTRACTED_BYTES).collect())
    } else {
        Ok(trimmed.to_string())
    }
}

/* -------------------------------------------------------------------------- */
/* ZIP helpers                                                                 */
/* -------------------------------------------------------------------------- */

fn read_zip_entry<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Option<Vec<u8>>> {
    let entry = match archive.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if entry.size() > MAX_ZIP_ENTRY_BYTES {
        bail!("zip entry {name} exceeds size limit");
    }
    let mut bytes = Vec::with_capacity(entry.size().min(1_048_576) as usize);
    let mut limited = entry.take(MAX_ZIP_ENTRY_BYTES + 1);
    limited.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ZIP_ENTRY_BYTES {
        bail!("zip entry {name} exceeds size limit");
    }
    Ok(Some(bytes))
}

fn read_zip_entry_text<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Option<String>> {
    Ok(read_zip_entry(archive, name)?.map(|bytes| String::from_utf8_lossy(&bytes).to_string()))
}

fn decode_text_event(event: &quick_xml::events::BytesText<'_>) -> Result<String> {
    let decoded = event.decode().context("invalid XML text encoding")?;
    Ok(quick_xml::escape::unescape(&decoded)
        .context("invalid XML entity")?
        .into_owned())
}

fn decode_ref_event(event: &quick_xml::events::BytesRef<'_>) -> Result<String> {
    let name = event.decode().context("invalid XML entity encoding")?;
    let raw = format!("&{name};");
    Ok(quick_xml::escape::unescape(&raw)
        .context("invalid XML entity")?
        .into_owned())
}

fn attr_value(
    event: &quick_xml::events::BytesStart<'_>,
    reader: &Reader<&[u8]>,
    local_name: &[u8],
) -> Result<Option<String>> {
    for attribute in event.attributes() {
        let attribute = attribute.context("invalid XML attribute")?;
        if attribute.key.local_name().as_ref() == local_name {
            let value = attribute
                .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, reader.decoder())
                .context("invalid XML attribute value")?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

fn image_bytes_to_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let image = image::load_from_memory(bytes).context("could not decode image")?;
    let mut out = Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .context("could not encode image as PNG")?;
    Ok(out.into_inner())
}

fn ocr_to_png(bytes: &[u8], ocr: &dyn OcrRecognizer) -> Result<String> {
    let png = image_bytes_to_png(bytes)?;
    let text = ocr.recognize_png(&png)?;
    Ok(normalize_ocr_text(&text))
}

/* -------------------------------------------------------------------------- */
/* DOCX                                                                        */
/* -------------------------------------------------------------------------- */

fn extract_word_xml(data: &[u8]) -> Result<String> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut out = String::new();
    let mut in_text = false;
    let mut cell_depth = 0usize;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Text(text)) if in_text => out.push_str(&decode_text_event(&text)?),
            Ok(Event::GeneralRef(reference)) if in_text => {
                out.push_str(&decode_ref_event(&reference)?)
            }
            Ok(Event::Start(element)) | Ok(Event::Empty(element)) => {
                match element.local_name().as_ref() {
                    b"t" => in_text = true,
                    b"tc" => cell_depth += 1,
                    b"tab" => out.push('\t'),
                    b"br" | b"cr" => out.push('\n'),
                    _ => {}
                }
            }
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                b"t" => in_text = false,
                b"p" => {
                    if cell_depth > 0 {
                        out.push(' ');
                    } else {
                        out.push('\n');
                    }
                }
                b"tc" => {
                    cell_depth = cell_depth.saturating_sub(1);
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push('\t');
                }
                b"tr" => {
                    while out.ends_with('\t') || out.ends_with(' ') {
                        out.pop();
                    }
                    out.push('\n');
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    Ok(out)
}

fn word_part(name: &str) -> bool {
    name == "word/document.xml"
        || name == "word/footnotes.xml"
        || name == "word/endnotes.xml"
        || (name.starts_with("word/header") && name.ends_with(".xml"))
        || (name.starts_with("word/footer") && name.ends_with(".xml"))
}

fn ocr_zip_media(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    names: &[String],
    prefixes: &[&str],
    ocr: &dyn OcrRecognizer,
) -> Result<String> {
    let mut texts = Vec::new();
    let mut count = 0usize;
    for name in names {
        if !prefixes.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let extension = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        if !is_image_extension(&extension) {
            continue;
        }
        if count >= MAX_OCR_IMAGES {
            break;
        }
        let Some(bytes) = read_zip_entry(archive, name)? else {
            continue;
        };
        count += 1;
        if let Ok(text) = ocr_to_png(&bytes, ocr) {
            if !text.trim().is_empty() {
                texts.push(text);
            }
        }
    }
    Ok(texts.join("\n\n"))
}

fn extract_docx(bytes: &[u8], ocr: Option<&dyn OcrRecognizer>) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("invalid DOCX zip")?;
    if archive.len() > 100_000 {
        bail!("DOCX contains too many zip entries");
    }
    let names: Vec<String> = archive.file_names().map(str::to_owned).collect();
    let mut parts: Vec<String> = names
        .iter()
        .filter(|name| word_part(name))
        .cloned()
        .collect();
    parts.sort_by_key(|name| if name == "word/document.xml" { 0 } else { 1 });
    let mut out = String::new();
    for part in parts {
        if let Some(data) = read_zip_entry(&mut archive, &part)? {
            let text = extract_word_xml(&data).with_context(|| format!("parse {part}"))?;
            if !text.trim().is_empty() {
                out.push_str(&text);
                out.push('\n');
            }
        }
    }
    if out.trim().is_empty() {
        if let Some(ocr) = ocr {
            out = ocr_zip_media(&mut archive, &names, &["word/media/"], ocr)?;
        }
    }
    Ok(out)
}

/* -------------------------------------------------------------------------- */
/* PPTX                                                                        */
/* -------------------------------------------------------------------------- */

fn slide_number(name: &str) -> Option<u32> {
    let rest = name
        .strip_prefix("ppt/slides/slide")?
        .strip_suffix(".xml")?;
    rest.parse().ok()
}

fn extract_slide_xml(data: &[u8]) -> Result<String> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut out = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                b"t" => in_text = true,
                b"br" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Empty(element)) => {
                if element.local_name().as_ref() == b"br" {
                    out.push('\n');
                }
            }
            Ok(Event::Text(text)) if in_text => out.push_str(&decode_text_event(&text)?),
            Ok(Event::GeneralRef(reference)) if in_text => {
                out.push_str(&decode_ref_event(&reference)?)
            }
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                b"t" => in_text = false,
                b"p" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    Ok(out)
}

fn extract_pptx(bytes: &[u8], ocr: Option<&dyn OcrRecognizer>) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("invalid PPTX zip")?;
    if archive.len() > 100_000 {
        bail!("PPTX contains too many zip entries");
    }
    let names: Vec<String> = archive.file_names().map(str::to_owned).collect();
    let mut slides: Vec<(u32, String)> = names
        .iter()
        .filter_map(|name| slide_number(name).map(|number| (number, name.clone())))
        .collect();
    slides.sort_by_key(|(number, _)| *number);
    let mut out = String::new();
    for (_, slide) in slides {
        let Some(data) = read_zip_entry(&mut archive, &slide)? else {
            continue;
        };
        let text = extract_slide_xml(&data).with_context(|| format!("parse {slide}"))?;
        if !text.trim().is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(text.trim());
        }
    }
    if out.trim().is_empty() {
        if let Some(ocr) = ocr {
            out = ocr_zip_media(&mut archive, &names, &["ppt/media/"], ocr)?;
        }
    }
    Ok(out)
}

/* -------------------------------------------------------------------------- */
/* XLSX                                                                        */
/* -------------------------------------------------------------------------- */

fn parse_shared_strings(data: &[u8]) -> Result<Vec<String>> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut strings = Vec::new();
    let mut current = String::new();
    let mut in_si = false;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => {
                if element.local_name().as_ref() == b"si" {
                    in_si = true;
                    current.clear();
                }
            }
            Ok(Event::Text(text)) if in_si => current.push_str(&decode_text_event(&text)?),
            Ok(Event::GeneralRef(reference)) if in_si => {
                current.push_str(&decode_ref_event(&reference)?)
            }
            Ok(Event::End(element)) => {
                if element.local_name().as_ref() == b"si" && in_si {
                    strings.push(std::mem::take(&mut current));
                    in_si = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    Ok(strings)
}

fn parse_workbook_sheets(data: &[u8]) -> Result<Vec<(String, String)>> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut sheets = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) | Ok(Event::Empty(element)) => {
                if element.local_name().as_ref() == b"sheet" {
                    let name = attr_value(&element, &reader, b"name")?;
                    let id = attr_value(&element, &reader, b"id")?;
                    if let (Some(name), Some(id)) = (name, id) {
                        sheets.push((name, id));
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    Ok(sheets)
}

fn parse_workbook_rels(data: &[u8]) -> Result<HashMap<String, String>> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut rels = HashMap::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) | Ok(Event::Empty(element)) => {
                if element.local_name().as_ref() == b"Relationship" {
                    let id = attr_value(&element, &reader, b"Id")?;
                    let target = attr_value(&element, &reader, b"Target")?;
                    if let (Some(id), Some(target)) = (id, target) {
                        rels.insert(id, target);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    Ok(rels)
}

/// Resolve a relationship target against the `xl/` directory of the package.
fn resolve_xl_target(target: &str) -> String {
    let target = target.replace('\\', "/");
    let mut parts: Vec<String> = vec!["xl".to_string()];
    for segment in target.trim_start_matches('/').split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_string()),
        }
    }
    parts.join("/")
}

fn parse_worksheet_xml(data: &[u8], shared: &[String]) -> Result<Vec<String>> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut lines = Vec::new();
    let mut row_cells: Vec<String> = Vec::new();
    let mut cell_text = String::new();
    let mut cell_type = String::new();
    let mut in_cell = false;
    let mut collect = false;
    let mut in_row = false;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                b"row" => {
                    in_row = true;
                    row_cells.clear();
                }
                b"c" => {
                    in_cell = true;
                    cell_text.clear();
                    cell_type = attr_value(&element, &reader, b"t")?.unwrap_or_default();
                }
                b"v" | b"t" => collect = true,
                _ => {}
            },
            Ok(Event::Empty(element)) => {
                if element.local_name().as_ref() == b"c" && in_cell {
                    // An empty cell keeps the column position.
                    row_cells.push(String::new());
                }
            }
            Ok(Event::Text(text)) if collect => cell_text.push_str(&decode_text_event(&text)?),
            Ok(Event::GeneralRef(reference)) if collect => {
                cell_text.push_str(&decode_ref_event(&reference)?)
            }
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                b"v" | b"t" => collect = false,
                b"c" if in_cell => {
                    let value = if cell_type == "s" {
                        cell_text
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|index| shared.get(index))
                            .cloned()
                            .unwrap_or_default()
                    } else if cell_type == "b" {
                        match cell_text.trim() {
                            "1" => "TRUE".to_string(),
                            "0" => "FALSE".to_string(),
                            other => other.to_string(),
                        }
                    } else {
                        cell_text.trim().to_string()
                    };
                    row_cells.push(value);
                    cell_text.clear();
                    in_cell = false;
                }
                b"row" if in_row => {
                    let mut line = row_cells.join("\t");
                    while line.ends_with('\t') {
                        line.pop();
                    }
                    if !line.trim().is_empty() {
                        lines.push(line);
                    }
                    in_row = false;
                    row_cells.clear();
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    Ok(lines)
}

fn extract_xlsx(bytes: &[u8]) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("invalid XLSX zip")?;
    if archive.len() > 100_000 {
        bail!("XLSX contains too many zip entries");
    }
    let names: Vec<String> = archive.file_names().map(str::to_owned).collect();
    let shared = match read_zip_entry(&mut archive, "xl/sharedStrings.xml")? {
        Some(data) => parse_shared_strings(&data).context("parse sharedStrings.xml")?,
        None => Vec::new(),
    };
    let sheets_from_workbook = match read_zip_entry(&mut archive, "xl/workbook.xml")? {
        Some(data) => parse_workbook_sheets(&data).unwrap_or_default(),
        None => Vec::new(),
    };
    let rels = match read_zip_entry(&mut archive, "xl/_rels/workbook.xml.rels")? {
        Some(data) => parse_workbook_rels(&data).unwrap_or_default(),
        None => HashMap::new(),
    };
    let mut sheets: Vec<(String, String)> = Vec::new();
    for (name, id) in &sheets_from_workbook {
        if let Some(target) = rels.get(id) {
            let path = resolve_xl_target(target);
            if names.contains(&path) {
                sheets.push((name.clone(), path));
            }
        }
    }
    if sheets.is_empty() {
        let mut fallback: Vec<(u32, String)> = names
            .iter()
            .filter_map(|name| {
                let rest = name
                    .strip_prefix("xl/worksheets/sheet")?
                    .strip_suffix(".xml")?;
                Some((rest.parse().ok()?, name.clone()))
            })
            .collect();
        fallback.sort_by_key(|(number, _)| *number);
        for (number, path) in fallback {
            sheets.push((format!("Sheet{number}"), path));
        }
    }
    let mut out = String::new();
    for (sheet_name, path) in sheets {
        let Some(data) = read_zip_entry(&mut archive, &path)? else {
            continue;
        };
        let lines = parse_worksheet_xml(&data, &shared)
            .with_context(|| format!("parse worksheet {path}"))?;
        if lines.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("## {sheet_name}\n"));
        out.push_str(&lines.join("\n"));
    }
    Ok(out)
}

/* -------------------------------------------------------------------------- */
/* EPUB                                                                        */
/* -------------------------------------------------------------------------- */

fn find_container_rootfile(data: &[u8]) -> Result<Option<String>> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) | Ok(Event::Empty(element)) => {
                if element.local_name().as_ref() == b"rootfile" {
                    if let Some(path) = attr_value(&element, &reader, b"full-path")? {
                        return Ok(Some(path));
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    Ok(None)
}

struct EpubPackage {
    title: Option<String>,
    spine: Vec<String>,
    manifest: Vec<String>,
}

fn parse_opf(data: &[u8]) -> Result<EpubPackage> {
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut title = None;
    let mut in_title = false;
    let mut title_text = String::new();
    let mut manifest: HashMap<String, (String, String)> = HashMap::new();
    let mut manifest_order: Vec<String> = Vec::new();
    let mut spine_ids: Vec<String> = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                b"title" => {
                    in_title = true;
                    title_text.clear();
                }
                b"item" => {
                    let id = attr_value(&element, &reader, b"id")?;
                    let href = attr_value(&element, &reader, b"href")?;
                    let media = attr_value(&element, &reader, b"media-type")?;
                    if let (Some(id), Some(href)) = (id, href) {
                        manifest.insert(id.clone(), (href.clone(), media.unwrap_or_default()));
                        manifest_order.push(id);
                    }
                }
                b"itemref" => {
                    if let Some(idref) = attr_value(&element, &reader, b"idref")? {
                        spine_ids.push(idref);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(element)) => match element.local_name().as_ref() {
                b"item" => {
                    let id = attr_value(&element, &reader, b"id")?;
                    let href = attr_value(&element, &reader, b"href")?;
                    let media = attr_value(&element, &reader, b"media-type")?;
                    if let (Some(id), Some(href)) = (id, href) {
                        manifest.insert(id.clone(), (href.clone(), media.unwrap_or_default()));
                        manifest_order.push(id);
                    }
                }
                b"itemref" => {
                    if let Some(idref) = attr_value(&element, &reader, b"idref")? {
                        spine_ids.push(idref);
                    }
                }
                _ => {}
            },
            Ok(Event::Text(text)) if in_title => title_text.push_str(&decode_text_event(&text)?),
            Ok(Event::GeneralRef(reference)) if in_title => {
                title_text.push_str(&decode_ref_event(&reference)?)
            }
            Ok(Event::End(element)) => {
                if element.local_name().as_ref() == b"title" && in_title {
                    let trimmed = title_text.trim();
                    if !trimmed.is_empty() && title.is_none() {
                        title = Some(trimmed.to_string());
                    }
                    in_title = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.into()),
            _ => {}
        }
        buffer.clear();
    }
    let mut spine = Vec::new();
    for id in spine_ids {
        if let Some((href, media)) = manifest.get(&id) {
            if media.contains("html") || media.is_empty() {
                spine.push(href.clone());
            }
        }
    }
    if spine.is_empty() {
        for id in &manifest_order {
            if let Some((href, media)) = manifest.get(id) {
                if media.contains("html") || href.ends_with(".xhtml") || href.ends_with(".html") {
                    spine.push(href.clone());
                }
            }
        }
    }
    let manifest = manifest.into_values().map(|(href, _)| href).collect();
    Ok(EpubPackage {
        title,
        spine,
        manifest,
    })
}

fn resolve_epub_href(base_dir: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or(href).replace("%20", " ");
    let combined = if base_dir.is_empty() {
        href
    } else {
        format!("{base_dir}/{href}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for segment in combined.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn extract_epub(bytes: &[u8], ocr: Option<&dyn OcrRecognizer>) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("invalid EPUB zip")?;
    if archive.len() > 100_000 {
        bail!("EPUB contains too many zip entries");
    }
    let names: Vec<String> = archive.file_names().map(str::to_owned).collect();
    let mut opf_path = match read_zip_entry(&mut archive, "META-INF/container.xml")? {
        Some(data) => find_container_rootfile(&data).unwrap_or(None),
        None => None,
    };
    if opf_path.is_none() {
        opf_path = names.iter().find(|name| name.ends_with(".opf")).cloned();
    }
    let opf_path = opf_path.ok_or_else(|| anyhow!("EPUB package document (.opf) not found"))?;
    let opf_data = read_zip_entry(&mut archive, &opf_path)?
        .ok_or_else(|| anyhow!("EPUB package document {opf_path} missing"))?;
    let package = parse_opf(&opf_data)?;
    let base_dir = opf_path
        .rsplit_once('/')
        .map(|(dir, _)| dir.to_string())
        .unwrap_or_default();
    let mut documents: Vec<String> = package
        .spine
        .iter()
        .map(|href| resolve_epub_href(&base_dir, href))
        .filter(|path| names.contains(path))
        .collect();
    if documents.is_empty() {
        documents = package
            .manifest
            .iter()
            .map(|href| resolve_epub_href(&base_dir, href))
            .filter(|path| names.contains(path))
            .collect();
    }
    if documents.is_empty() {
        documents = names
            .iter()
            .filter(|name| {
                let lower = name.to_ascii_lowercase();
                lower.ends_with(".xhtml") || lower.ends_with(".html") || lower.ends_with(".htm")
            })
            .cloned()
            .collect();
    }
    let mut out = String::new();
    if let Some(title) = package.title {
        out.push_str(&title);
        out.push('\n');
    }
    let mut chapters = 0usize;
    for path in documents {
        let Some(html) = read_zip_entry_text(&mut archive, &path)? else {
            continue;
        };
        let text = html_to_text(&html);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let chapter_title = html_title(&html)
            .unwrap_or_else(|| path.rsplit('/').next().unwrap_or("chapter").to_string());
        if !chapter_title.is_empty() && chapters > 0 {
            out.push_str(&chapter_title);
            out.push('\n');
        }
        out.push_str(trimmed);
        chapters += 1;
    }
    if out.trim().is_empty() {
        if let Some(ocr) = ocr {
            let media_prefixes = ["OEBPS/Images/", "OEBPS/images/", "images/", "Images/"];
            out = ocr_zip_media(&mut archive, &names, &media_prefixes, ocr)?;
        }
    }
    Ok(out)
}

/* -------------------------------------------------------------------------- */
/* PDF                                                                         */
/* -------------------------------------------------------------------------- */

fn encode_dynamic_png(image: &image::DynamicImage) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .context("could not encode PDF image as PNG")?;
    Ok(out.into_inner())
}

fn pdf_image_to_png(
    doc: &lopdf::Document,
    image: &lopdf::xobject::PdfImage<'_>,
) -> Result<Vec<u8>> {
    let filters: Vec<String> = image
        .filters
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|value| value.to_ascii_lowercase())
        .collect();
    if filters.iter().any(|filter| filter == "dctdecode") {
        return image_bytes_to_png(image.content);
    }
    if filters
        .iter()
        .any(|filter| filter == "jpxdecode" || filter == "jb2decode" || filter == "ccittfaxdecode")
    {
        bail!("PDF image filter is not supported for OCR");
    }
    let stream = doc
        .get_object(image.id)
        .and_then(|object| object.as_stream())
        .context("could not read PDF image stream")?;
    let raw = if filters.is_empty() {
        stream.content.clone()
    } else {
        stream
            .decompressed_content()
            .context("could not decompress PDF image")?
    };
    let width = u32::try_from(image.width).context("invalid PDF image width")?;
    let height = u32::try_from(image.height).context("invalid PDF image height")?;
    let bpc = image.bits_per_component.unwrap_or(8);
    if bpc != 8 {
        bail!("PDF image bits-per-component {bpc} is not supported for OCR");
    }
    let channels = match image.color_space.as_deref() {
        Some("DeviceGray") => 1usize,
        Some("DeviceRGB") => 3usize,
        Some("DeviceCMYK") => 4usize,
        other => bail!("PDF image color space {:?} is not supported for OCR", other),
    };
    let expected = width as usize * height as usize * channels;
    if raw.len() < expected {
        bail!("PDF image stream is shorter than its declared size");
    }
    let pixels = &raw[..expected];
    let dynamic = match channels {
        1 => image::DynamicImage::ImageLuma8(
            image::GrayImage::from_raw(width, height, pixels.to_vec())
                .ok_or_else(|| anyhow!("invalid grayscale PDF image"))?,
        ),
        3 => image::DynamicImage::ImageRgb8(
            image::RgbImage::from_raw(width, height, pixels.to_vec())
                .ok_or_else(|| anyhow!("invalid RGB PDF image"))?,
        ),
        4 => {
            let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
            for pixel in pixels.chunks_exact(4) {
                let c = pixel[0] as f32 / 255.0;
                let m = pixel[1] as f32 / 255.0;
                let y = pixel[2] as f32 / 255.0;
                let k = pixel[3] as f32 / 255.0;
                rgb.push(((1.0 - c) * (1.0 - k) * 255.0).round() as u8);
                rgb.push(((1.0 - m) * (1.0 - k) * 255.0).round() as u8);
                rgb.push(((1.0 - y) * (1.0 - k) * 255.0).round() as u8);
            }
            image::DynamicImage::ImageRgb8(
                image::RgbImage::from_raw(width, height, rgb)
                    .ok_or_else(|| anyhow!("invalid CMYK PDF image"))?,
            )
        }
        _ => unreachable!(),
    };
    encode_dynamic_png(&dynamic)
}

fn extract_pdf(bytes: &[u8], ocr: Option<&dyn OcrRecognizer>) -> Result<String> {
    let doc = lopdf::Document::load_mem(bytes).context("could not parse PDF")?;
    let pages = doc.get_pages();
    let mut out = String::new();
    let mut ocr_pages = 0usize;
    let mut ocr_images = 0usize;
    let mut last_ocr_error: Option<anyhow::Error> = None;
    for (page_number, page_id) in pages {
        let page_text = doc
            .extract_text_with_limit(&[page_number], 16 * 1024 * 1024)
            .unwrap_or_default();
        let trimmed = page_text.trim();
        if !trimmed.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&format!("## Page {page_number}\n{trimmed}"));
            continue;
        }
        let Some(ocr) = ocr else {
            continue;
        };
        if ocr_pages >= MAX_PDF_OCR_PAGES {
            continue;
        }
        let images = match doc.get_page_images(page_id) {
            Ok(images) => images,
            Err(error) => {
                last_ocr_error = Some(error.into());
                continue;
            }
        };
        if images.is_empty() {
            continue;
        }
        ocr_pages += 1;
        let mut page_ocr = String::new();
        for image in images {
            if ocr_images >= MAX_OCR_IMAGES {
                break;
            }
            ocr_images += 1;
            match pdf_image_to_png(&doc, &image)
                .and_then(|png| ocr.recognize_png(&png))
                .map(|text| normalize_ocr_text(&text))
            {
                Ok(text) if !text.trim().is_empty() => {
                    if !page_ocr.is_empty() {
                        page_ocr.push('\n');
                    }
                    page_ocr.push_str(text.trim());
                }
                Ok(_) => {}
                Err(error) => last_ocr_error = Some(error),
            }
        }
        if !page_ocr.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&format!("## Page {page_number}\n{page_ocr}"));
        }
    }
    if out.trim().is_empty() {
        if let Some(error) = last_ocr_error {
            return Err(error.context("PDF contains no selectable text and OCR failed"));
        }
        bail!("PDF contains no selectable text and no OCR backend was available");
    }
    Ok(out)
}

/* -------------------------------------------------------------------------- */
/* Images                                                                      */
/* -------------------------------------------------------------------------- */

fn extract_image(bytes: &[u8], ocr: Option<&dyn OcrRecognizer>) -> Result<String> {
    let ocr = ocr.ok_or_else(|| anyhow!("OCR is not available for image documents"))?;
    ocr_to_png(bytes, ocr).map_err(|error| {
        if error.to_string().contains("decode image") {
            error.context("unsupported or corrupt image file")
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct FakeOcr {
        text: String,
    }

    impl OcrRecognizer for FakeOcr {
        fn recognize_png(&self, png: &[u8]) -> Result<String> {
            assert!(
                png.starts_with(b"\x89PNG\r\n\x1a\n"),
                "recognizer must receive PNG"
            );
            Ok(self.text.clone())
        }
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([255, 255, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn jpeg_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([240, 240, 240]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut out, image::ImageFormat::Jpeg)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn extracts_docx_paragraphs_tables_and_tabs() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:body>
            <w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:tab/><w:t>World &amp; friends</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Alpha</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Beta</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
          </w:body>
        </w:document>"#;
        let bytes = zip_bytes(&[("word/document.xml", xml)]);
        let text = extract_document(&bytes, "docx", None).unwrap();
        assert!(text.contains("Hello\tWorld & friends"), "got {text:?}");
        assert!(text.contains("Alpha\tBeta"), "got {text:?}");
    }

    #[test]
    fn docx_without_text_falls_back_to_media_ocr() {
        let xml = br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p/></w:body></w:document>"#;
        let png = png_bytes(4, 4);
        let bytes = zip_bytes(&[("word/document.xml", xml), ("word/media/image1.png", &png)]);
        let ocr = FakeOcr {
            text: "scanned docx text".to_string(),
        };
        let text = extract_document(&bytes, "docx", Some(&ocr)).unwrap();
        assert_eq!(text, "scanned docx text");
    }

    #[test]
    fn extracts_pptx_slides_in_numeric_order() {
        let slide1 = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Second slide text</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
        let slide2 = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>First slide &lt;title&gt;</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
        let bytes = zip_bytes(&[
            ("ppt/slides/slide10.xml", slide1),
            ("ppt/slides/slide2.xml", slide2),
        ]);
        let text = extract_document(&bytes, "pptx", None).unwrap();
        let first = text
            .find("First slide <title>")
            .unwrap_or_else(|| panic!("got {text:?}"));
        let second = text
            .find("Second slide text")
            .unwrap_or_else(|| panic!("got {text:?}"));
        assert!(first < second, "numeric slide order expected: {text}");
    }

    #[test]
    fn extracts_xlsx_shared_strings_numbers_and_sheet_names() {
        let shared =
            br#"<sst><si><t>Widget</t></si><si><r><t>Rich</t></r><r><t> Text</t></r></si></sst>"#;
        let workbook = br#"<workbook xmlns:r="r"><sheets><sheet name="Inventory" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let rels = br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#;
        let sheet = br#"<worksheet><sheetData>
          <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>42</v></c></row>
          <row r="2"><c r="A2" t="inlineStr"><is><t>Inline Note</t></is></c><c r="B2" t="s"><v>1</v></c></row>
        </sheetData></worksheet>"#;
        let bytes = zip_bytes(&[
            ("xl/sharedStrings.xml", shared),
            ("xl/workbook.xml", workbook),
            ("xl/_rels/workbook.xml.rels", rels),
            ("xl/worksheets/sheet1.xml", sheet),
        ]);
        let text = extract_document(&bytes, "xlsx", None).unwrap();
        assert!(text.contains("## Inventory"));
        assert!(text.contains("Widget\t42"));
        assert!(text.contains("Inline Note\tRich Text"));
    }

    #[test]
    fn extracts_epub_in_spine_order_and_strips_html() {
        let container = br#"<container><rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles></container>"#;
        let opf = br#"<package xmlns:dc="dc"><metadata><dc:title>My Book</dc:title></metadata>
          <manifest><item id="c2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/><item id="c1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/></manifest>
          <spine><itemref idref="c1"/><itemref idref="c2"/></spine></package>"#;
        let ch1 = b"<html><head><title>Chapter One</title></head><body><h1>Chapter One</h1><p>First chapter body.</p><script>bad()</script></body></html>";
        let ch2 = b"<html><body><p>Second chapter body.</p></body></html>";
        let bytes = zip_bytes(&[
            ("META-INF/container.xml", container),
            ("OEBPS/content.opf", opf),
            ("OEBPS/text/ch1.xhtml", ch1),
            ("OEBPS/text/ch2.xhtml", ch2),
        ]);
        let text = extract_document(&bytes, "epub", None).unwrap();
        assert!(text.contains("My Book"));
        let first = text.find("First chapter body.").unwrap();
        let second = text.find("Second chapter body.").unwrap();
        assert!(first < second);
        assert!(!text.contains("bad()"));
    }

    fn pdf_with_text(text: &str) -> Vec<u8> {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn extracts_pdf_text() {
        let bytes = pdf_with_text("Hello PDF Knowledge");
        let text = extract_document(&bytes, "pdf", None).unwrap();
        assert!(text.contains("Hello PDF Knowledge"), "got: {text}");
    }

    fn scanned_pdf(jpeg: &[u8]) -> Vec<u8> {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let image_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 8,
                "Height" => 8,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            jpeg.to_vec(),
        );
        let image_id = doc.add_object(image_stream);
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 8 0 0 8 0 0 cm /Im1 Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => content_id,
            "Resources" => dictionary! { "XObject" => dictionary! { "Im1" => image_id } },
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn scanned_pdf_falls_back_to_ocr_on_embedded_image() {
        let jpeg = jpeg_bytes(8, 8);
        let bytes = scanned_pdf(&jpeg);
        let ocr = FakeOcr {
            text: "OCR scanned pdf text".to_string(),
        };
        let text = extract_document(&bytes, "pdf", Some(&ocr)).unwrap();
        assert!(text.contains("OCR scanned pdf text"), "got: {text}");
        let error = extract_document(&bytes, "pdf", None).unwrap_err();
        assert!(
            error.to_string().contains("no OCR backend")
                || error.to_string().contains("no selectable text")
        );
    }

    #[test]
    fn image_documents_use_ocr_and_require_a_backend() {
        let png = png_bytes(4, 4);
        let ocr = FakeOcr {
            text: "image text".to_string(),
        };
        assert_eq!(
            extract_document(&png, "png", Some(&ocr)).unwrap(),
            "image text"
        );
        assert!(extract_document(&png, "png", None).is_err());
        let jpeg = jpeg_bytes(4, 4);
        assert_eq!(
            extract_document(&jpeg, "jpg", Some(&ocr)).unwrap(),
            "image text"
        );
    }

    #[test]
    fn corrupt_binary_documents_fail_with_a_message() {
        assert!(extract_document(b"not a zip", "docx", None).is_err());
        assert!(extract_document(b"not a pdf", "pdf", None).is_err());
        assert!(extract_document(b"not a zip", "epub", None).is_err());
    }
}
