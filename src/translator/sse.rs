/// Byte-level Server-Sent Events line decoder.
/// Splits on `b'\n'` BEFORE UTF-8 decoding so multi-byte characters split across
/// TCP chunks never produce replacement characters or garbled JSON.
#[derive(Default)]
pub struct SseLineDecoder {
    buf: Vec<u8>,
}

impl SseLineDecoder {
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut lines = Vec::new();
        let mut start = 0;
        for (idx, &b) in self.buf.iter().enumerate() {
            if b == b'\n' {
                let mut slice = &self.buf[start..idx];
                if slice.ends_with(b"\r") {
                    slice = &slice[..slice.len() - 1];
                }
                lines.push(String::from_utf8_lossy(slice).into_owned());
                start = idx + 1;
            }
        }
        if start > 0 {
            self.buf.drain(..start);
        }
        lines
    }

    pub fn finish(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        let mut slice = self.buf.as_slice();
        if slice.ends_with(b"\r") {
            slice = &slice[..slice.len() - 1];
        }
        let line = String::from_utf8_lossy(slice).into_owned();
        self.buf.clear();
        Some(line)
    }
}

/// Truncate an API error body safely on Unicode character boundaries.
pub fn truncate_error_body(err_text: &str) -> String {
    if err_text.chars().count() > 200 {
        format!("{}...", err_text.chars().take(200).collect::<String>())
    } else {
        err_text.to_string()
    }
}
