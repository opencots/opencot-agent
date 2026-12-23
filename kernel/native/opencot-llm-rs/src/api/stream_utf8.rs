// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

// HTTP boundaries do not imply Unicode boundaries. Keep at most the
// unfinished final scalar, leaving SSE framing to the provider.
#[derive(Default)]
pub(super) struct Decoder {
    tail: Vec<u8>,
}

impl Decoder {
    pub(super) fn append(
        &mut self,
        out: &mut String,
        chunk: &[u8],
    ) -> Result<(), std::str::Utf8Error> {
        let mut joined;
        let bytes = if self.tail.is_empty() {
            chunk
        } else {
            joined = std::mem::take(&mut self.tail);
            joined.extend_from_slice(chunk);
            joined.as_slice()
        };
        match std::str::from_utf8(bytes) {
            Ok(text) => out.push_str(text),
            Err(e) if e.error_len().is_none() => {
                let (prefix, tail) = bytes.split_at(e.valid_up_to());
                out.push_str(std::str::from_utf8(prefix)?);
                self.tail = tail.to_vec();
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    pub(super) fn incomplete(&self) -> bool {
        !self.tail.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::Decoder;

    #[test]
    fn every_split_and_single_byte_chunks() {
        let s = "data: {\"text\":\"中文 · é 🐜 **段落**\"}\r\n\r\ndata: [DONE]\n\n";
        for split in 0..=s.len() {
            let mut decoder = Decoder::default();
            let mut result = String::new();
            let (a, b) = s.as_bytes().split_at(split);
            decoder.append(&mut result, a).unwrap();
            decoder.append(&mut result, &[]).unwrap();
            assert!(decoder.tail.len() <= 3);
            decoder.append(&mut result, b).unwrap();
            assert!(!decoder.incomplete());
            assert_eq!(result, s);
        }
        let mut decoder = Decoder::default();
        let mut result = String::new();
        for byte in s.as_bytes().chunks(1) {
            decoder.append(&mut result, byte).unwrap();
        }
        assert_eq!(result, s);
    }

    #[test]
    fn distinguish_truncation_and_invalid_data() {
        let mut d = Decoder::default();
        let mut out = String::new();
        d.append(&mut out, b"abc\xf0\x9f").unwrap();
        assert_eq!(out, "abc");
        assert!(d.incomplete());
        assert!(d.append(&mut out, b"x").is_err());
        assert!(Decoder::default().append(&mut out, b"\xff").is_err());
    }
}
