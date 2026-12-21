// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Optional OCR support for scanned PDFs and image documents.
//!
//! Windows uses the built-in `Windows.Media.Ocr` engine (no external binary).
//! Other platforms (and Windows machines without an OCR language pack) fall
//! back to the `tesseract` CLI when it is on PATH. Callers can inject any
//! [`OcrRecognizer`] implementation, which is how the unit tests stay
//! deterministic without a system language pack.

use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use std::io::Write;
use std::process::Command;
use std::sync::OnceLock;
use uuid::Uuid;

pub trait OcrRecognizer: Send + Sync {
    /// Recognize text from PNG-encoded image bytes.
    fn recognize_png(&self, png: &[u8]) -> Result<String>;
    fn name(&self) -> &'static str {
        "custom"
    }
}

/// Build the best available system recognizer, or `None` when no OCR backend
/// is available on this machine.
pub fn system_recognizer() -> Option<Box<dyn OcrRecognizer>> {
    let mut backends: Vec<Box<dyn OcrRecognizer>> = Vec::new();
    #[cfg(windows)]
    {
        backends.push(Box::new(WindowsOcr));
    }
    if tesseract_available() {
        backends.push(Box::new(TesseractCli));
    }
    match backends.len() {
        0 => None,
        1 => backends.pop(),
        _ => Some(Box::new(ChainedOcr { backends })),
    }
}

pub fn tesseract_available() -> bool {
    Command::new("tesseract")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

struct ChainedOcr {
    backends: Vec<Box<dyn OcrRecognizer>>,
}

impl OcrRecognizer for ChainedOcr {
    fn recognize_png(&self, png: &[u8]) -> Result<String> {
        let mut errors = Vec::new();
        for backend in &self.backends {
            match backend.recognize_png(png) {
                Ok(text) if !text.trim().is_empty() => return Ok(text),
                Ok(_) => errors.push(format!("{}: no text recognized", backend.name())),
                Err(error) => errors.push(format!("{}: {error}", backend.name())),
            }
        }
        Err(anyhow!(
            "OCR failed on all backends: {}",
            if errors.is_empty() {
                "none available".to_string()
            } else {
                errors.join("; ")
            }
        ))
    }

    fn name(&self) -> &'static str {
        "chained"
    }
}

/// Normalize OCR output: Windows OCR often inserts spaces between every CJK
/// character, which breaks phrase queries and reads poorly.
pub fn normalize_ocr_text(text: &str) -> String {
    static CJK_SPACE: OnceLock<Regex> = OnceLock::new();
    static BEFORE_PUNCT: OnceLock<Regex> = OnceLock::new();
    static AFTER_OPEN: OnceLock<Regex> = OnceLock::new();
    let cjk_space = CJK_SPACE.get_or_init(|| {
        Regex::new(r"([\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}])[ \t]+([\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}])")
            .expect("static regex")
    });
    let before_punct = BEFORE_PUNCT
        .get_or_init(|| Regex::new(r"[ \t]+([,.;:!?，。！？；：、）】》」』])").unwrap());
    let after_open = AFTER_OPEN.get_or_init(|| Regex::new(r"([（【《「『：])[ \t]+").unwrap());

    let mut current = text.replace("\r\n", "\n").replace('\r', "\n");
    for _ in 0..3 {
        let next = cjk_space.replace_all(&current, "$1$2").into_owned();
        if next == current {
            break;
        }
        current = next;
    }
    let current = before_punct.replace_all(&current, "$1").into_owned();
    let current = after_open.replace_all(&current, "$1").into_owned();
    current
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(windows)]
struct WindowsOcr;

#[cfg(windows)]
impl OcrRecognizer for WindowsOcr {
    fn recognize_png(&self, png: &[u8]) -> Result<String> {
        use windows::Globalization::Language;
        use windows::Media::Ocr::OcrEngine;

        let bitmap = software_bitmap(png)?;
        let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
            Ok(engine) => engine,
            Err(_) => {
                let mut created = None;
                for tag in ["zh-Hans", "zh-Hant", "en-US"] {
                    if let Ok(language) =
                        Language::CreateLanguage(&windows::core::HSTRING::from(tag))
                    {
                        if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&language) {
                            created = Some(engine);
                            break;
                        }
                    }
                }
                created.ok_or_else(|| {
                    anyhow!("Windows OCR unavailable: no OCR language pack is installed")
                })?
            }
        };
        let request = engine
            .RecognizeAsync(&bitmap)
            .context("Windows OCR failed to start")?;
        while request.Status().context("Windows OCR status failed")?
            == windows_future::AsyncStatus::Started
        {
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let result = request.GetResults().context("Windows OCR failed")?;
        let lines = result.Lines().context("Windows OCR lines unavailable")?;
        let mut text = String::new();
        for index in 0..lines.Size().context("Windows OCR line count unavailable")? {
            let line = lines.GetAt(index).context("Windows OCR line unavailable")?;
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(
                &line
                    .Text()
                    .context("Windows OCR text unavailable")?
                    .to_string_lossy(),
            );
        }
        Ok(text)
    }

    fn name(&self) -> &'static str {
        "winrt"
    }
}

