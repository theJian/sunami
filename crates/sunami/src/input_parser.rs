use sunami_proto::{KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEvent, MouseEventKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTerminalInput {
    Key(KeyEvent),
    Text(String),
    Mouse(MouseEvent),
    Focus(bool),
    Paste(String),
}

/// Streaming parser for Kitty keyboard protocol (`CSI u`), `SGR-Pixels` mouse (`1016`),
/// bracketed paste (`2004`), focus events (`1004`), legacy fallback sequences, and UTF-8 IME text.
#[derive(Debug, Default)]
pub struct InputParser {
    buf: Vec<u8>,
    in_paste: bool,
    paste_buf: Vec<u8>,
}

impl InputParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<ParsedTerminalInput> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();

        loop {
            if self.in_paste {
                if let Some(end_idx) = find_subslice(&self.buf, b"\x1b[201~") {
                    self.paste_buf.extend_from_slice(&self.buf[..end_idx]);
                    self.buf.drain(..end_idx + 6);
                    self.in_paste = false;
                    let text = String::from_utf8_lossy(&self.paste_buf).to_string();
                    self.paste_buf.clear();
                    if !text.is_empty() {
                        events.push(ParsedTerminalInput::Paste(text));
                    }
                    continue;
                } else {
                    // Hold back up to 5 trailing bytes in case `\x1b[201~` spans reads.
                    let safe_len = self.buf.len().saturating_sub(5);
                    if safe_len > 0 {
                        self.paste_buf.extend_from_slice(&self.buf[..safe_len]);
                        self.buf.drain(..safe_len);
                    }
                    break;
                }
            }

            if self.buf.is_empty() {
                break;
            }

            if self.buf[0] == 0x1b {
                if self.buf.len() == 1 {
                    // Wait for following bytes (flush_pending_escape handles standalone Esc).
                    break;
                }
                match self.buf[1] {
                    b'[' => {
                        if let Some((consumed, maybe_ev)) = self.try_parse_csi() {
                            self.buf.drain(..consumed);
                            if let Some(ev) = maybe_ev {
                                events.push(ev);
                            }
                            continue;
                        }
                        break; // Incomplete CSI sequence; wait for more bytes.
                    }
                    b'O' => {
                        if self.buf.len() < 3 {
                            break;
                        }
                        let ch = self.buf[2];
                        self.buf.drain(..3);
                        if let Some(code) = match ch {
                            b'P' => Some(KeyCode::F(1)),
                            b'Q' => Some(KeyCode::F(2)),
                            b'R' => Some(KeyCode::F(3)),
                            b'S' => Some(KeyCode::F(4)),
                            b'H' => Some(KeyCode::Home),
                            b'F' => Some(KeyCode::End),
                            b'A' => Some(KeyCode::Up),
                            b'B' => Some(KeyCode::Down),
                            b'C' => Some(KeyCode::Right),
                            b'D' => Some(KeyCode::Left),
                            _ => None,
                        } {
                            events.push(ParsedTerminalInput::Key(KeyEvent {
                                code,
                                modifiers: Modifiers::none(),
                                kind: KeyEventKind::Press,
                                text: None,
                            }));
                        }
                        continue;
                    }
                    _ => {
                        // Alt+<char> legacy fallback (`\x1b` followed by UTF-8 char).
                        if let Some((ch, width)) = decode_first_utf8(&self.buf[1..]) {
                            self.buf.drain(..1 + width);
                            events.push(ParsedTerminalInput::Key(KeyEvent {
                                code: KeyCode::Char(ch),
                                modifiers: Modifiers {
                                    alt: true,
                                    ..Modifiers::none()
                                },
                                kind: KeyEventKind::Press,
                                text: None,
                            }));
                            continue;
                        }
                        break;
                    }
                }
            } else if self.buf[0] < 0x20 || self.buf[0] == 0x7f {
                let b = self.buf.remove(0);
                if let Some(ev) = parse_control_byte(b) {
                    events.push(ParsedTerminalInput::Key(ev));
                }
            } else {
                // Consume contiguous UTF-8 text chunk up to next ESC or control byte.
                let end = self
                    .buf
                    .iter()
                    .position(|&b| b == 0x1b || b < 0x20 || b == 0x7f)
                    .unwrap_or(self.buf.len());
                let valid_len = utf8_complete_prefix_len(&self.buf[..end]);
                if valid_len == 0 {
                    break; // Incomplete multi-byte UTF-8 sequence.
                }
                let text = String::from_utf8_lossy(&self.buf[..valid_len]).to_string();
                self.buf.drain(..valid_len);

                let mut chars = text.chars();
                if let (Some(c), None) = (chars.next(), chars.next())
                    && c.is_ascii()
                {
                    let code = if c == ' ' {
                        KeyCode::Space
                    } else {
                        KeyCode::Char(c)
                    };
                    events.push(ParsedTerminalInput::Key(KeyEvent {
                        code,
                        modifiers: Modifiers {
                            shift: c.is_ascii_uppercase(),
                            ..Modifiers::none()
                        },
                        kind: KeyEventKind::Press,
                        text: Some(text),
                    }));
                } else {
                    events.push(ParsedTerminalInput::Text(text));
                }
            }
        }

        events
    }

    /// Returns whether a lone leading ESC byte is waiting to disambiguate.
    pub fn has_pending_escape(&self) -> bool {
        self.buf == [0x1b]
    }

    /// Flushes a lone `\x1b` sitting at the buffer head after an escape idle timeout.
    pub fn flush_pending_escape(&mut self) -> Option<ParsedTerminalInput> {
        if self.buf == [0x1b] {
            self.buf.clear();
            return Some(ParsedTerminalInput::Key(KeyEvent {
                code: KeyCode::Escape,
                modifiers: Modifiers::none(),
                kind: KeyEventKind::Press,
                text: None,
            }));
        }
        None
    }

    fn try_parse_csi(&mut self) -> Option<(usize, Option<ParsedTerminalInput>)> {
        let mut i = 2usize;
        while i < self.buf.len() {
            let b = self.buf[i];
            if (0x40..=0x7e).contains(&b) {
                let consumed = i + 1;
                let params = String::from_utf8_lossy(&self.buf[2..i]).to_string();
                let final_byte = b as char;

                if final_byte == '~' && params == "200" {
                    self.in_paste = true;
                    return Some((consumed, None));
                }
                if final_byte == 'I' && params.is_empty() {
                    return Some((consumed, Some(ParsedTerminalInput::Focus(true))));
                }
                if final_byte == 'O' && params.is_empty() {
                    return Some((consumed, Some(ParsedTerminalInput::Focus(false))));
                }
                if params.starts_with('<') && (final_byte == 'M' || final_byte == 'm') {
                    let ev = parse_sgr_mouse(&params[1..], final_byte == 'm')
                        .map(ParsedTerminalInput::Mouse);
                    return Some((consumed, ev));
                }
                if final_byte == 'u' {
                    let ev = parse_kitty_u(&params).map(ParsedTerminalInput::Key);
                    return Some((consumed, ev));
                }
                let ev = parse_legacy_csi(&params, final_byte).map(ParsedTerminalInput::Key);
                return Some((consumed, ev));
            }
            i += 1;
        }
        None
    }
}

