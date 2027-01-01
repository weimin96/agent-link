//! Per-stream bounded logical-line sanitization. Never release bytes before a
//! complete line has been checked; arbitrary pipe chunk boundaries are not
//! credential or UTF-8 boundaries. This is pattern-based minimization, not a
//! guarantee that arbitrary program output contains no unlabelled secrets.

pub const MAX_LOG_LINE_BYTES: usize = 8 * 1024;
const PEM_BEGIN: &[u8] = b"-----BEGIN ";

#[derive(Default)]
pub(crate) struct SanitizedBatch {
    pub text: String,
    pub omitted_bytes: usize,
}

enum PemState {
    Label(String),
    Uncertain,
}

#[derive(Default)]
pub(crate) struct StreamLogRedactor {
    pending: Vec<u8>,
    line_bytes: usize,
    oversized: bool,
    potential_begin: bool,
    tail: Vec<u8>,
    pem: Option<PemState>,
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn sensitive_name(name: &str) -> bool {
    let name = name
        .trim_start_matches('-')
        .to_ascii_uppercase()
        .replace('-', "_");
    matches!(
        name.as_str(),
        "TOKEN"
            | "SECRET"
            | "PASSWORD"
            | "PASSWD"
            | "API_KEY"
            | "APIKEY"
            | "PRIVATE_KEY"
            | "ACCESS_KEY"
            | "AUTHORIZATION"
            | "COOKIE"
            | "SET_COOKIE"
            | "CREDENTIAL"
            | "CREDENTIALS"
    ) || [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "PRIVATE_KEY",
        "ACCESS_KEY",
        "SIGNING_KEY",
    ]
    .iter()
    .any(|ending| name.ends_with(ending))
}

fn skip_horizontal_space(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    pos
}

// Find the *earliest* sensitive field, not the first marker in a priority list.
// Every returned index follows ASCII bytes, so is on a valid UTF-8 boundary.
fn credential_cut(line: &str) -> Option<usize> {
    let data = line.as_bytes();
    let mut i = 0;
    while i < data.len() {
        if !is_word_byte(data[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < data.len() && is_word_byte(data[i]) {
            i += 1;
        }
        let name = &line[start..i];
        if name.eq_ignore_ascii_case("bearer")
            && data.get(i).is_some_and(|b| matches!(b, b' ' | b'\t'))
        {
            return Some(skip_horizontal_space(data, i));
        }
        if !sensitive_name(name) {
            continue;
        }
        let mut separator = i;
        if data
            .get(separator)
            .is_some_and(|b| matches!(b, b'"' | b'\''))
        {
            separator += 1;
        }
        let after_space = skip_horizontal_space(data, separator);
        if data
            .get(after_space)
            .is_some_and(|b| matches!(b, b':' | b'='))
        {
            let value = skip_horizontal_space(data, after_space + 1);
            if name.eq_ignore_ascii_case("authorization")
                && data
                    .get(value..value + 6)
                    .is_some_and(|v| v.eq_ignore_ascii_case(b"bearer"))
                && data
                    .get(value + 6)
                    .is_some_and(|b| matches!(b, b' ' | b'\t'))
            {
                return Some(skip_horizontal_space(data, value + 6));
            }
            return Some(value);
        }
        if name.starts_with("--") && after_space > separator {
            return Some(after_space);
        }
    }
    None
}

fn has_begin(bytes: &[u8]) -> bool {
    bytes
        .windows(PEM_BEGIN.len())
        .any(|window| window.eq_ignore_ascii_case(PEM_BEGIN))
}

fn pem_label(line: &str) -> Option<String> {
    let upper = line.to_ascii_uppercase();
    let start = upper.find("-----BEGIN ")? + "-----BEGIN ".len();
    let end = upper[start..].find("-----")? + start;
    let label = &upper[start..end];
    if label.is_empty()
        || label.len() > 64
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-')
    {
        return None;
    }
    Some(label.to_owned())
}

impl StreamLogRedactor {
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> SanitizedBatch {
        let mut batch = SanitizedBatch::default();
        for &byte in bytes {
            self.line_bytes = self.line_bytes.saturating_add(1);
            if !self.oversized && self.pending.len() < MAX_LOG_LINE_BYTES {
                self.pending.push(byte);
            } else {
                if !self.oversized {
                    self.oversized = true;
                    self.potential_begin = has_begin(&self.pending);
                    let from = self.pending.len().saturating_sub(PEM_BEGIN.len() - 1);
                    self.tail.extend_from_slice(&self.pending[from..]);
                }
                if !self.potential_begin {
                    self.tail.push(byte);
                    if self.tail.len() >= PEM_BEGIN.len() {
                        if self.tail.eq_ignore_ascii_case(PEM_BEGIN) {
                            self.potential_begin = true;
                        } else {
                            self.tail.remove(0);
                        }
                    }
                }
            }
            if byte == b'\n' {
                self.finish_line(&mut batch);
            }
        }
        batch
    }

    /// Only call on confirmed pipe EOF. On an interrupted pipe discard pending
    /// bytes instead of releasing an unchecked fragment.
    pub(crate) fn finish(&mut self) -> SanitizedBatch {
        let mut batch = SanitizedBatch::default();
        if self.line_bytes != 0 {
            self.finish_line(&mut batch);
        }
        batch
    }

    pub(crate) fn discard(&mut self) -> SanitizedBatch {
        let omitted_bytes = self.line_bytes;
        self.reset_line();
        SanitizedBatch {
            text: String::new(),
            omitted_bytes,
        }
    }

    fn reset_line(&mut self) {
        self.pending.clear();
        self.line_bytes = 0;
        self.oversized = false;
        self.potential_begin = false;
        self.tail.clear();
    }

    fn finish_line(&mut self, batch: &mut SanitizedBatch) {
        let begin = self.potential_begin || has_begin(&self.pending);
        if self.oversized {
            if begin && self.pem.is_none() {
                self.pem = Some(PemState::Uncertain);
            }
            if self.pem.is_none() {
                batch.text.push_str("[REDACTED: oversized log line]\n");
            }
            batch.omitted_bytes = batch.omitted_bytes.saturating_add(self.line_bytes);
            self.reset_line();
            return;
        }
        let Ok(line) = std::str::from_utf8(&self.pending) else {
            if begin && self.pem.is_none() {
                self.pem = Some(PemState::Uncertain);
            }
            if self.pem.is_none() {
                batch.text.push_str("[REDACTED: invalid UTF-8 log line]\n");
            }
            batch.omitted_bytes = batch.omitted_bytes.saturating_add(self.line_bytes);
            self.reset_line();
            return;
        };
        let body = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);
        let suffix = &line[body.len()..];
        let unsafe_control = body.chars().any(|c| {
            (c.is_control() && c != '\t')
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        });
        if let Some(pem) = &self.pem {
            // Do not exit a block on malformed/oversized/control-bearing data.
            if !unsafe_control
                && !begin
                && matches!(pem,PemState::Label(label) if body.trim().eq_ignore_ascii_case(&format!("-----END {label}-----")))
            {
                self.pem = None;
            }
            batch.omitted_bytes = batch.omitted_bytes.saturating_add(self.line_bytes);
        } else if begin {
            self.pem = Some(if unsafe_control {
                PemState::Uncertain
            } else {
                pem_label(body).map_or(PemState::Uncertain, PemState::Label)
            });
            batch.text.push_str("[REDACTED: PEM block]\n");
            batch.omitted_bytes = batch.omitted_bytes.saturating_add(self.line_bytes);
        } else if unsafe_control {
            batch
                .text
                .push_str("[REDACTED: unsupported control characters]\n");
            batch.omitted_bytes = batch.omitted_bytes.saturating_add(self.line_bytes);
        } else if let Some(cut) = credential_cut(body) {
            batch.text.push_str(&body[..cut]);
            batch.text.push_str("[REDACTED]");
            batch.text.push_str(suffix);
        } else {
            batch.text.push_str(line);
        }
        self.reset_line();
    }
}

pub fn redact_sensitive_output(input: &str) -> String {
    let mut redactor = StreamLogRedactor::default();
    let mut output = redactor.feed(input.as_bytes()).text;
    output.push_str(&redactor.finish().text);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_byte_boundary_preserves_utf8_and_redacts_all_labelled_secrets() {
        let raw="中文🙂\r\nPASSWORD = FIXTURE_FIRST TOKEN=FIXTURE_SECOND\nAuthorization: Bearer FIXTURE_BEARER\n{\"client_secret\": \"FIXTURE_JSON\"}\n--api-key FIXTURE_CLI\n尾部🙂";
        let expected = redact_sensitive_output(raw);
        assert!(expected.contains("中文🙂\r\n"));
        assert!(expected.ends_with("尾部🙂"));
        assert!(!expected.contains("FIXTURE_"));
        for split in 0..=raw.len() {
            let mut stream = StreamLogRedactor::default();
            let mut output = stream.feed(&raw.as_bytes()[..split]).text;
            output.push_str(&stream.feed(&raw.as_bytes()[split..]).text);
            output.push_str(&stream.finish().text);
            assert_eq!(output, expected);
        }
    }
    #[test]
    fn private_blocks_malformed_and_oversized_lines_are_withheld() {
        let mut stream = StreamLogRedactor::default();
        let mut output = stream
            .feed(b"-----BEGIN PRIVATE KEY-----\nFIXTURE_BLOCK")
            .text;
        output.push_str(&stream.feed(b"\n-----END PRIVATE KEY-----\nnormal\n").text);
        let long = format!(
            "{}TOKEN=FIXTURE_LONG\nfollowing\n",
            "x".repeat(MAX_LOG_LINE_BYTES + 2)
        );
        let result = stream.feed(long.as_bytes());
        assert!(result.omitted_bytes > MAX_LOG_LINE_BYTES);
        output.push_str(&result.text);
        output.push_str(
            &stream
                .feed(b"TOK\x1b[31mEN=FIXTURE_CONTROL\ninvalid\xffFIXTURE_INVALID\n")
                .text,
        );
        output.push_str(&stream.finish().text);
        assert!(!output.contains("FIXTURE_"));
        assert!(output.contains("normal\nfollowing") || output.contains("following\n"));
        assert!(output.contains("oversized log line"));
    }
    #[test]
    fn oversized_hidden_begin_boundary_suppresses_uncertain_remainder() {
        let mut stream = StreamLogRedactor::default();
        let long = format!("{}-----BE", "a".repeat(MAX_LOG_LINE_BYTES + 3));
        assert!(stream.feed(long.as_bytes()).text.is_empty());
        let batch = stream.feed(b"GIN PRIVATE KEY-----\nFIXTURE_SECRET\n");
        assert!(!batch.text.contains("FIXTURE_SECRET"));
        assert!(batch.omitted_bytes > MAX_LOG_LINE_BYTES);
    }
    #[test]
    fn unconfirmed_eof_never_exposes_partial_line() {
        let mut stream = StreamLogRedactor::default();
        assert!(stream.feed(b"PASSWORD=FIXTURE_PARTIAL").text.is_empty());
        assert!(stream.discard().omitted_bytes > 0);
        assert!(stream.finish().text.is_empty());
    }
}
