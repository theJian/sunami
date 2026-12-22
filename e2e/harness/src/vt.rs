#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code)]

pub mod ffi {
    include!(concat!(env!("OUT_DIR"), "/ghostty_vt_bindings.rs"));
}

use std::ffi::c_void;
use std::fs;
use std::io::Cursor;
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Once;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const DEFAULT_KITTY_STORAGE_LIMIT: u64 = 64 * 1024 * 1024;
const MAX_PENDING_FILTER_CSI: usize = 256;

const fn dec_mode(value: u16) -> ffi::GhosttyMode {
    value & 0x7FFF
}

const MODE_CURSOR_VISIBLE: ffi::GhosttyMode = dec_mode(25);
const MODE_ALT_SCREEN_LEGACY: ffi::GhosttyMode = dec_mode(47);
const MODE_MOUSE_X10: ffi::GhosttyMode = dec_mode(9);
const MODE_MOUSE_NORMAL: ffi::GhosttyMode = dec_mode(1000);
const MODE_MOUSE_BUTTON: ffi::GhosttyMode = dec_mode(1002);
const MODE_MOUSE_ANY: ffi::GhosttyMode = dec_mode(1003);
const MODE_FOCUS_EVENT: ffi::GhosttyMode = dec_mode(1004);
const MODE_MOUSE_SGR: ffi::GhosttyMode = dec_mode(1006);
const MODE_MOUSE_SGR_PIXELS: ffi::GhosttyMode = dec_mode(1016);
const MODE_ALT_SCREEN: ffi::GhosttyMode = dec_mode(1047);
const MODE_ALT_SCREEN_SAVE: ffi::GhosttyMode = dec_mode(1049);
const MODE_BRACKETED_PASTE: ffi::GhosttyMode = dec_mode(2004);

static SYS_INIT: Once = Once::new();

fn ensure_sys_init() {
    SYS_INIT.call_once(|| unsafe {
        let rc = ffi::ghostty_sys_set(
            ffi::GhosttySysOption_GHOSTTY_SYS_OPT_DECODE_PNG,
            decode_png_cb as *const c_void,
        );
        assert_eq!(
            rc,
            ffi::GhosttyResult_GHOSTTY_SUCCESS,
            "failed to register Ghostty PNG decoder"
        );
    });
}

unsafe extern "C" fn decode_png_cb(
    _userdata: *mut c_void,
    allocator: *const ffi::GhosttyAllocator,
    data: *const u8,
    data_len: usize,
    out: *mut ffi::GhosttySysImage,
) -> bool {
    if data.is_null() || out.is_null() || data_len == 0 {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts(data, data_len) };
    let Ok((width, height, rgba)) = decode_png_to_rgba(slice) else {
        return false;
    };
    let ptr = unsafe { ffi::ghostty_alloc(allocator, rgba.len()) };
    if ptr.is_null() {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(rgba.as_ptr(), ptr, rgba.len());
        (*out).width = width;
        (*out).height = height;
        (*out).data = ptr;
        (*out).data_len = rgba.len();
    }
    true
}

