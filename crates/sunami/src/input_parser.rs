use std::time::{Duration, Instant};
use sunami_proto::{KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEvent, MouseEventKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTerminalInput {
    Key(KeyEvent),
    Text(String),
    Mouse(MouseEvent),
    Focus(bool),
    Paste(String),
    Resize {
        cols: u16,
        rows: u16,
        width_px: u16,
        height_px: u16,
    },
    CellSize {
        cell_w: u16,
        cell_h: u16,
    },
}

/// Streaming parser for Kitty keyboard protocol (`CSI u`), `SGR-Pixels` / `SGR-Cells` mouse,
/// in-band resize (`CSI 48t` / `CSI 6t`), bracketed paste (`2004`), focus events (`1004`),
/// legacy fallback sequences, and UTF-8 IME text.
#[derive(Debug)]
pub struct InputParser {
    buf: Vec<u8>,
    in_paste: bool,
    paste_buf: Vec<u8>,
    background_deadline: Option<Instant>,
    background_dark: Option<bool>,
    discarding_background: bool,
    mouse_pixels: bool,
    cell_size: (u16, u16),
}

impl Default for InputParser {
    fn default() -> Self {
        Self {
            buf: Vec::new(),
            in_paste: false,
            paste_buf: Vec::new(),
            background_deadline: None,
            background_dark: None,
            discarding_background: false,
            mouse_pixels: true,
            cell_size: (10, 20),
        }
    }
}

impl InputParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capabilities(mouse_pixels: bool, cell_size: (u16, u16)) -> Self {
        Self {
            mouse_pixels,
            cell_size: (cell_size.0.max(1), cell_size.1.max(1)),
            ..Self::default()
        }
    }

    pub fn set_mouse_pixels(&mut self, enabled: bool) {
        self.mouse_pixels = enabled;
    }

    pub fn set_cell_size(&mut self, cell_w: u16, cell_h: u16) {
        self.cell_size = (cell_w.max(1), cell_h.max(1));
    }

    pub fn query_background(&mut self) -> &'static [u8] {
        self.background_dark = None;
        self.background_deadline = Some(Instant::now() + Duration::from_millis(250));
        b"\x1b]11;?\x07"
    }

    pub fn take_background_dark(&mut self) -> Option<bool> {
        self.background_dark.take()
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
                    let text = normalize_newlines(String::from_utf8_lossy(&self.paste_buf).into_owned());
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

            if self.discarding_background || self.buf.starts_with(b"\x1b]11;") {
                const MAX_REPLY: usize = 64;
                let end = self.buf.iter().enumerate().find_map(|(i, byte)| match byte {
                    7 => Some((i, i + 1)),
                    b'\\' if i > 0 && self.buf[i - 1] == 0x1b => Some((i - 1, i + 1)),
                    _ => None,
                });
                if let Some((end, consumed)) = end {
                    if self.background_deadline.take().is_some_and(|t| Instant::now() < t)
                        && !self.discarding_background && end <= MAX_REPLY
                    {
                        self.background_dark = background_is_dark(&self.buf[5..end]);
                    }
                    self.discarding_background = false;
                    self.buf.drain(..consumed);
                    continue;
                }
                if self.buf.len() > MAX_REPLY {
                    self.discarding_background = true;
                    let keep = usize::from(self.buf.last() == Some(&0x1b));
                    self.buf.drain(..self.buf.len() - keep);
                }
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
                    b'_' | b']' | b'P' | b'X' | b'^' => {
                        if let Some(consumed) = consume_string_sequence(&self.buf) {
                            self.buf.drain(..consumed);
                            continue;
                        }
                        break; // Incomplete string sequence; wait for terminator.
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
                    b if b < 0x80 => {
                        self.buf.drain(..2);
                        if let Some(mut ev) = parse_alt_ascii_byte(b) {
                            ev.modifiers.alt = true;
                            events.push(ParsedTerminalInput::Key(ev));
                        }
                        continue;
                    }
                    _ => {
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
            } else if self.buf[0] < 0x80 {
                // Emit each printable ASCII byte as an individual Key event so
                // coalesced reads (e.g. "gt", "ZQ") drive multi-key chords.
                let c = self.buf.remove(0) as char;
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
                    text: Some(c.to_string()),
                }));
            } else {
                // Consume contiguous non-ASCII UTF-8 text chunk (e.g. IME input).
                let end = self
                    .buf
                    .iter()
                    .position(|&b| b < 0x80)
                    .unwrap_or(self.buf.len());
                let valid_len = utf8_complete_prefix_len(&self.buf[..end]);
                if valid_len == 0 {
                    break; // Incomplete multi-byte UTF-8 sequence.
                }
                let text = String::from_utf8_lossy(&self.buf[..valid_len]).to_string();
                self.buf.drain(..valid_len);
                events.push(ParsedTerminalInput::Text(text));
            }
        }

        events
    }

    /// Returns whether a lone leading ESC byte is waiting to disambiguate.
    pub fn has_pending_escape(&self) -> bool {
        !self.discarding_background && self.buf == [0x1b]
    }

    /// Flushes a lone `\x1b` sitting at the buffer head after an escape idle timeout.
    pub fn flush_pending_escape(&mut self) -> Option<ParsedTerminalInput> {
        if self.has_pending_escape() {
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
                    let ev = parse_sgr_mouse(
                        &params[1..],
                        final_byte == 'm',
                        self.mouse_pixels,
                        self.cell_size,
                    )
                    .map(ParsedTerminalInput::Mouse);
                    return Some((consumed, ev));
                }
                if params.starts_with('?') && matches!(final_byte, 'u' | 'y' | 'c' | 'n') {
                    // Late terminal query response (Kitty keyboard, DECRQM, DA1, palette): discard silently.
                    return Some((consumed, None));
                }
                if final_byte == 't' {
                    if let Some(resize) = parse_in_band_resize(&params) {
                        return Some((consumed, Some(resize)));
                    }
                    if let Some(cell) = parse_cell_size_report(&params) {
                        self.set_cell_size(cell.0, cell.1);
                        return Some((
                            consumed,
                            Some(ParsedTerminalInput::CellSize {
                                cell_w: cell.0,
                                cell_h: cell.1,
                            }),
                        ));
                    }
                    return Some((consumed, None));
                }
                if final_byte == 'u' {
                    let ev = parse_kitty_u(&params).map(ParsedTerminalInput::Key);
                    return Some((consumed, ev));
                }
                let ev = parse_legacy_csi(&params, final_byte).map(ParsedTerminalInput::Key);
                return Some((consumed, ev));
            }
            if i - 2 > 1024 {
                return Some((i + 1, None));
            }
            i += 1;
        }
        None
    }
}