fn parse_control_byte(b: u8) -> Option<KeyEvent> {
    let (code, ctrl) = match b {
        b'\r' | b'\n' => (KeyCode::Enter, false),
        b'\t' => (KeyCode::Tab, false),
        0x7f | 0x08 => (KeyCode::Backspace, false),
        1..=26 => (KeyCode::Char((b'a' + b - 1) as char), true),
        _ => return None,
    };
    Some(KeyEvent {
        code,
        modifiers: Modifiers {
            ctrl,
            ..Modifiers::none()
        },
        kind: KeyEventKind::Press,
        text: None,
    })
}

fn parse_kitty_u(params: &str) -> Option<KeyEvent> {
    let mut parts = params.split(';');
    let key_part = parts.next()?;
    let mod_part = parts.next().unwrap_or("1");
    let text_part = parts.next();

    let mut key_sub = key_part.split(':');
    let code_num: u32 = key_sub.next()?.parse().ok()?;
    let shifted_num: Option<u32> = key_sub.next().and_then(|s| s.parse().ok());

    let mut mod_sub = mod_part.split(':');
    let raw_mods: u32 = mod_sub.next()?.parse().ok()?;
    let event_type_num: u32 = mod_sub.next().and_then(|s| s.parse().ok()).unwrap_or(1);

    let mask = raw_mods.saturating_sub(1);
    let modifiers = Modifiers {
        shift: (mask & 1) != 0,
        alt: (mask & 2) != 0,
        ctrl: (mask & 4) != 0,
        meta: (mask & 8) != 0,
    };
    let kind = match event_type_num {
        2 => KeyEventKind::Repeat,
        3 => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    };

    let effective_cp = if modifiers.shift && !modifiers.ctrl && !modifiers.alt && !modifiers.meta {
        shifted_num.unwrap_or(code_num)
    } else {
        code_num
    };

    let code = kitty_codepoint_to_keycode(effective_cp)?;
    let text = text_part.and_then(|tp| {
        let mut s = String::new();
        for cp_str in tp.split(':') {
            if let Ok(cp) = cp_str.parse::<u32>()
                && let Some(ch) = char::from_u32(cp)
            {
                s.push(ch);
            }
        }
        (!s.is_empty()).then_some(s)
    });

    Some(KeyEvent {
        code,
        modifiers,
        kind,
        text,
    })
}