fn decode_png_to_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info()?;
    let size = reader
        .output_buffer_size()
        .context("decoded PNG is too large")?;
    let mut buf = vec![0u8; size];
    let info = reader.next_frame(&mut buf)?;
    let raw = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize).saturating_mul(info.height as usize);
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in raw.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in raw.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => bail!("unsupported decoded PNG color type: {other:?}"),
    };
    Ok((info.width, info.height, rgba))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VtProfile {
    pub background_replies: std::collections::VecDeque<Option<BackgroundReply>>,
    pub xtversion: Option<String>,
    pub allow_shm: bool,
    pub allow_file: bool,
    pub allow_temp_file: Option<String>,
    pub storage_limit_bytes: u64,
    pub allow_kitty_graphics: bool,
    pub allow_kitty_keyboard: bool,
    pub allow_mouse_pixels: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundReply {
    value: String,
    #[serde(default)]
    delay_ms: u64,
}

impl Default for VtProfile {
    fn default() -> Self {
        Self {
            background_replies: Default::default(),
            xtversion: Some("ghostty 1.3.1".to_string()),
            allow_shm: true,
            allow_file: true,
            allow_temp_file: None,
            storage_limit_bytes: DEFAULT_KITTY_STORAGE_LIMIT,
            allow_kitty_graphics: true,
            allow_kitty_keyboard: true,
            allow_mouse_pixels: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModesSnapshot {
    pub alt_screen: bool,
    pub cursor_visible: bool,
    pub mouse_tracking: bool,
    pub mouse_sgr: bool,
    pub mouse_pixels: bool,
    pub pointer_shape: Option<String>,
    pub pointer_writes: usize,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub kitty_keyboard: u8,
    pub progress: Option<u8>,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub text: String,
    pub modes: ModesSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementInfo {
    pub image_id: u32,
    pub placement_id: u32,
    pub is_virtual: bool,
    pub z: i32,
    pub x_offset: u32,
    pub y_offset: u32,
    pub viewport_visible: bool,
    pub viewport_col: i32,
    pub viewport_row: i32,
    pub grid_cols: u32,
    pub grid_rows: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub format: String,
    pub generation: u64,
    pub pixel_hash: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PixelSample {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
    pub image_id: u32,
    pub placement_id: u32,
    pub z: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DumpArtifactsResult {
    pub screen_file: String,
    pub placements_file: String,
    pub png_files: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MouseReq {
    pub action: String,
    #[serde(default)]
    pub button: Option<String>,
    #[serde(default)]
    pub steps: Option<u32>,
    #[serde(default)]
    pub x_px: Option<f32>,
    #[serde(default)]
    pub y_px: Option<f32>,
    #[serde(default)]
    pub col: Option<u16>,
    #[serde(default)]
    pub row: Option<u16>,
    #[serde(default)]
    pub mods: Vec<String>,
}

struct CallbackState {
    write_fd: Option<RawFd>,
    captured_pty_writes: Vec<u8>,
    progress: Option<u8>,
    xtversion: Option<String>,
    cols: u16,
    rows: u16,
    cell_w: u16,
    cell_h: u16,
}

impl CallbackState {
    fn write_reply(&mut self, data: &[u8]) {
        if let Some(fd) = self.write_fd {
            write_all_fd(fd, data);
        } else {
            self.captured_pty_writes.extend_from_slice(data);
        }
    }
}

pub(crate) fn write_all_fd(fd: RawFd, mut data: &[u8]) {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr().cast::<c_void>(), data.len()) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == std::io::ErrorKind::WouldBlock {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            break;
        }
        data = &data[n as usize..];
    }
}

unsafe extern "C" fn on_write_pty(
    _terminal: ffi::GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    if userdata.is_null() || data.is_null() || len == 0 {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    state.write_reply(slice);
}

unsafe extern "C" fn on_progress(
    _terminal: ffi::GhosttyTerminal,
    userdata: *mut c_void,
    report: *const ffi::GhosttyTerminalProgressReport,
) {
    if userdata.is_null() || report.is_null() {
        return;
    }
    let state = unsafe { &mut *userdata.cast::<CallbackState>() };
    let report = unsafe { &*report };
    state.progress = match report.state {
        ffi::GhosttyTerminalProgressState_GHOSTTY_TERMINAL_PROGRESS_STATE_REMOVE => None,
        _ => Some(report.progress.max(0) as u8),
    };
}

unsafe extern "C" fn on_xtversion(
    _terminal: ffi::GhosttyTerminal,
    userdata: *mut c_void,
) -> ffi::GhosttyString {
    if userdata.is_null() {
        return ffi::GhosttyString {
            ptr: std::ptr::null(),
            len: 0,
        };
    }
    let state = unsafe { &*(userdata as *const CallbackState) };
    match state.xtversion.as_deref() {
        Some(s) if !s.is_empty() => ffi::GhosttyString {
            ptr: s.as_ptr(),
            len: s.len(),
        },
        _ => ffi::GhosttyString {
            ptr: std::ptr::null(),
            len: 0,
        },
    }
}

unsafe extern "C" fn on_size(
    _terminal: ffi::GhosttyTerminal,
    userdata: *mut c_void,
    out_size: *mut ffi::GhosttySizeReportSize,
) -> bool {
    if userdata.is_null() || out_size.is_null() {
        return false;
    }
    let state = unsafe { &*(userdata as *const CallbackState) };
    unsafe {
        (*out_size).rows = state.rows;
        (*out_size).columns = state.cols;
        (*out_size).cell_width = u32::from(state.cell_w);
        (*out_size).cell_height = u32::from(state.cell_h);
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterStringKind {
    None,
    EscString,
    DropKittyApc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OscScanPhase {
    Idle,
    AfterEsc,
    CheckPrefix(Vec<u8>),
    Collect(Vec<u8>),
    IgnoreOsc,
}

#[derive(Debug, Clone)]
struct OscScanState {
    phase: OscScanPhase,
    pending_esc: bool,
}

impl Default for OscScanState {
    fn default() -> Self {
        Self {
            phase: OscScanPhase::Idle,
            pending_esc: false,
        }
    }
}

struct CapturedPlacement {
    info: PlacementInfo,
    pixels: Vec<u8>,
    bpp: usize,
}

pub struct VtTerminal {
    terminal: ffi::GhosttyTerminal,
    key_encoder: ffi::GhosttyKeyEncoder,
    mouse_encoder: ffi::GhosttyMouseEncoder,
    formatter: ffi::GhosttyFormatter,
    cb_state: *mut CallbackState,
    profile: VtProfile,
    cols: u16,
    rows: u16,
    cell_w: u16,
    cell_h: u16,
    filter_buf: Vec<u8>,
    filter_string: FilterStringKind,
    osc52_copies: Vec<String>,
    pointer_writes: usize,
    osc_scan: OscScanState,
}

unsafe impl Send for VtTerminal {}

impl Drop for VtTerminal {
    fn drop(&mut self) {
        unsafe {
            if !self.formatter.is_null() {
                ffi::ghostty_formatter_free(self.formatter);
            }
            if !self.mouse_encoder.is_null() {
                ffi::ghostty_mouse_encoder_free(self.mouse_encoder);
            }
            if !self.key_encoder.is_null() {
                ffi::ghostty_key_encoder_free(self.key_encoder);
            }
            if !self.terminal.is_null() {
                ffi::ghostty_terminal_free(self.terminal);
            }
            if !self.cb_state.is_null() {
                drop(Box::from_raw(self.cb_state));
            }
        }
    }
}

fn check_res(res: ffi::GhosttyResult, op: &str) -> Result<()> {
    if res == ffi::GhosttyResult_GHOSTTY_SUCCESS {
        Ok(())
    } else {
        bail!("{op} failed with GhosttyResult({res})")
    }
}

impl VtTerminal {
    pub fn new(
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
        write_fd: Option<RawFd>,
        profile: VtProfile,
    ) -> Result<Self> {
        ensure_sys_init();
        let cols = cols.max(1);
        let rows = rows.max(1);
        let cell_w = cell_w.max(1);
        let cell_h = cell_h.max(1);

        let mut terminal: ffi::GhosttyTerminal = std::ptr::null_mut();
        check_res(
            unsafe { ffi::ghostty_terminal_new(std::ptr::null(), &mut terminal, cols, rows) },
            "ghostty_terminal_new",
        )?;

        let mut key_encoder: ffi::GhosttyKeyEncoder = std::ptr::null_mut();
        if let Err(err) = check_res(
            unsafe { ffi::ghostty_key_encoder_new(std::ptr::null(), &mut key_encoder) },
            "ghostty_key_encoder_new",
        ) {
            unsafe { ffi::ghostty_terminal_free(terminal) };
            return Err(err);
        }

        let mut mouse_encoder: ffi::GhosttyMouseEncoder = std::ptr::null_mut();
        if let Err(err) = check_res(
            unsafe { ffi::ghostty_mouse_encoder_new(std::ptr::null(), &mut mouse_encoder) },
            "ghostty_mouse_encoder_new",
        ) {
            unsafe {
                ffi::ghostty_key_encoder_free(key_encoder);
                ffi::ghostty_terminal_free(terminal);
            }
            return Err(err);
        }

        let mut formatter: ffi::GhosttyFormatter = std::ptr::null_mut();
        if let Err(err) = check_res(
            unsafe { ffi::ghostty_formatter_terminal_new(std::ptr::null(), &mut formatter, terminal) },
            "ghostty_formatter_terminal_new",
        ) {
            unsafe {
                ffi::ghostty_mouse_encoder_free(mouse_encoder);
                ffi::ghostty_key_encoder_free(key_encoder);
                ffi::ghostty_terminal_free(terminal);
            }
            return Err(err);
        }

        let cb_state = Box::into_raw(Box::new(CallbackState {
            write_fd,
            captured_pty_writes: Vec::new(),
            progress: None,
            xtversion: profile.xtversion.clone(),
            cols,
            rows,
            cell_w,
            cell_h,
        }));

        let mut term = Self {
            terminal,
            key_encoder,
            mouse_encoder,
            formatter,
            cb_state,
            profile,
            cols,
            rows,
            cell_w,
            cell_h,
            filter_buf: Vec::new(),
            filter_string: FilterStringKind::None,
            osc52_copies: Vec::new(),
            pointer_writes: 0,
            osc_scan: OscScanState::default(),
        };

        term.configure()?;
        Ok(term)
    }

    fn configure(&mut self) -> Result<()> {
        check_res(
            unsafe {
                ffi::ghostty_terminal_resize(
                    self.terminal,
                    self.cols,
                    self.rows,
                    u32::from(self.cell_w),
                    u32::from(self.cell_h),
                )
            },
            "ghostty_terminal_resize",
        )?;

        unsafe {
            check_res(
                ffi::ghostty_terminal_set(
                    self.terminal,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_USERDATA,
                    self.cb_state.cast::<c_void>(),
                ),
                "OPT_USERDATA",
            )?;
            check_res(
                ffi::ghostty_terminal_set(
                    self.terminal,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                    on_write_pty as *const c_void,
                ),
                "OPT_WRITE_PTY",
            )?;
            check_res(
                ffi::ghostty_terminal_set(
                    self.terminal,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_PROGRESS_REPORT,
                    on_progress as *const c_void,
                ),
                "OPT_PROGRESS_REPORT",
            )?;
            check_res(
                ffi::ghostty_terminal_set(
                    self.terminal,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_XTVERSION,
                    on_xtversion as *const c_void,
                ),
                "OPT_XTVERSION",
            )?;
            check_res(
                ffi::ghostty_terminal_set(
                    self.terminal,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_SIZE,
                    on_size as *const c_void,
                ),
                "OPT_SIZE",
            )?;

            let storage_limit = if self.profile.allow_kitty_graphics {
                self.profile.storage_limit_bytes
            } else {
                0
            };
            check_res(
                ffi::ghostty_terminal_set(
                    self.terminal,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                    (&storage_limit as *const u64).cast::<c_void>(),
                ),
                "OPT_KITTY_IMAGE_STORAGE_LIMIT",
            )?;

            if storage_limit > 0 {
                let shm = self.profile.allow_shm;
                check_res(
                    ffi::ghostty_terminal_set(
                        self.terminal,
                        ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM,
                        (&shm as *const bool).cast::<c_void>(),
                    ),
                    "OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM",
                )?;
                let file = self.profile.allow_file;
                check_res(
                    ffi::ghostty_terminal_set(
                        self.terminal,
                        ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE,
                        (&file as *const bool).cast::<c_void>(),
                    ),
                    "OPT_KITTY_IMAGE_MEDIUM_FILE",
                )?;
                if let Some(dir) = &self.profile.allow_temp_file {
                    let gdir = ffi::GhosttyString {
                        ptr: dir.as_ptr(),
                        len: dir.len(),
                    };
                    check_res(
                        ffi::ghostty_terminal_set(
                            self.terminal,
                            ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE,
                            (&gdir as *const ffi::GhosttyString).cast::<c_void>(),
                        ),
                        "OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE",
                    )?;
                }
            }

            let format = ffi::GhosttyFormatterFormat_GHOSTTY_FORMATTER_FORMAT_PLAIN;
            check_res(
                ffi::ghostty_formatter_set(
                    self.formatter,
                    ffi::GhosttyFormatterOption_GHOSTTY_FORMATTER_OPT_EMIT,
                    (&format as *const ffi::GhosttyFormatterFormat).cast::<c_void>(),
                ),
                "FORMATTER_OPT_EMIT",
            )?;
            let trim = true;
            check_res(
                ffi::ghostty_formatter_set(
                    self.formatter,
                    ffi::GhosttyFormatterOption_GHOSTTY_FORMATTER_OPT_TRIM,
                    (&trim as *const bool).cast::<c_void>(),
                ),
                "FORMATTER_OPT_TRIM",
            )?;
        }

        Ok(())
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) -> Result<()> {
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        self.cell_w = cell_w.max(1);
        self.cell_h = cell_h.max(1);
        unsafe {
            (*self.cb_state).cols = self.cols;
            (*self.cb_state).rows = self.rows;
            (*self.cb_state).cell_w = self.cell_w;
            (*self.cb_state).cell_h = self.cell_h;
            check_res(
                ffi::ghostty_terminal_resize(
                    self.terminal,
                    self.cols,
                    self.rows,
                    u32::from(self.cell_w),
                    u32::from(self.cell_h),
                ),
                "ghostty_terminal_resize",
            )
        }
    }

    pub fn osc52_copies(&self) -> Vec<String> {
        self.osc52_copies.clone()
    }

    fn scan_osc(&mut self, data: &[u8]) {
        const MAX_OSC52_BYTES: usize = 256 * 1024;
        for &b in data {
            if self.osc_scan.pending_esc {
                self.osc_scan.pending_esc = false;
                if b == b'\\' {
                    let prev = std::mem::replace(&mut self.osc_scan.phase, OscScanPhase::Idle);
                    if let OscScanPhase::Collect(buf) = prev {
                        self.record_osc(&buf);
                    }
                    continue;
                }
                if b == b']' {
                    self.osc_scan.phase = OscScanPhase::CheckPrefix(Vec::with_capacity(3));
                    continue;
                }
                if b == 0x1b {
                    self.osc_scan.pending_esc = true;
                    continue;
                }
                self.osc_scan.phase = OscScanPhase::Idle;
                continue;
            }

            match &mut self.osc_scan.phase {
                OscScanPhase::Idle => {
                    if b == 0x1b {
                        self.osc_scan.phase = OscScanPhase::AfterEsc;
                    }
                }
                OscScanPhase::AfterEsc => {
                    if b == b']' {
                        self.osc_scan.phase = OscScanPhase::CheckPrefix(Vec::with_capacity(3));
                    } else if b != 0x1b {
                        self.osc_scan.phase = OscScanPhase::Idle;
                    }
                }
                OscScanPhase::CheckPrefix(prefix) => {
                    if b == 0x07 {
                        self.osc_scan.phase = OscScanPhase::Idle;
                    } else if b == 0x1b {
                        self.osc_scan.pending_esc = true;
                    } else {
                        prefix.push(b);
                        if prefix.len() == 3 {
                            if matches!(prefix.as_slice(), b"52;" | b"22;" | b"11;") {
                                self.osc_scan.phase = OscScanPhase::Collect(std::mem::take(prefix));
                            } else {
                                self.osc_scan.phase = OscScanPhase::IgnoreOsc;
                            }
                        }
                    }
                }
                OscScanPhase::Collect(buf) => {
                    if b == 0x07 {
                        let prev = std::mem::replace(&mut self.osc_scan.phase, OscScanPhase::Idle);
                        if let OscScanPhase::Collect(done) = prev {
                            self.record_osc(&done);
                        }
                    } else if b == 0x1b {
                        self.osc_scan.pending_esc = true;
                    } else if buf.len() < MAX_OSC52_BYTES {
                        buf.push(b);
                    } else {
                        self.osc_scan.phase = OscScanPhase::IgnoreOsc;
                    }
                }
                OscScanPhase::IgnoreOsc => {
                    if b == 0x07 {
                        self.osc_scan.phase = OscScanPhase::Idle;
                    } else if b == 0x1b {
                        self.osc_scan.pending_esc = true;
                    }
                }
            }
        }
    }

    fn record_osc(&mut self, data: &[u8]) {
        if data == b"11;?" {
            if let Some(Some(reply)) = self.profile.background_replies.pop_front() {
                std::thread::sleep(std::time::Duration::from_millis(reply.delay_ms));
                let bytes = format!("\x1b]11;{}\x07", reply.value);
                unsafe { (*self.cb_state).write_reply(bytes.as_bytes()) };
            }
            return;
        }
        if data.starts_with(b"22;") {
            self.pointer_writes += 1;
            return;
        }
        let Some(body) = data.strip_prefix(b"52;") else { return };
        let Some(semi) = body.iter().position(|&b| b == b';') else {
            return;
        };
        let payload = &body[semi + 1..];
        if payload == b"?" {
            return;
        }
        if let Some(decoded) = base64_decode(payload) {
            self.osc52_copies
                .push(String::from_utf8_lossy(&decoded).into_owned());
        }
    }

    pub fn feed(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.scan_osc(data);
        let needs_filter = !self.profile.allow_kitty_graphics
            || !self.profile.allow_kitty_keyboard
            || !self.profile.allow_mouse_pixels
            || self.profile.xtversion.as_deref() == Some("");
        if !needs_filter {
            unsafe {
                ffi::ghostty_terminal_vt_write(self.terminal, data.as_ptr(), data.len());
            }
            return;
        }

        self.filter_buf.extend_from_slice(data);
        let buf = std::mem::take(&mut self.filter_buf);
        let mut out = Vec::with_capacity(buf.len());
        let mut i = 0usize;

        while i < buf.len() {
            if self.filter_string == FilterStringKind::DropKittyApc {
                if buf[i] == 0x07 {
                    self.filter_string = FilterStringKind::None;
                    i += 1;
                    continue;
                }
                if buf[i] == 0x1b {
                    if i + 1 >= buf.len() {
                        self.filter_buf.extend_from_slice(&buf[i..]);
                        break;
                    }
                    if buf[i + 1] == b'\\' {
                        self.filter_string = FilterStringKind::None;
                        i += 2;
                        continue;
                    }
                }
                i += 1;
                continue;
            }

            if self.filter_string == FilterStringKind::EscString {
                if buf[i] == 0x07 {
                    out.push(buf[i]);
                    self.filter_string = FilterStringKind::None;
                    i += 1;
                    continue;
                }
                if buf[i] == 0x1b {
                    if i + 1 >= buf.len() {
                        self.filter_buf.extend_from_slice(&buf[i..]);
                        break;
                    }
                    if buf[i + 1] == b'\\' {
                        out.extend_from_slice(&buf[i..i + 2]);
                        self.filter_string = FilterStringKind::None;
                        i += 2;
                        continue;
                    }
                }
                out.push(buf[i]);
                i += 1;
                continue;
            }

            if buf[i] != 0x1b {
                out.push(buf[i]);
                i += 1;
                continue;
            }

            if i + 1 >= buf.len() {
                self.filter_buf.extend_from_slice(&buf[i..]);
                break;
            }

            match buf[i + 1] {
                b'_' if !self.profile.allow_kitty_graphics => {
                    if i + 2 >= buf.len() {
                        self.filter_buf.extend_from_slice(&buf[i..]);
                        break;
                    }
                    if buf[i + 2] == b'G' {
                        self.filter_string = FilterStringKind::DropKittyApc;
                        i += 3;
                    } else {
                        out.extend_from_slice(&buf[i..i + 2]);
                        self.filter_string = FilterStringKind::EscString;
                        i += 2;
                    }
                }
                b'_' | b']' | b'P' | b'X' | b'^' => {
                    out.extend_from_slice(&buf[i..i + 2]);
                    self.filter_string = FilterStringKind::EscString;
                    i += 2;
                }
                b'[' => {
                    let mut end = None;
                    for (j, &b) in buf.iter().enumerate().skip(i + 2) {
                        if (0x40..=0x7e).contains(&b) {
                            end = Some(j);
                            break;
                        }
                        if b == 0x1b || (j - i) >= MAX_PENDING_FILTER_CSI {
                            break;
                        }
                    }
                    let Some(end_idx) = end else {
                        if buf.len() - i < MAX_PENDING_FILTER_CSI && !buf[i + 2..].contains(&0x1b) {
                            self.filter_buf.extend_from_slice(&buf[i..]);
                            break;
                        }
                        out.push(buf[i]);
                        i += 1;
                        continue;
                    };
                    let params = &buf[i + 2..end_idx];
                    let final_byte = buf[end_idx];
                    self.filter_csi(params, final_byte, &mut out);
                    i = end_idx + 1;
                }
                _ => {
                    out.extend_from_slice(&buf[i..i + 2]);
                    i += 2;
                }
            }
        }

        if !out.is_empty() {
            unsafe {
                ffi::ghostty_terminal_vt_write(self.terminal, out.as_ptr(), out.len());
            }
        }
    }

    fn filter_csi(&mut self, params: &[u8], final_byte: u8, out: &mut Vec<u8>) {
        if !self.profile.allow_kitty_keyboard
            && final_byte == b'u'
            && (params == b"?"
                || params.starts_with(b">")
                || params.starts_with(b"<")
                || params.starts_with(b"="))
        {
            return;
        }

        if !self.profile.allow_mouse_pixels {
            if params == b"?1016$" && final_byte == b'p' {
                unsafe { (*self.cb_state).write_reply(b"\x1b[?1016;0$y") };
                return;
            }
            if params.starts_with(b"?") && (final_byte == b'h' || final_byte == b'l') {
                let parts: Vec<&[u8]> = params[1..]
                    .split(|&b| b == b';')
                    .filter(|p| *p != b"1016")
                    .collect();
                if parts.len() != params[1..].split(|&b| b == b';').count() {
                    if !parts.is_empty() {
                        out.extend_from_slice(b"\x1b[?");
                        for (idx, part) in parts.iter().enumerate() {
                            if idx > 0 {
                                out.push(b';');
                            }
                            out.extend_from_slice(part);
                        }
                        out.push(final_byte);
                    }
                    return;
                }
            }
        }

        if self.profile.xtversion.as_deref() == Some("")
            && final_byte == b'q'
            && (params == b">" || params == b">0")
        {
            return;
        }

        out.extend_from_slice(b"\x1b[");
        out.extend_from_slice(params);
        out.push(final_byte);
    }

    #[cfg(test)]
    pub fn take_captured_pty_writes(&mut self) -> Vec<u8> {
        unsafe { std::mem::take(&mut (*self.cb_state).captured_pty_writes) }
    }

    fn mode(&self, mode: ffi::GhosttyMode) -> bool {
        let mut cfg = ffi::GhosttyTerminalModeConfig { mode, value: false };
        let res = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_MODE,
                (&mut cfg as *mut ffi::GhosttyTerminalModeConfig).cast::<c_void>(),
            )
        };
        res == ffi::GhosttyResult_GHOSTTY_SUCCESS && cfg.value
    }

    pub fn text(&self) -> String {
        let mut needed: usize = 0;
        let res = unsafe {
            ffi::ghostty_formatter_format_buf(self.formatter, std::ptr::null_mut(), 0, &mut needed)
        };
        if res == ffi::GhosttyResult_GHOSTTY_SUCCESS && needed == 0 {
            return String::new();
        }
        if res != ffi::GhosttyResult_GHOSTTY_OUT_OF_SPACE && res != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return String::new();
        }
        let mut buf = vec![0u8; needed];
        let mut written: usize = 0;
        let res2 = unsafe {
            ffi::ghostty_formatter_format_buf(
                self.formatter,
                buf.as_mut_ptr(),
                buf.len(),
                &mut written,
            )
        };
        if res2 != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return String::new();
        }
        buf.truncate(written);
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn pointer_shape(&self) -> Option<String> {
        // GhosttyMouseShape values from ghostty/vt/mouse.h. Read the accepted
        // terminal state so a malformed or unsupported OSC can't pass a test.
        const SHAPES: &[&str] = &[
            "default", "context-menu", "help", "pointer", "progress", "wait", "cell",
            "crosshair", "text", "vertical-text", "alias", "copy", "move", "no-drop",
            "not-allowed", "grab", "grabbing", "all-scroll", "col-resize", "row-resize",
            "n-resize", "e-resize", "s-resize", "w-resize", "ne-resize", "nw-resize",
            "se-resize", "sw-resize", "ew-resize", "ns-resize", "nesw-resize",
            "nwse-resize", "zoom-in", "zoom-out",
        ];
        let mut shape: ffi::GhosttyMouseShape = 0;
        let result = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_MOUSE_SHAPE,
                (&mut shape as *mut ffi::GhosttyMouseShape).cast::<c_void>(),
            )
        };
        if result != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return None;
        }
        SHAPES.get(shape as usize).map(|s| s.to_string())
    }

    pub fn modes(&self) -> ModesSnapshot {
        let mut kitty_flags: u8 = 0;
        unsafe {
            let _ = ffi::ghostty_terminal_get(
                self.terminal,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
                (&mut kitty_flags as *mut u8).cast::<c_void>(),
            );
        }

        let mut mouse_tracking = false;
        unsafe {
            let _ = ffi::ghostty_terminal_get(
                self.terminal,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING,
                (&mut mouse_tracking as *mut bool).cast::<c_void>(),
            );
        }

        let mut title_str = ffi::GhosttyString {
            ptr: std::ptr::null(),
            len: 0,
        };
        let title_res = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_TITLE,
                (&mut title_str as *mut ffi::GhosttyString).cast::<c_void>(),
            )
        };
        let title = if title_res == ffi::GhosttyResult_GHOSTTY_SUCCESS
            && !title_str.ptr.is_null()
            && title_str.len > 0
        {
            let slice = unsafe { std::slice::from_raw_parts(title_str.ptr, title_str.len) };
            String::from_utf8_lossy(slice).into_owned()
        } else {
            String::new()
        };

        ModesSnapshot {
            alt_screen: self.mode(MODE_ALT_SCREEN_SAVE)
                || self.mode(MODE_ALT_SCREEN)
                || self.mode(MODE_ALT_SCREEN_LEGACY),
            cursor_visible: self.mode(MODE_CURSOR_VISIBLE),
            mouse_tracking: mouse_tracking
                || self.mode(MODE_MOUSE_X10)
                || self.mode(MODE_MOUSE_NORMAL)
                || self.mode(MODE_MOUSE_BUTTON)
                || self.mode(MODE_MOUSE_ANY),
            mouse_sgr: self.mode(MODE_MOUSE_SGR),
            mouse_pixels: self.mode(MODE_MOUSE_SGR_PIXELS),
            pointer_shape: self.pointer_shape(),
            pointer_writes: self.pointer_writes,
            bracketed_paste: self.mode(MODE_BRACKETED_PASTE),
            focus_events: self.mode(MODE_FOCUS_EVENT),
            kitty_keyboard: kitty_flags,
            progress: unsafe { (*self.cb_state).progress },
            title,
        }
    }

    pub fn screen(&self) -> ScreenSnapshot {
        ScreenSnapshot {
            cols: self.cols,
            rows: self.rows,
            text: self.text(),
            modes: self.modes(),
        }
    }

    fn collect_placements(&self, include_pixels: bool) -> Vec<CapturedPlacement> {
        let mut graphics: ffi::GhosttyKittyGraphics = std::ptr::null_mut();
        let res = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS,
                (&mut graphics as *mut ffi::GhosttyKittyGraphics).cast::<c_void>(),
            )
        };
        if res != ffi::GhosttyResult_GHOSTTY_SUCCESS || graphics.is_null() {
            return Vec::new();
        }

        let mut iter: ffi::GhosttyKittyGraphicsPlacementIterator = std::ptr::null_mut();
        if unsafe { ffi::ghostty_kitty_graphics_placement_iterator_new(std::ptr::null(), &mut iter) }
            != ffi::GhosttyResult_GHOSTTY_SUCCESS
            || iter.is_null()
        {
            return Vec::new();
        }

        let mut out = Vec::new();
        let pop_res = unsafe {
            ffi::ghostty_kitty_graphics_get(
                graphics,
                ffi::GhosttyKittyGraphicsData_GHOSTTY_KITTY_GRAPHICS_DATA_PLACEMENT_ITERATOR,
                (&mut iter as *mut ffi::GhosttyKittyGraphicsPlacementIterator).cast::<c_void>(),
            )
        };
        if pop_res != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            unsafe { ffi::ghostty_kitty_graphics_placement_iterator_free(iter) };
            return out;
        }

        while unsafe { ffi::ghostty_kitty_graphics_placement_next(iter) } {
            let mut image_id: u32 = 0;
            let mut placement_id: u32 = 0;
            let mut is_virtual = false;
            let mut x_offset: u32 = 0;
            let mut y_offset: u32 = 0;
            let mut z: i32 = 0;

            unsafe {
                let _ = ffi::ghostty_kitty_graphics_placement_get(
                    iter,
                    ffi::GhosttyKittyGraphicsPlacementData_GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IMAGE_ID,
                    (&mut image_id as *mut u32).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_placement_get(
                    iter,
                    ffi::GhosttyKittyGraphicsPlacementData_GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_PLACEMENT_ID,
                    (&mut placement_id as *mut u32).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_placement_get(
                    iter,
                    ffi::GhosttyKittyGraphicsPlacementData_GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IS_VIRTUAL,
                    (&mut is_virtual as *mut bool).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_placement_get(
                    iter,
                    ffi::GhosttyKittyGraphicsPlacementData_GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_X_OFFSET,
                    (&mut x_offset as *mut u32).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_placement_get(
                    iter,
                    ffi::GhosttyKittyGraphicsPlacementData_GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_Y_OFFSET,
                    (&mut y_offset as *mut u32).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_placement_get(
                    iter,
                    ffi::GhosttyKittyGraphicsPlacementData_GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_Z,
                    (&mut z as *mut i32).cast::<c_void>(),
                );
            }

            let image = unsafe { ffi::ghostty_kitty_graphics_image(graphics, image_id) };
            if image.is_null() {
                continue;
            }

            let mut rinfo: ffi::GhosttyKittyGraphicsPlacementRenderInfo =
                unsafe { std::mem::zeroed() };
            rinfo.size = std::mem::size_of::<ffi::GhosttyKittyGraphicsPlacementRenderInfo>();
            let info_res = unsafe {
                ffi::ghostty_kitty_graphics_placement_render_info(
                    iter,
                    image,
                    self.terminal,
                    &mut rinfo,
                )
            };
            if info_res != ffi::GhosttyResult_GHOSTTY_SUCCESS {
                continue;
            }

            let mut image_width: u32 = 0;
            let mut image_height: u32 = 0;
            let mut format_raw: ffi::GhosttyKittyImageFormat =
                ffi::GhosttyKittyImageFormat_GHOSTTY_KITTY_IMAGE_FORMAT_RGBA;
            let mut generation: u64 = 0;
            unsafe {
                let _ = ffi::ghostty_kitty_graphics_image_get(
                    image,
                    ffi::GhosttyKittyGraphicsImageData_GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH,
                    (&mut image_width as *mut u32).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_image_get(
                    image,
                    ffi::GhosttyKittyGraphicsImageData_GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT,
                    (&mut image_height as *mut u32).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_image_get(
                    image,
                    ffi::GhosttyKittyGraphicsImageData_GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT,
                    (&mut format_raw as *mut ffi::GhosttyKittyImageFormat).cast::<c_void>(),
                );
                let _ = ffi::ghostty_kitty_graphics_image_get(
                    image,
                    ffi::GhosttyKittyGraphicsImageData_GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_GENERATION,
                    (&mut generation as *mut u64).cast::<c_void>(),
                );
            }

            let (format_name, bpp) = match format_raw {
                ffi::GhosttyKittyImageFormat_GHOSTTY_KITTY_IMAGE_FORMAT_RGB => ("rgb", 3),
                ffi::GhosttyKittyImageFormat_GHOSTTY_KITTY_IMAGE_FORMAT_RGBA => ("rgba", 4),
                ffi::GhosttyKittyImageFormat_GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA => {
                    ("gray_alpha", 2)
                }
                ffi::GhosttyKittyImageFormat_GHOSTTY_KITTY_IMAGE_FORMAT_GRAY => ("gray", 1),
                _ => ("unknown", 4),
            };

            let mut pixels = Vec::new();
            let mut pixel_hash = String::new();
            let mut pix = ffi::GhosttyString {
                ptr: std::ptr::null(),
                len: 0,
            };
            let pix_res = unsafe {
                ffi::ghostty_kitty_graphics_image_get(
                    image,
                    ffi::GhosttyKittyGraphicsImageData_GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS,
                    (&mut pix as *mut ffi::GhosttyString).cast::<c_void>(),
                )
            };
            if pix_res == ffi::GhosttyResult_GHOSTTY_SUCCESS
                && !pix.ptr.is_null()
                && pix.len > 0
            {
                let slice = unsafe { std::slice::from_raw_parts(pix.ptr, pix.len) };
                pixel_hash = hash_pixels_hex(slice);
                if include_pixels {
                    pixels = slice.to_vec();
                }
            }

            out.push(CapturedPlacement {
                info: PlacementInfo {
                    image_id,
                    placement_id,
                    is_virtual,
                    z,
                    x_offset,
                    y_offset,
                    viewport_visible: rinfo.viewport_visible,
                    viewport_col: rinfo.viewport_col,
                    viewport_row: rinfo.viewport_row,
                    grid_cols: rinfo.grid_cols,
                    grid_rows: rinfo.grid_rows,
                    pixel_width: rinfo.pixel_width,
                    pixel_height: rinfo.pixel_height,
                    source_x: rinfo.source_x,
                    source_y: rinfo.source_y,
                    source_width: rinfo.source_width,
                    source_height: rinfo.source_height,
                    image_width,
                    image_height,
                    format: format_name.to_string(),
                    generation,
                    pixel_hash,
                },
                pixels,
                bpp,
            });
        }

        unsafe { ffi::ghostty_kitty_graphics_placement_iterator_free(iter) };
        out
    }

    pub fn placements(&self) -> Vec<PlacementInfo> {
        self.collect_placements(false)
            .into_iter()
            .map(|p| p.info)
            .collect()
    }

    pub fn pixel_at(&self, x_px: u32, y_px: u32) -> Option<PixelSample> {
        let mut best: Option<(i32, usize, PixelSample)> = None;
        for (idx, cap) in self.collect_placements(true).into_iter().enumerate() {
            let p = &cap.info;
            if !p.viewport_visible
                || p.pixel_width == 0
                || p.pixel_height == 0
                || p.image_width == 0
                || p.image_height == 0
                || cap.pixels.is_empty()
            {
                continue;
            }
            let dest_x = i64::from(p.viewport_col) * i64::from(self.cell_w) + i64::from(p.x_offset);
            let dest_y = i64::from(p.viewport_row) * i64::from(self.cell_h) + i64::from(p.y_offset);
            let px = i64::from(x_px);
            let py = i64::from(y_px);
            if px < dest_x
                || py < dest_y
                || px >= dest_x + i64::from(p.pixel_width)
                || py >= dest_y + i64::from(p.pixel_height)
            {
                continue;
            }

            let lx = (px - dest_x) as u64;
            let ly = (py - dest_y) as u64;
            let sw = u64::from(if p.source_width > 0 {
                p.source_width
            } else {
                p.image_width
            });
            let sh = u64::from(if p.source_height > 0 {
                p.source_height
            } else {
                p.image_height
            });
            let img_x = (u64::from(p.source_x) + lx * sw / u64::from(p.pixel_width))
                .min(u64::from(p.image_width) - 1) as usize;
            let img_y = (u64::from(p.source_y) + ly * sh / u64::from(p.pixel_height))
                .min(u64::from(p.image_height) - 1) as usize;
            let Some([r, g, b, a]) = sample_pixel(&cap.pixels, cap.bpp, p.image_width, img_x, img_y)
            else {
                continue;
            };

            let replace = match &best {
                None => true,
                Some((best_z, best_idx, _)) => (p.z, idx) >= (*best_z, *best_idx),
            };
            if replace {
                best = Some((
                    p.z,
                    idx,
                    PixelSample {
                        r,
                        g,
                        b,
                        a,
                        image_id: p.image_id,
                        placement_id: p.placement_id,
                        z: p.z,
                    },
                ));
            }
        }
        best.map(|(_, _, s)| s)
    }

    pub fn dump_placement_pngs(&self, dir: &Path) -> Result<Vec<String>> {
        fs::create_dir_all(dir)?;
        let mut png_files = Vec::new();
        for (idx, cap) in self.collect_placements(true).into_iter().enumerate() {
            let p = &cap.info;
            if cap.pixels.is_empty() || p.image_width == 0 || p.image_height == 0 {
                continue;
            }
            let sx = p.source_x.min(p.image_width.saturating_sub(1));
            let sy = p.source_y.min(p.image_height.saturating_sub(1));
            let sw = if p.source_width > 0 {
                p.source_width
            } else {
                p.image_width - sx
            }
            .min(p.image_width - sx);
            let sh = if p.source_height > 0 {
                p.source_height
            } else {
                p.image_height - sy
            }
            .min(p.image_height - sy);
            if sw == 0 || sh == 0 {
                continue;
            }

            let mut rgba = Vec::with_capacity((sw as usize) * (sh as usize) * 4);
            for y in sy..(sy + sh) {
                for x in sx..(sx + sw) {
                    let px = sample_pixel(&cap.pixels, cap.bpp, p.image_width, x as usize, y as usize)
                        .unwrap_or([0, 0, 0, 0]);
                    rgba.extend_from_slice(&px);
                }
            }

            let file_path = dir.join(format!(
                "placement-{idx}-img{}-p{}.png",
                p.image_id, p.placement_id
            ));
            let file = fs::File::create(&file_path)
                .with_context(|| format!("create {}", file_path.display()))?;
            let w = std::io::BufWriter::new(file);
            let mut enc = png::Encoder::new(w, sw, sh);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header()?;
            writer.write_image_data(&rgba)?;
            png_files.push(file_path.to_string_lossy().into_owned());
        }
        Ok(png_files)
    }

    pub fn dump_artifacts(&self, dir: &Path) -> Result<DumpArtifactsResult> {
        fs::create_dir_all(dir)?;
        let snap = self.screen();
        let screen_path = dir.join("screen.txt");
        let screen_body = format!(
            "cols={} rows={} modes={}\n---\n{}\n",
            snap.cols,
            snap.rows,
            serde_json::to_string(&snap.modes)?,
            snap.text
        );
        fs::write(&screen_path, screen_body)?;

        let placements_path = dir.join("placements.json");
        let placements = self.placements();
        fs::write(&placements_path, serde_json::to_string_pretty(&placements)?)?;

        let png_files = self.dump_placement_pngs(dir)?;
        Ok(DumpArtifactsResult {
            screen_file: screen_path.to_string_lossy().into_owned(),
            placements_file: placements_path.to_string_lossy().into_owned(),
            png_files,
        })
    }

    pub fn encode_key(&mut self, spec: &str) -> Result<Vec<u8>> {
        let key = parse_key(spec)?;
        self.encode_parsed_key(&key)
    }

    pub fn encode_text_keys(&mut self, text: &str) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for ch in text.chars() {
            let parsed = char_key(ch);
            out.extend_from_slice(&self.encode_parsed_key(&parsed)?);
        }
        Ok(out)
    }

    fn encode_parsed_key(&mut self, key: &ParsedKey) -> Result<Vec<u8>> {
        check_res(
            unsafe { ffi::ghostty_key_encoder_set_from_terminal(self.key_encoder, self.terminal) },
            "ghostty_key_encoder_set_from_terminal",
        )?;

        let mut kitty_flags: u8 = 0;
        unsafe {
            let _ = ffi::ghostty_terminal_get(
                self.terminal,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
                (&mut kitty_flags as *mut u8).cast::<c_void>(),
            );
        }

        let mut bytes = self.encode_single_key_action(
            key,
            ffi::GhosttyKeyAction_GHOSTTY_KEY_ACTION_PRESS,
        )?;

        let alt_only = (key.mods & ffi::GHOSTTY_MODS_ALT as u16) != 0
            && (key.mods & (ffi::GHOSTTY_MODS_CTRL | ffi::GHOSTTY_MODS_SUPER) as u16) == 0;
        if let Some(text) = &key.text {
            if bytes.is_empty() {
                bytes.extend_from_slice(text.as_bytes());
            }
            if alt_only && bytes == text.as_bytes() {
                bytes.insert(0, 0x1b);
            }
        }

        if (kitty_flags & ffi::GHOSTTY_KITTY_KEY_REPORT_EVENTS as u8) != 0 {
            let rel = self.encode_single_key_action(
                key,
                ffi::GhosttyKeyAction_GHOSTTY_KEY_ACTION_RELEASE,
            )?;
            bytes.extend_from_slice(&rel);
        }
        Ok(bytes)
    }

    fn encode_single_key_action(
        &mut self,
        key: &ParsedKey,
        action: ffi::GhosttyKeyAction,
    ) -> Result<Vec<u8>> {
        let mut event: ffi::GhosttyKeyEvent = std::ptr::null_mut();
        check_res(
            unsafe { ffi::ghostty_key_event_new(std::ptr::null(), &mut event) },
            "ghostty_key_event_new",
        )?;

        let result = (|| {
            unsafe {
                check_res(
                    ffi::ghostty_key_event_set_action(event, action),
                    "key_event_set_action",
                )?;
                check_res(
                    ffi::ghostty_key_event_set_key(event, key.key),
                    "key_event_set_key",
                )?;
                check_res(
                    ffi::ghostty_key_event_set_mods(event, key.mods),
                    "key_event_set_mods",
                )?;
                let ctrl_or_super =
                    (key.mods & (ffi::GHOSTTY_MODS_CTRL | ffi::GHOSTTY_MODS_SUPER) as u16) != 0;
                if let Some(text) = &key.text
                    && (!ctrl_or_super || key.key == ffi::GhosttyKey_GHOSTTY_KEY_UNIDENTIFIED)
                {
                    let gs = ffi::GhosttyString {
                        ptr: text.as_ptr(),
                        len: text.len(),
                    };
                    check_res(
                        ffi::ghostty_key_event_set_utf8(event, gs),
                        "key_event_set_utf8",
                    )?;
                }
                if key.unshifted != 0 {
                    check_res(
                        ffi::ghostty_key_event_set_unshifted_codepoint(event, key.unshifted),
                        "key_event_set_unshifted_codepoint",
                    )?;
                }

                let mut buf = [0u8; 128];
                let mut written: usize = 0;
                let res = ffi::ghostty_key_encoder_encode(
                    self.key_encoder,
                    event,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut written,
                );
                if res == ffi::GhosttyResult_GHOSTTY_OUT_OF_SPACE {
                    let mut dyn_buf = vec![0u8; written];
                    check_res(
                        ffi::ghostty_key_encoder_encode(
                            self.key_encoder,
                            event,
                            dyn_buf.as_mut_ptr(),
                            dyn_buf.len(),
                            &mut written,
                        ),
                        "ghostty_key_encoder_encode",
                    )?;
                    dyn_buf.truncate(written);
                    return Ok(dyn_buf);
                }
                check_res(res, "ghostty_key_encoder_encode")?;
                Ok(buf[..written].to_vec())
            }
        })();

        unsafe { ffi::ghostty_key_event_free(event) };
        result
    }

    pub fn encode_mouse(&mut self, req: &MouseReq) -> Result<Vec<u8>> {
        check_res(
            unsafe {
                ffi::ghostty_mouse_encoder_set_from_terminal(self.mouse_encoder, self.terminal)
            },
            "ghostty_mouse_encoder_set_from_terminal",
        )?;

        let size_ctx = ffi::GhosttyMouseEncoderSize {
            size: std::mem::size_of::<ffi::GhosttyMouseEncoderSize>(),
            screen_width: u32::from(self.cols) * u32::from(self.cell_w),
            screen_height: u32::from(self.rows) * u32::from(self.cell_h),
            cell_width: u32::from(self.cell_w),
            cell_height: u32::from(self.cell_h),
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        };
        check_res(
            unsafe {
                ffi::ghostty_mouse_encoder_set(
                    self.mouse_encoder,
                    ffi::GhosttyMouseEncoderOption_GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
                    (&size_ctx as *const ffi::GhosttyMouseEncoderSize).cast::<c_void>(),
                )
            },
            "MOUSE_ENCODER_OPT_SIZE",
        )?;

        let pos = self.resolve_mouse_pos(req)?;
        let mods = parse_mod_list(&req.mods)?;
        let mut out = Vec::new();

        match req.action.as_str() {
            "click" => {
                let btn = parse_mouse_button(req.button.as_deref().unwrap_or("left"))?;
                self.set_any_button_pressed(true)?;
                out.extend_from_slice(&self.encode_single_mouse(
                    ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_PRESS,
                    Some(btn),
                    mods,
                    pos,
                )?);
                self.set_any_button_pressed(false)?;
                out.extend_from_slice(&self.encode_single_mouse(
                    ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_RELEASE,
                    Some(btn),
                    mods,
                    pos,
                )?);
            }
            "down" => {
                let btn = parse_mouse_button(req.button.as_deref().unwrap_or("left"))?;
                self.set_any_button_pressed(true)?;
                out.extend_from_slice(&self.encode_single_mouse(
                    ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_PRESS,
                    Some(btn),
                    mods,
                    pos,
                )?);
            }
            "up" => {
                let btn = parse_mouse_button(req.button.as_deref().unwrap_or("left"))?;
                self.set_any_button_pressed(false)?;
                out.extend_from_slice(&self.encode_single_mouse(
                    ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_RELEASE,
                    Some(btn),
                    mods,
                    pos,
                )?);
            }
            "move" => {
                let btn = req
                    .button
                    .as_deref()
                    .map(parse_mouse_button)
                    .transpose()?;
                self.set_any_button_pressed(btn.is_some())?;
                out.extend_from_slice(&self.encode_single_mouse(
                    ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_MOTION,
                    btn,
                    mods,
                    pos,
                )?);
            }
            "wheel" => {
                let btn = parse_mouse_button(req.button.as_deref().unwrap_or("wheel_down"))?;
                let steps = req.steps.unwrap_or(1).max(1);
                self.set_any_button_pressed(false)?;
                for _ in 0..steps {
                    out.extend_from_slice(&self.encode_single_mouse(
                        ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_PRESS,
                        Some(btn),
                        mods,
                        pos,
                    )?);
                }
            }
            other => bail!("unknown mouse action: {other}"),
        }
        Ok(out)
    }

    fn set_any_button_pressed(&mut self, pressed: bool) -> Result<()> {
        check_res(
            unsafe {
                ffi::ghostty_mouse_encoder_set(
                    self.mouse_encoder,
                    ffi::GhosttyMouseEncoderOption_GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
                    (&pressed as *const bool).cast::<c_void>(),
                )
            },
            "MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED",
        )
    }

    fn resolve_mouse_pos(&self, req: &MouseReq) -> Result<ffi::GhosttyMousePosition> {
        if let (Some(x), Some(y)) = (req.x_px, req.y_px) {
            return Ok(ffi::GhosttyMousePosition { x, y });
        }
        if let (Some(col), Some(row)) = (req.col, req.row) {
            let x = f32::from(col) * f32::from(self.cell_w) + f32::from(self.cell_w) * 0.5;
            let y = f32::from(row) * f32::from(self.cell_h) + f32::from(self.cell_h) * 0.5;
            return Ok(ffi::GhosttyMousePosition { x, y });
        }
        bail!("mouse request requires (xPx, yPx) or (col, row)")
    }

    fn encode_single_mouse(
        &mut self,
        action: ffi::GhosttyMouseAction,
        button: Option<ffi::GhosttyMouseButton>,
        mods: ffi::GhosttyMods,
        pos: ffi::GhosttyMousePosition,
    ) -> Result<Vec<u8>> {
        let mut event: ffi::GhosttyMouseEvent = std::ptr::null_mut();
        check_res(
            unsafe { ffi::ghostty_mouse_event_new(std::ptr::null(), &mut event) },
            "ghostty_mouse_event_new",
        )?;

        let result = (|| {
            unsafe {
                check_res(
                    ffi::ghostty_mouse_event_set_action(event, action),
                    "mouse_event_set_action",
                )?;
                match button {
                    Some(b) => check_res(
                        ffi::ghostty_mouse_event_set_button(event, b),
                        "mouse_event_set_button",
                    )?,
                    None => check_res(
                        ffi::ghostty_mouse_event_clear_button(event),
                        "mouse_event_clear_button",
                    )?,
                }
                check_res(
                    ffi::ghostty_mouse_event_set_mods(event, mods),
                    "mouse_event_set_mods",
                )?;
                check_res(
                    ffi::ghostty_mouse_event_set_position(event, pos),
                    "mouse_event_set_position",
                )?;

                let mut buf = [0u8; 128];
                let mut written: usize = 0;
                check_res(
                    ffi::ghostty_mouse_encoder_encode(
                        self.mouse_encoder,
                        event,
                        buf.as_mut_ptr(),
                        buf.len(),
                        &mut written,
                    ),
                    "ghostty_mouse_encoder_encode",
                )?;
                Ok(buf[..written].to_vec())
            }
        })();

        unsafe { ffi::ghostty_mouse_event_free(event) };
        result
    }

    pub fn encode_paste(&self, text: &str) -> Result<Vec<u8>> {
        let bracketed = self.mode(MODE_BRACKETED_PASTE);
        let mut raw = text.as_bytes().to_vec();
        let mut needed: usize = 0;
        let res = unsafe {
            ffi::ghostty_paste_encode(
                raw.as_mut_ptr().cast::<std::os::raw::c_char>(),
                raw.len(),
                bracketed,
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        if res == ffi::GhosttyResult_GHOSTTY_SUCCESS && needed == 0 {
            return Ok(Vec::new());
        }
        if res != ffi::GhosttyResult_GHOSTTY_OUT_OF_SPACE && res != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            check_res(res, "ghostty_paste_encode(size)")?;
        }
        let mut buf = vec![0u8; needed];
        let mut written: usize = 0;
        check_res(
            unsafe {
                ffi::ghostty_paste_encode(
                    raw.as_mut_ptr().cast::<std::os::raw::c_char>(),
                    raw.len(),
                    bracketed,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut written,
                )
            },
            "ghostty_paste_encode",
        )?;
        buf.truncate(written);
        Ok(buf)
    }
}

fn sample_pixel(pixels: &[u8], bpp: usize, width: u32, x: usize, y: usize) -> Option<[u8; 4]> {
    let idx = y.checked_mul(width as usize)?.checked_add(x)?.checked_mul(bpp)?;
    match bpp {
        4 => {
            let s = pixels.get(idx..idx + 4)?;
            Some([s[0], s[1], s[2], s[3]])
        }
        3 => {
            let s = pixels.get(idx..idx + 3)?;
            Some([s[0], s[1], s[2], 255])
        }
        2 => {
            let s = pixels.get(idx..idx + 2)?;
            Some([s[0], s[0], s[0], s[1]])
        }
        1 => {
            let &g = pixels.get(idx)?;
            Some([g, g, g, 255])
        }
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct ParsedKey {
    key: ffi::GhosttyKey,
    mods: ffi::GhosttyMods,
    text: Option<String>,
    unshifted: u32,
}

fn named_key(name: &str) -> Option<ffi::GhosttyKey> {
    Some(match name {
        "enter" | "return" => ffi::GhosttyKey_GHOSTTY_KEY_ENTER,
        "tab" => ffi::GhosttyKey_GHOSTTY_KEY_TAB,
        "escape" | "esc" => ffi::GhosttyKey_GHOSTTY_KEY_ESCAPE,
        "backspace" => ffi::GhosttyKey_GHOSTTY_KEY_BACKSPACE,
        "delete" | "del" => ffi::GhosttyKey_GHOSTTY_KEY_DELETE,
        "insert" => ffi::GhosttyKey_GHOSTTY_KEY_INSERT,
        "up" | "arrowup" => ffi::GhosttyKey_GHOSTTY_KEY_ARROW_UP,
        "down" | "arrowdown" => ffi::GhosttyKey_GHOSTTY_KEY_ARROW_DOWN,
        "left" | "arrowleft" => ffi::GhosttyKey_GHOSTTY_KEY_ARROW_LEFT,
        "right" | "arrowright" => ffi::GhosttyKey_GHOSTTY_KEY_ARROW_RIGHT,
        "home" => ffi::GhosttyKey_GHOSTTY_KEY_HOME,
        "end" => ffi::GhosttyKey_GHOSTTY_KEY_END,
        "pageup" => ffi::GhosttyKey_GHOSTTY_KEY_PAGE_UP,
        "pagedown" => ffi::GhosttyKey_GHOSTTY_KEY_PAGE_DOWN,
        "space" => ffi::GhosttyKey_GHOSTTY_KEY_SPACE,
        _ => {
            let number = name.strip_prefix('f')?.parse::<u32>().ok()?;
            if !(1..=24).contains(&number) {
                return None;
            }
            ffi::GhosttyKey_GHOSTTY_KEY_F1 + (number - 1) as ffi::GhosttyKey
        }
    })
}

fn physical_key(c: char) -> (ffi::GhosttyKey, bool) {
    let lower = c.to_ascii_lowercase();
    let key = match lower {
        'a'..='z' => ffi::GhosttyKey_GHOSTTY_KEY_A + (lower as u32 - 'a' as u32) as ffi::GhosttyKey,
        '0'..='9' => {
            ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_0 + (lower as u32 - '0' as u32) as ffi::GhosttyKey
        }
        ' ' => ffi::GhosttyKey_GHOSTTY_KEY_SPACE,
        '`' | '~' => ffi::GhosttyKey_GHOSTTY_KEY_BACKQUOTE,
        '\\' | '|' => ffi::GhosttyKey_GHOSTTY_KEY_BACKSLASH,
        '[' | '{' => ffi::GhosttyKey_GHOSTTY_KEY_BRACKET_LEFT,
        ']' | '}' => ffi::GhosttyKey_GHOSTTY_KEY_BRACKET_RIGHT,
        ',' | '<' => ffi::GhosttyKey_GHOSTTY_KEY_COMMA,
        '=' | '+' => ffi::GhosttyKey_GHOSTTY_KEY_EQUAL,
        '-' | '_' => ffi::GhosttyKey_GHOSTTY_KEY_MINUS,
        '.' | '>' => ffi::GhosttyKey_GHOSTTY_KEY_PERIOD,
        '\'' | '"' => ffi::GhosttyKey_GHOSTTY_KEY_QUOTE,
        ';' | ':' => ffi::GhosttyKey_GHOSTTY_KEY_SEMICOLON,
        '/' | '?' => ffi::GhosttyKey_GHOSTTY_KEY_SLASH,
        '!' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_1,
        '@' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_2,
        '#' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_3,
        '$' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_4,
        '%' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_5,
        '^' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_6,
        '&' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_7,
        '*' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_8,
        '(' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_9,
        ')' => ffi::GhosttyKey_GHOSTTY_KEY_DIGIT_0,
        _ => ffi::GhosttyKey_GHOSTTY_KEY_UNIDENTIFIED,
    };
    let shifted = c.is_ascii_uppercase() || "~|{}<+_>\":?!@#$%^&*()".contains(c);
    (key, shifted)
}

fn unshifted_of(c: char) -> char {
    const PAIRS: [(char, char); 21] = [
        ('~', '`'),
        ('|', '\\'),
        ('{', '['),
        ('}', ']'),
        ('<', ','),
        ('+', '='),
        ('_', '-'),
        ('>', '.'),
        ('"', '\''),
        (':', ';'),
        ('?', '/'),
        ('!', '1'),
        ('@', '2'),
        ('#', '3'),
        ('$', '4'),
        ('%', '5'),
        ('^', '6'),
        ('&', '7'),
        ('*', '8'),
        ('(', '9'),
        (')', '0'),
    ];
    PAIRS
        .iter()
        .find(|(s, _)| *s == c)
        .map(|(_, u)| *u)
        .unwrap_or(c.to_ascii_lowercase())
}

fn char_key(c: char) -> ParsedKey {
    match c {
        '\n' | '\r' => ParsedKey {
            key: ffi::GhosttyKey_GHOSTTY_KEY_ENTER,
            mods: 0,
            text: None,
            unshifted: 0,
        },
        '\t' => ParsedKey {
            key: ffi::GhosttyKey_GHOSTTY_KEY_TAB,
            mods: 0,
            text: None,
            unshifted: 0,
        },
        '\x1b' => ParsedKey {
            key: ffi::GhosttyKey_GHOSTTY_KEY_ESCAPE,
            mods: 0,
            text: None,
            unshifted: 0,
        },
        '\x7f' | '\x08' => ParsedKey {
            key: ffi::GhosttyKey_GHOSTTY_KEY_BACKSPACE,
            mods: 0,
            text: None,
            unshifted: 0,
        },
        c => {
            let (key, shifted) = physical_key(c);
            ParsedKey {
                key,
                mods: if shifted { ffi::GHOSTTY_MODS_SHIFT as u16 } else { 0 },
                text: Some(c.to_string()),
                unshifted: unshifted_of(c) as u32,
            }
        }
    }
}

fn parse_mod_token(token: &str) -> Result<ffi::GhosttyMods> {
    Ok(match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => ffi::GHOSTTY_MODS_CTRL as u16,
        "shift" => ffi::GHOSTTY_MODS_SHIFT as u16,
        "alt" | "option" | "opt" | "meta" => ffi::GHOSTTY_MODS_ALT as u16,
        "super" | "cmd" | "command" | "win" => ffi::GHOSTTY_MODS_SUPER as u16,
        other => bail!("unknown modifier '{other}'"),
    })
}

fn parse_mod_list(tokens: &[String]) -> Result<ffi::GhosttyMods> {
    let mut mods = 0u16;
    for t in tokens {
        mods |= parse_mod_token(t)?;
    }
    Ok(mods)
}

fn parse_key(spec: &str) -> Result<ParsedKey> {
    let spec = spec.trim();
    if spec == "+" {
        return Ok(char_key('+'));
    }
    let parts: Vec<&str> = if spec.ends_with("++") {
        let mut p: Vec<&str> = spec[..spec.len() - 2].split('+').collect();
        p.push("+");
        p
    } else {
        spec.split('+').collect()
    };
    let (name, modifiers) = parts.split_last().context("empty key spec")?;
    let mut mods = 0u16;
    for m in modifiers {
        mods |= parse_mod_token(m)?;
    }
    if let Some(key) = named_key(&name.to_ascii_lowercase()) {
        let text = (key == ffi::GhosttyKey_GHOSTTY_KEY_SPACE).then(|| " ".to_string());
        let unshifted = if text.is_some() { ' ' as u32 } else { 0 };
        return Ok(ParsedKey {
            key,
            mods,
            text,
            unshifted,
        });
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => {
            let mut pk = char_key(c);
            pk.mods |= mods;
            if (mods & ffi::GHOSTTY_MODS_SHIFT as u16) != 0 && c.is_ascii_lowercase() {
                pk.text = Some(c.to_ascii_uppercase().to_string());
            }
            Ok(pk)
        }
        _ => bail!("unknown key spec '{spec}'"),
    }
}

fn hash_pixels_hex(bytes: &[u8]) -> String {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001b3;

    let mut hash = FNV_OFFSET;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        hash ^= word;
        hash = hash.wrapping_mul(FNV_PRIME).rotate_left(27);
    }
    for &b in chunks.remainder() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash ^= bytes.len() as u64;
    hash = hash.wrapping_mul(FNV_PRIME);
    hash ^= hash >> 33;
    format!("{hash:016x}")
}

fn parse_mouse_button(name: &str) -> Result<ffi::GhosttyMouseButton> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "left" => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_LEFT,
        "middle" => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_MIDDLE,
        "right" => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_RIGHT,
        "wheel_up" | "wheelup" => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_FOUR,
        "wheel_down" | "wheeldown" => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_FIVE,
        other => bail!("unknown mouse button '{other}'"),
    })
}

fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut vals = Vec::with_capacity(input.len());
    let mut pad = 0usize;
    for &b in input {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pad += 1;
            vals.push(0);
            continue;
        }
        if pad > 0 {
            return None;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        vals.push(v);
    }
    if vals.len() % 4 != 0 || pad > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(vals.len() / 4 * 3);
    for (idx, chunk) in vals.chunks_exact(4).enumerate() {
        let is_last = (idx + 1) * 4 == vals.len();
        let n = (u32::from(chunk[0]) << 18)
            | (u32::from(chunk[1]) << 12)
            | (u32::from(chunk[2]) << 6)
            | u32::from(chunk[3]);
        out.push((n >> 16) as u8);
        if !is_last || pad < 2 {
            out.push((n >> 8) as u8);
        }
        if !is_last || pad == 0 {
            out.push(n as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn kitty_shm_and_inline_placements_pixel_lookup_and_png_dump() {
        let mut vt = VtTerminal::new(80, 25, 10, 20, None, VtProfile::default()).unwrap();

        // 1. Upload 4x4 red image via POSIX SHM (t=s).
        let shm_name = format!("/sn_test_{}", std::process::id());
        let c_shm = CString::new(shm_name.as_str()).unwrap();
        let fd = unsafe {
            libc::shm_unlink(c_shm.as_ptr());
            libc::shm_open(
                c_shm.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600,
            )
        };
        assert!(fd >= 0, "shm_open failed: {}", std::io::Error::last_os_error());
        let red_rgba = [230u8, 50, 30, 255].repeat(16);
        assert_eq!(unsafe { libc::ftruncate(fd, red_rgba.len() as libc::off_t) }, 0);
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                red_rgba.len(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        assert_ne!(ptr, libc::MAP_FAILED, "mmap failed");
        unsafe {
            std::ptr::copy_nonoverlapping(red_rgba.as_ptr(), ptr.cast::<u8>(), red_rgba.len());
            libc::munmap(ptr, red_rgba.len());
            libc::close(fd);
        }

        let b64_name = base64_encode(shm_name.as_bytes());
        let shm_seq = format!("\x1b[1;1H\x1b_Ga=T,f=32,i=1,p=1,s=4,v=4,w=4,h=4,t=s,q=2;{b64_name}\x1b\\");
        vt.feed(shm_seq.as_bytes());

        // 2. Upload 2x2 green inline image (t=d) at col 1, row 1 (cell 10x20 -> px (10, 20)) with higher z=5.
        let green_rgba = [34u8, 170, 68, 255].repeat(4);
        let b64_green = base64_encode(&green_rgba);
        let inline_seq =
            format!("\x1b[2;2H\x1b_Ga=T,f=32,i=2,p=1,s=2,v=2,w=2,h=2,t=d,z=5,q=2;{b64_green}\x1b\\");
        vt.feed(inline_seq.as_bytes());

        let placements = vt.placements();
        assert_eq!(placements.len(), 2);
        assert_eq!(placements[0].pixel_hash.len(), 16);
        assert_eq!(placements[1].pixel_hash.len(), 16);
        assert_ne!(placements[0].pixel_hash, placements[1].pixel_hash);

        let p1 = vt.pixel_at(1, 1).expect("expected pixel inside red image");
        assert_eq!((p1.r, p1.g, p1.b, p1.a, p1.image_id), (230, 50, 30, 255, 1));

        let p2 = vt.pixel_at(11, 21).expect("expected pixel inside green image");
        assert_eq!((p2.r, p2.g, p2.b, p2.a, p2.image_id), (34, 170, 68, 255, 2));

        let tmp = std::env::temp_dir().join(format!("sunami-vt-test-{}", std::process::id()));
        let dumped = vt.dump_artifacts(&tmp).unwrap();
        assert_eq!(dumped.png_files.len(), 2);
        let mut images = Vec::new();
        for path in &dumped.png_files {
            let data = fs::read(path).unwrap();
            assert_eq!(&data[..4], b"\x89PNG");
            images.push(decode_png_to_rgba(&data).unwrap());
        }
        images.sort_by_key(|(width, _, _)| *width);
        assert_eq!(images, [(2, 2, green_rgba), (4, 4, red_rgba)]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn key_encoder_tracks_kitty_and_legacy_modes() {
        let mut vt = VtTerminal::new(80, 25, 10, 20, None, VtProfile::default()).unwrap();
        assert_eq!(vt.encode_key("Escape").unwrap(), b"\x1b");

        vt.feed(b"\x1b[>1u");
        assert_eq!(vt.modes().kitty_keyboard, 1);
        assert_eq!(vt.encode_key("Escape").unwrap(), b"\x1b[27u");

        let mut filtered = VtTerminal::new(
            80,
            25,
            10,
            20,
            None,
            VtProfile {
                allow_kitty_keyboard: false,
                ..VtProfile::default()
            },
        )
        .unwrap();
        filtered.feed(b"\x1b[?u\x1b[>31u");
        assert!(filtered.take_captured_pty_writes().is_empty());
        assert_eq!(filtered.modes().kitty_keyboard, 0);
        assert_eq!(filtered.encode_key("Escape").unwrap(), b"\x1b");
    }

    #[test]
    fn mouse_encoder_tracks_sgr_pixels_sgr_cells_and_wheel() {
        let mut vt = VtTerminal::new(80, 25, 10, 20, None, VtProfile::default()).unwrap();

        vt.feed(b"\x1b[?1000;1006;1016h");
        assert!(vt.modes().mouse_pixels);
        let click_px = vt
            .encode_mouse(&MouseReq {
                action: "click".into(),
                button: Some("left".into()),
                steps: None,
                x_px: Some(160.0),
                y_px: Some(100.0),
                col: None,
                row: None,
                mods: vec![],
            })
            .unwrap();
        assert_eq!(click_px, b"\x1b[<0;160;100M\x1b[<0;160;100m");

        let wheel_down = vt
            .encode_mouse(&MouseReq {
                action: "wheel".into(),
                button: Some("wheel_down".into()),
                steps: Some(1),
                x_px: Some(160.0),
                y_px: Some(100.0),
                col: None,
                row: None,
                mods: vec![],
            })
            .unwrap();
        assert_eq!(wheel_down, b"\x1b[<65;160;100M");

        vt.feed(b"\x1b[?1016l\x1b[?1006h");
        assert!(!vt.modes().mouse_pixels);
        assert!(vt.modes().mouse_sgr);
        let click_cells = vt
            .encode_mouse(&MouseReq {
                action: "click".into(),
                button: Some("left".into()),
                steps: None,
                x_px: None,
                y_px: None,
                col: Some(16),
                row: Some(5),
                mods: vec![],
            })
            .unwrap();
        assert_eq!(click_cells, b"\x1b[<0;17;6M\x1b[<0;17;6m");

        let mut no_mpx = VtTerminal::new(
            80,
            25,
            10,
            20,
            None,
            VtProfile {
                allow_mouse_pixels: false,
                ..VtProfile::default()
            },
        )
        .unwrap();
        no_mpx.feed(b"\x1b[?1000;1006;1016h\x1b[?1016$p");
        assert_eq!(no_mpx.take_captured_pty_writes(), b"\x1b[?1016;0$y");
        assert!(!no_mpx.modes().mouse_pixels);
        assert!(no_mpx.modes().mouse_sgr);
    }

    #[test]
    fn osc52_capture_decodes_st_and_bel_across_chunk_boundaries() {
        let mut vt = VtTerminal::new(80, 25, 10, 20, None, VtProfile::default()).unwrap();
        let url = base64_encode(b"http://127.0.0.1:8080/page");
        let title = base64_encode("Sunami — テスト".as_bytes());
        // Split ESC ] 5 2 ; and ST terminator across separate feed chunks, ignore query `?` and non-52 OSC.
        let stream = format!(
            "\x1b]0;WindowTitle\x07\x1b]52;c;?\x1b\\\x1b]52;c;{url}\x1b\\\x1b]52;p;{title}\x07"
        );
        for chunk in stream.as_bytes().chunks(3) {
            vt.feed(chunk);
        }
        assert_eq!(
            vt.osc52_copies(),
            vec![
                "http://127.0.0.1:8080/page".to_string(),
                "Sunami — テスト".to_string(),
            ]
        );
    }

    #[test]
    fn allow_kitty_graphics_false_drops_apc_probes_and_preserves_da1() {
        let mut vt = VtTerminal::new(
            80,
            25,
            10,
            20,
            None,
            VtProfile {
                allow_kitty_graphics: false,
                allow_shm: false,
                allow_file: false,
                ..VtProfile::default()
            },
        )
        .unwrap();
        let probe = b"\x1b_Gi=301,a=q,t=d,f=32,s=1,v=1;AAAA\x1b\\\x1b[c";
        for chunk in probe.chunks(5) {
            vt.feed(chunk);
        }
        let writes = vt.take_captured_pty_writes();
        let reply = String::from_utf8_lossy(&writes);
        assert!(
            !reply.contains("\x1b_G"),
            "graphics APC reply should not be emitted: {reply:?}"
        );
        assert!(
            reply.contains("\x1b[?") && reply.ends_with('c'),
            "expected DA1 reply after dropped APC probe: {reply:?}"
        );
    }

    fn base64_encode(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in input.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[((n >> 6) & 63) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(n & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }
}