fn consume_string_sequence(buf: &[u8]) -> Option<usize> {
    let mut i = 2usize;
    let is_osc = buf[1] == b']';
    while i < buf.len() {
        match buf[i] {
            0x07 if is_osc => return Some(i + 1),
            0x1b => {
                if i + 1 >= buf.len() {
                    return None;
                }
                if buf[i + 1] == b'\\' {
                    return Some(i + 2);
                }
                i += 1;
            }
            _ if i > 16384 => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn normalize_newlines(text: String) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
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

fn parse_alt_ascii_byte(b: u8) -> Option<KeyEvent> {
    if b == 0x1b {
        return Some(KeyEvent {
            code: KeyCode::Escape,
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        });
    }
    if let Some(ev) = parse_control_byte(b) {
        return Some(ev);
    }
    if (0x20..=0x7e).contains(&b) {
        let ch = b as char;
        return Some(KeyEvent {
            code: if ch == ' ' {
                KeyCode::Space
            } else {
                KeyCode::Char(ch)
            },
            modifiers: Modifiers {
                shift: ch.is_ascii_uppercase(),
                ..Modifiers::none()
            },
            kind: KeyEventKind::Press,
            text: None,
        });
    }
    None
}

fn parse_in_band_resize(params: &str) -> Option<ParsedTerminalInput> {
    let mut fields = params.split(';').map(|f| {
        let digits: String = f.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u16>().ok()
    });
    if fields.next()?? != 48 {
        return None;
    }
    let rows = fields.next()??;
    let cols = fields.next()??;
    let height_px = fields.next().flatten().unwrap_or(0);
    let width_px = fields.next().flatten().unwrap_or(0);
    if rows == 0 || cols == 0 {
        return None;
    }
    Some(ParsedTerminalInput::Resize {
        cols,
        rows,
        width_px,
        height_px,
    })
}

fn parse_cell_size_report(params: &str) -> Option<(u16, u16)> {
    let mut fields = params.split(';').map(|f| {
        let digits: String = f.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u16>().ok()
    });
    if fields.next()?? != 6 {
        return None;
    }
    let h = fields.next()??;
    let w = fields.next()??;
    (w > 0 && h > 0).then_some((w, h))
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
    let raw_mods: u32 = mod_sub.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let event_type_num: u32 = mod_sub.next().and_then(|s| s.parse().ok()).unwrap_or(1);

    let mask = raw_mods.saturating_sub(1);
    let mut modifiers = Modifiers {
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
    } else if modifiers.shift && modifiers.alt && !modifiers.ctrl && !modifiers.meta {
        if let Some(sc) = shifted_num.and_then(char::from_u32)
            && sc.is_ascii_graphic()
            && !sc.is_ascii_alphabetic()
        {
            modifiers.shift = false;
            sc as u32
        } else if shifted_num.is_none()
            && let Some(ch) = char::from_u32(code_num)
            && "~|{}<+_>\":?!@#$%^&*()".contains(ch)
        {
            modifiers.shift = false;
            code_num
        } else {
            code_num
        }
    } else {
        code_num
    };

    let raw_code = kitty_codepoint_to_keycode(effective_cp)?;
    let code = if raw_code == KeyCode::Tab
        && modifiers.shift
        && !modifiers.ctrl
        && !modifiers.alt
        && !modifiers.meta
    {
        modifiers.shift = false;
        KeyCode::BackTab
    } else {
        raw_code
    };
    let text = text_part.and_then(|tp| {
        let mut s = String::new();
        for cp_str in tp.split(':') {
            if let Ok(cp) = cp_str.parse::<u32>()
                && let Some(ch) = char::from_u32(cp)
                && !ch.is_control()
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
        0 => None,
        9 => Some(KeyCode::Tab),
        13 | 57414 => Some(KeyCode::Enter),
        27 => Some(KeyCode::Escape),
        32 => Some(KeyCode::Space),
        8 | 127 => Some(KeyCode::Backspace),
        // Official Kitty PUA functional & keypad key ranges (ignores bare modifiers).
        57364..=57398 => Some(KeyCode::F((cp - 57363) as u8)),
        57399..=57408 => char::from_digit(cp - 57399, 10).map(KeyCode::Char),
        57409 => Some(KeyCode::Char('.')),
        57410 => Some(KeyCode::Char('/')),
        57411 => Some(KeyCode::Char('*')),
        57412 => Some(KeyCode::Char('-')),
        57413 => Some(KeyCode::Char('+')),
        57415 => Some(KeyCode::Char('=')),
        57417 => Some(KeyCode::Left),
        57418 => Some(KeyCode::Right),
        57419 => Some(KeyCode::Up),
        57420 => Some(KeyCode::Down),
        57421 => Some(KeyCode::PageUp),
        57422 => Some(KeyCode::PageDown),
        57423 => Some(KeyCode::Home),
        57424 => Some(KeyCode::End),
        57425 => Some(KeyCode::Insert),
        57426 => Some(KeyCode::Delete),
        57344..=63743 => None,
        other => char::from_u32(other).map(KeyCode::Char),
    }
}

fn parse_legacy_csi(params: &str, final_byte: char) -> Option<KeyEvent> {
    let mut parts = params.split(';');
    let first = parts.next().unwrap_or("");
    let mod_field = parts.next().unwrap_or("1");
    let mut mod_sub = mod_field.split(':');
    let raw_mods: u32 = mod_sub.next().and_then(|s| s.parse().ok()).unwrap_or(1);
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

    if final_byte == '~' && first == "27" {
        // xterm modifyOtherKeys: `CSI 27 ; mods ; codepoint ~`.
        let cp: u32 = parts.next()?.parse().ok()?;
        let code = kitty_codepoint_to_keycode(cp)?;
        return Some(KeyEvent {
            code,
            modifiers,
            kind,
            text: None,
        });
    }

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
            "11" => KeyCode::F(1),
            "12" => KeyCode::F(2),
            "13" => KeyCode::F(3),
            "14" => KeyCode::F(4),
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
        kind,
        text: None,
    })
}

const WHEEL_STEP_PX: i32 = 40;

fn parse_sgr_mouse(
    params: &str,
    is_release: bool,
    mouse_pixels: bool,
    cell_size: (u16, u16),
) -> Option<MouseEvent> {
    let mut parts = params.split(';');
    let b: u32 = parts.next()?.parse().ok()?;
    let raw_x: i32 = parts.next()?.parse().ok()?;
    let raw_y: i32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || b >= 128 {
        // Extended buttons must never alias a primary click.
        return None;
    }

    let coordinate = |raw: i32, cell: u16| {
        let index = raw.max(1) as u32 - 1;
        let size = if mouse_pixels { 1 } else { u32::from(cell.max(1)) };
        index.saturating_mul(size).saturating_add(size / 2)
    };
    let x_px = coordinate(raw_x, cell_size.0);
    let y_px = coordinate(raw_y, cell_size.1);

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
        if is_release || motion {
            return None;
        }
        let (button, delta_x, delta_y) = match (low, modifiers.shift) {
            (0, false) => (MouseButton::WheelUp, 0, WHEEL_STEP_PX),
            (1, false) => (MouseButton::WheelDown, 0, -WHEEL_STEP_PX),
            (0 | 2, _) => (MouseButton::WheelLeft, WHEEL_STEP_PX, 0),
            _ => (MouseButton::WheelRight, -WHEEL_STEP_PX, 0),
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
        _ if motion => MouseButton::None,
        _ => return None,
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

fn background_is_dark(payload: &[u8]) -> Option<bool> {
    let mut channels = std::str::from_utf8(payload).ok()?.strip_prefix("rgb:")?.split('/');
    let mut component = || {
        let hex = channels.next()?;
        if !(1..=4).contains(&hex.len()) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u16::from_str_radix(hex, 16).ok()? as f64 / (16u32.pow(hex.len() as u32) - 1) as f64;
        Some(if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) })
    };
    let luminance = 0.2126 * component()? + 0.7152 * component()? + 0.0722 * component()?;
    let white_contrast = 1.05 / (luminance + 0.05);
    let black_contrast = (luminance + 0.05) / 0.05;
    channels.next().is_none().then_some(white_contrast > black_contrast)
}

#[cfg(test)]
mod background_tests {
    use super::*;

    #[test]
    fn only_fresh_background_reports_are_used() {
        let mut parser = InputParser::new();
        for (rgb, expected) in [("0/00/0000", Some(true)), ("ffff/fff/ff", Some(false)),
            ("zz/0/0", None), ("f/f/f/f", None)] {
            assert_eq!(parser.query_background(), b"\x1b]11;?\x07");
            let reply = format!("\x1b]11;rgb:{rgb}\x1b\\");
            for byte in reply.bytes() {
                assert!(parser.feed(&[byte]).is_empty());
            }
            assert_eq!(parser.take_background_dark(), expected);
        }
        parser.query_background();
        let keys = parser.feed(b"a\x1b]11;rgb:00/00/00\x07b");
        assert_eq!(keys, InputParser::new().feed(b"ab"));
        assert_eq!(parser.take_background_dark(), Some(true));
        parser.query_background();
        parser.background_deadline = Some(Instant::now());
        assert!(parser.feed(b"\x1b]11;rgb:00/00/00\x07").is_empty());
        assert_eq!(parser.take_background_dark(), None);
        parser.query_background();
        assert_eq!(parser.feed(b"\x1b[200~\x1b]11;rgb:f/f/f\x07\x1b[201~"),
            [ParsedTerminalInput::Paste("\x1b]11;rgb:f/f/f\x07".into())]);
        assert_eq!(parser.take_background_dark(), None);
    }

    #[test]
    fn oversized_background_cannot_emit_keys() {
        let mut parser = InputParser::new();
        let mut reply = b"\x1b]11;rgb:".to_vec();
        reply.extend(vec![b'a'; 20_000]);
        assert!(parser.feed(&reply).is_empty());
        assert!(parser.feed(b"ignored\x07").is_empty());
    }
}
