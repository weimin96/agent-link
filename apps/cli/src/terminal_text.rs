/// Incremental plain-text rendering of untrusted terminal output. Keep the
/// parser state across transport chunks: do not execute cursor movements,
/// device queries, title changes or OSC clipboard commands, and never print
/// their parameters/payload as if they were shell text. No escape payload is
/// buffered, so even an unterminated control string uses constant space.
#[derive(Clone, Copy, Default)]
enum TerminalTextState {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    ControlString {
        osc: bool,
        escape: bool,
    },
}

#[derive(Default)]
pub(crate) struct SafeTerminalText {
    pending: Vec<u8>,
    state: TerminalTextState,
}
impl SafeTerminalText {
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut text = String::new();
        let mut consumed = 0;
        loop {
            match std::str::from_utf8(&self.pending[consumed..]) {
                Ok(valid) => {
                    text.push_str(valid);
                    consumed = self.pending.len();
                    break;
                }
                Err(e) => {
                    let n = e.valid_up_to();
                    if let Ok(valid) = std::str::from_utf8(&self.pending[consumed..consumed + n]) {
                        text.push_str(valid);
                    }
                    consumed += n;
                    if let Some(invalid) = e.error_len() {
                        text.push('�');
                        consumed += invalid;
                    } else {
                        break;
                    }
                }
            }
        }
        self.pending.drain(..consumed);
        let mut safe = String::new();
        for ch in text.chars() {
            self.render(ch, &mut safe);
        }
        safe
    }

    /// Finish a stream without leaking the tail of an incomplete control sequence.
    pub(crate) fn finish(&mut self) -> &'static str {
        let incomplete =
            !self.pending.is_empty() && matches!(self.state, TerminalTextState::Ground);
        self.pending.clear();
        self.state = TerminalTextState::Ground;
        if incomplete {
            "�"
        } else {
            ""
        }
    }

    fn render(&mut self, ch: char, safe: &mut String) {
        use TerminalTextState::{ControlString, Csi, Escape, EscapeIntermediate, Ground};
        // CAN and SUB cancel incomplete ANSI sequences without producing text.
        if matches!(ch, '\u{18}' | '\u{1a}') {
            self.state = Ground;
            return;
        }
        match self.state {
            ControlString { osc, escape } => {
                // OSC accepts BEL or ST; the other string controls require ST.
                // Embedded sequences, newlines and payload remain invisible.
                if ch == '\u{9c}' || (osc && ch == '\x07') || (escape && ch == '\\') {
                    self.state = Ground;
                } else {
                    self.state = ControlString {
                        osc,
                        escape: ch == '\x1b',
                    };
                }
            }
            Escape => {
                self.state = match ch {
                    '[' => Csi,
                    ']' => ControlString {
                        osc: true,
                        escape: false,
                    },
                    'P' | 'X' | '^' | '_' => ControlString {
                        osc: false,
                        escape: false,
                    },
                    '\x1b' => Escape,
                    '\x20'..='\x2f' => EscapeIntermediate,
                    '\x30'..='\x7e' => Ground,
                    // Invalid escape continuation is ordinary text when safe.
                    _ => {
                        self.state = Ground;
                        self.render_ground(ch, safe);
                        return;
                    }
                };
            }
            EscapeIntermediate => match ch {
                '\x20'..='\x2f' => {}
                '\x30'..='\x7e' => self.state = Ground,
                '\x1b' => self.state = Escape,
                _ => {
                    self.state = Ground;
                    self.render_ground(ch, safe);
                }
            },
            Csi => match ch {
                // All CSI parameters, private modes and intermediates are discarded.
                '\x20'..='\x3f' => {}
                '\x40'..='\x7e' => self.state = Ground,
                '\x1b' => self.state = Escape,
                '\u{90}' | '\u{98}' | '\u{9b}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => {
                    self.state = Ground;
                    self.render_ground(ch, safe);
                }
                _ if ch.is_control() => {}
                _ => {
                    self.state = Ground;
                    self.render_ground(ch, safe);
                }
            },
            Ground => self.render_ground(ch, safe),
        }
    }

    fn render_ground(&mut self, ch: char, safe: &mut String) {
        use TerminalTextState::{ControlString, Csi, Escape};
        match ch {
            '\x1b' => self.state = Escape,
            '\u{9b}' => self.state = Csi,
            '\u{9d}' => {
                self.state = ControlString {
                    osc: true,
                    escape: false,
                }
            }
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => {
                self.state = ControlString {
                    osc: false,
                    escape: false,
                };
            }
            '\n' | '\t' => safe.push(ch),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                safe.extend(ch.escape_default());
            }
            _ if ch.is_control() => {}
            _ => safe.push(ch),
        }
    }
}