fn kitty_codepoint_to_keycode(cp: u32) -> Option<KeyCode> {
    match cp {
        9 => Some(KeyCode::Tab),
        13 => Some(KeyCode::Enter),
        27 => Some(KeyCode::Escape),
        32 => Some(KeyCode::Space),
        127 | 8 => Some(KeyCode::Backspace),
        // Kitty functional key PUA range (57344..57455).
        57358 => Some(KeyCode::Escape),
        57359 => Some(KeyCode::Enter),
        57360 => Some(KeyCode::Tab),
        57361 => Some(KeyCode::Backspace),
        57362 => Some(KeyCode::Insert),
        57363 => Some(KeyCode::Delete),
        57364 => Some(KeyCode::Left),
        57365 => Some(KeyCode::Right),
        57366 => Some(KeyCode::Up),
        57367 => Some(KeyCode::Down),
        57368 => Some(KeyCode::PageUp),
        57369 => Some(KeyCode::PageDown),
        57370 => Some(KeyCode::Home),
        57371 => Some(KeyCode::End),
        57376..=57399 => Some(KeyCode::F((cp - 57376 + 1) as u8)),
        other => char::from_u32(other).map(KeyCode::Char),
    }
}

fn parse_legacy_csi(params: &str, final_byte: char) -> Option<KeyEvent> {
    let mut parts = params.split(';');
    let first = parts.next().unwrap_or("");
    let mod_field = parts.next().unwrap_or("1");
    let raw_mods: u32 = mod_field.split(':').next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let mask = raw_mods.saturating_sub(1);
    let modifiers = Modifiers {
        shift: (mask & 1) != 0,
        alt: (mask & 2) != 0,
        ctrl: (mask & 4) != 0,
        meta: (mask & 8) != 0,
    };

    let code = match final_byte {
        'A' => KeyCode::Up,
        'B' => KeyCode::Down,
        'C' => KeyCode::Right,
        'D' => KeyCode::Left,
        'H' => KeyCode::Home,
        'F' => KeyCode::End,
        'Z' => KeyCode::BackTab,
        'P' => KeyCode::F(1),
        'Q' => KeyCode::F(2),
        'R' => KeyCode::F(3),
        'S' => KeyCode::F(4),
        '~' => match first {
            "1" | "7" => KeyCode::Home,
            "2" => KeyCode::Insert,
            "3" => KeyCode::Delete,
            "4" | "8" => KeyCode::End,
            "5" => KeyCode::PageUp,
            "6" => KeyCode::PageDown,
            "15" => KeyCode::F(5),
            "17" => KeyCode::F(6),
            "18" => KeyCode::F(7),
            "19" => KeyCode::F(8),
            "20" => KeyCode::F(9),
            "21" => KeyCode::F(10),
            "23" => KeyCode::F(11),
            "24" => KeyCode::F(12),
            _ => return None,
        },
        _ => return None,
    };

    Some(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        text: None,
    })
}

fn parse_sgr_mouse(params: &str, is_release: bool) -> Option<MouseEvent> {
    let mut parts = params.split(';');
    let b: u32 = parts.next()?.parse().ok()?;
    let x_px: u32 = parts.next()?.parse().ok()?;
    let y_px: u32 = parts.next()?.parse().ok()?;

    let modifiers = Modifiers {
        shift: (b & 4) != 0,
        alt: (b & 8) != 0,
        ctrl: (b & 16) != 0,
        meta: false,
    };

    let motion = (b & 32) != 0;
    let wheel = (b & 64) != 0;
    let low = b & 3;

    if wheel {
        let (button, delta_x, delta_y) = match low {
            0 => (MouseButton::WheelUp, 0, 120),
            1 => (MouseButton::WheelDown, 0, -120),
            2 => (MouseButton::WheelLeft, 120, 0),
            _ => (MouseButton::WheelRight, -120, 0),
        };
        return Some(MouseEvent {
            kind: MouseEventKind::Wheel,
            button,
            x_px,
            y_px,
            modifiers,
            delta_x,
            delta_y,
        });
    }

    let button = match low {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        _ => MouseButton::None,
    };
    let kind = if motion {
        if button == MouseButton::None {
            MouseEventKind::Move
        } else {
            MouseEventKind::Drag
        }
    } else if is_release {
        MouseEventKind::Up
    } else {
        MouseEventKind::Down
    };

    Some(MouseEvent {
        kind,
        button,
        x_px,
        y_px,
        modifiers,
        delta_x: 0,
        delta_y: 0,
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn decode_first_utf8(bytes: &[u8]) -> Option<(char, usize)> {
    let len = utf8_complete_prefix_len(bytes);
    if len == 0 {
        return None;
    }
    let s = std::str::from_utf8(&bytes[..len]).ok()?;
    let ch = s.chars().next()?;
    Some((ch, ch.len_utf8()))
}

fn utf8_complete_prefix_len(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(e) => {
            let valid = e.valid_up_to();
            if valid > 0 {
                valid
            } else if e.error_len().is_some() {
                1 // Invalid byte; advance past it.
            } else {
                0 // Incomplete trailing sequence.
            }
        }
    }
}