#[cfg(windows)]
fn software_bitmap(png: &[u8]) -> Result<windows::Graphics::Imaging::SoftwareBitmap> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Security::Cryptography::CryptographicBuffer;

    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder
        .read_info()
        .context("could not decode OCR image PNG")?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| anyhow!("OCR image is too large"))?;
    let mut buffer = vec![0u8; size];
    let info = reader
        .next_frame(&mut buffer)
        .context("could not read OCR image PNG")?;
    if info.bit_depth != png::BitDepth::Eight {
        bail!("OCR image bit depth is not supported (need 8-bit)");
    }
    let source = &buffer[..info.buffer_size()];
    let mut bgra = Vec::with_capacity(info.width as usize * info.height as usize * 4);
    match info.color_type {
        png::ColorType::Rgba => {
            for pixel in source.chunks_exact(4) {
                bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
            }
        }
        png::ColorType::Rgb => {
            for pixel in source.chunks_exact(3) {
                bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
        }
        png::ColorType::Grayscale => {
            for &value in source {
                bgra.extend_from_slice(&[value, value, value, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for pixel in source.chunks_exact(2) {
                bgra.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]]);
            }
        }
        other => bail!("OCR image color type is not supported: {other:?}"),
    }
    let width = i32::try_from(info.width).context("OCR image width out of range")?;
    let height = i32::try_from(info.height).context("OCR image height out of range")?;
    let buffer = CryptographicBuffer::CreateFromByteArray(&bgra)
        .context("could not create OCR image buffer")?;
    SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width,
        height,
        BitmapAlphaMode::Ignore,
    )
    .context("could not create OCR bitmap")
}

struct TesseractCli;

impl TesseractCli {
    fn recognize(&self, png: &[u8]) -> Result<String> {
        let path = std::env::temp_dir().join(format!("opencot-ocr-{}.png", Uuid::new_v4()));
        {
            let mut file = std::fs::File::create(&path)
                .with_context(|| format!("could not create OCR temp file {}", path.display()))?;
            file.write_all(png).context("could not write OCR image")?;
        }
        let output = Command::new("tesseract")
            .arg(&path)
            .arg("stdout")
            .arg("--psm")
            .arg("6")
            .output();
        let _ = std::fs::remove_file(&path);
        let output = output.context("could not run tesseract")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tesseract failed: {}", stderr.trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

impl OcrRecognizer for TesseractCli {
    fn recognize_png(&self, png: &[u8]) -> Result<String> {
        self.recognize(png)
    }

    fn name(&self) -> &'static str {
        "tesseract"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_cjk_spacing_and_punctuation() {
        assert_eq!(
            normalize_ocr_text("知 识 库 检 索\n\n  数据 库 , （ 测 试 ）"),
            "知识库检索\n数据库, （测试）"
        );
        assert_eq!(normalize_ocr_text("a  b\n\n\nc"), "a  b\nc");
    }

    #[test]
    fn chained_backend_falls_through_failures() {
        struct Failing;
        impl OcrRecognizer for Failing {
            fn recognize_png(&self, _png: &[u8]) -> Result<String> {
                bail!("nope")
            }
        }
        struct Working;
        impl OcrRecognizer for Working {
            fn recognize_png(&self, _png: &[u8]) -> Result<String> {
                Ok("ok text".to_string())
            }
        }
        let chain = ChainedOcr {
            backends: vec![Box::new(Failing), Box::new(Working)],
        };
        assert_eq!(chain.recognize_png(&[1, 2, 3]).unwrap(), "ok text");
    }

    #[test]
    #[ignore = "requires a system OCR backend and OPENCOT_TEST_OCR_PNG"]
    fn recognizes_a_real_png_with_the_system_backend() {
        let path = std::env::var("OPENCOT_TEST_OCR_PNG").expect("OPENCOT_TEST_OCR_PNG");
        let png = std::fs::read(&path).expect("read OCR fixture");
        let recognizer = system_recognizer().expect("a system OCR backend");
        let text = recognizer
            .recognize_png(&png)
            .expect("OCR recognizes the fixture");
        assert!(!text.trim().is_empty(), "OCR returned empty text");
    }
}