#[cfg(test)]
mod terminal_text_tests {
    use super::SafeTerminalText;
    #[test]
    fn safe_decoder_preserves_split_utf8_and_removes_complete_sequences() {
        let mut display = SafeTerminalText::default();
        let bytes = "中".as_bytes();
        assert_eq!(display.feed(&bytes[..1]), "");
        assert_eq!(display.feed(&bytes[1..]), "中");
        assert_eq!(display.feed(b"\x1b]52;c;secret\x07\r\n"), "\n");
        assert_eq!(display.feed(b"\x1b[31mred\x1b[0m"), "red");
        assert_eq!(display.feed(b"\x1bPdevice query\x1b\\done"), "done");
        assert_eq!(display.feed(&bytes[..1]), "");
        assert_eq!(display.finish(), "�");
        assert_eq!(display.feed(b"\x1b]incomplete"), "");
        assert_eq!(display.feed(&bytes[..1]), "");
        assert_eq!(display.finish(), "");
    }

    #[test]
    fn conpty_output_is_readable_under_every_chunk_boundary() {
        // Synthetic fixture of the Windows startup controls visible in the
        // screenshot, followed by regular prompt, UTF-8 and SSH output.
        let data = "\x1b[?9001h\x1b[?1004h\x1b[m\x1b]0;Administrator: cmd.exe\x07\x1b[?25h\x1b[K\x1b[2;26HD:\\project>ssh dasusm-test\r\n\x1b[?25l中文\x1b[?25h\r\n\x1b]52;c;private-clipboard\x1b\\\x1bPdevice-data\x1b\\Password: ";
        let expected = "D:\\project>ssh dasusm-test\n中文\nPassword: ";
        for offset in 0..=data.len() {
            let mut decoder = SafeTerminalText::default();
            let mut actual = decoder.feed(&data.as_bytes()[..offset]);
            actual.push_str(&decoder.feed(&data.as_bytes()[offset..]));
            assert_eq!(actual, expected, "split at {offset}");
        }
        let mut decoder = SafeTerminalText::default();
        let actual: String = data
            .as_bytes()
            .iter()
            .map(|b| decoder.feed(&[*b]))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn control_strings_stay_hidden_until_terminated_and_bidi_is_inert() {
        let mut display = SafeTerminalText::default();
        assert_eq!(display.feed(b"before\x1b]52;"), "before");
        for _ in 0..128 {
            assert_eq!(display.feed(b"hidden\x1b[31m\n"), "");
        }
        assert_eq!(display.feed(b"\x1b"), "");
        assert_eq!(display.feed(b"\\after"), "after");
        assert_eq!(
            display.feed("\u{9b}31mvisible\u{9d}title\u{9c}\u{202e}".as_bytes()),
            "visible\\u{202e}"
        );
        assert_eq!(display.feed(b"\x1b[?25\x18ok\x07\x08"), "ok");
        assert_eq!(
            display.feed("\x1b[\u{9d}52;c;hidden\u{9c}ok".as_bytes()),
            "ok"
        );
    }
}
