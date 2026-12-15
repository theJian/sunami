use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::Compression;
use flate2::write::ZlibEncoder;

use crate::terminal::{GraphicsTransport, TerminalCapabilities, Wrapper};

const KITTY_CHUNK_SIZE: usize = 4096;
const FILE_SLOT_COUNT: u64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacementRect {
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
    pub img_w: u32,
    pub img_h: u32,
    pub crop_h: u32,
    pub pane_w_px: u32,
    pub pane_vis_h_px: u32,
    pub img_id: u32,
    pub placement_id: u32,
}

impl PlacementRect {
    pub fn is_native(&self) -> bool {
        self.pane_w_px > 0
            && self.pane_vis_h_px > 0
            && self.img_w.abs_diff(self.pane_w_px) <= 2
            && self.crop_h.abs_diff(self.pane_vis_h_px) <= 2
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchRect {
    pub col: u16,
    pub row: u16,
    pub off_x: u32,
    pub off_y: u32,
    pub img_w: u32,
    pub img_h: u32,
    pub crop_h: u32,
    pub img_id: u32,
    pub z: i32,
}

#[derive(Debug)]
pub struct KittyTransmitter {
    caps: TerminalCapabilities,
    file_slots: Vec<PathBuf>,
    file_seq: u64,
}

impl KittyTransmitter {
    pub fn new(caps: TerminalCapabilities) -> Self {
        Self {
            caps,
            file_slots: Vec::new(),
            file_seq: 0,
        }
    }

    pub fn capabilities(&self) -> TerminalCapabilities {
        self.caps
    }

    /// Transmits pixels from `shm_name` (via SHM, rotating temp file, or chunked zlib inline)
    /// and places them at `rect`.
    pub fn transmit_and_place(
        &mut self,
        shm_name: &str,
        byte_len: usize,
        rect: PlacementRect,
        replacing: bool,
    ) -> String {
        let mut out = String::new();
        if replacing && self.caps.identity.deletes_before_replace() {
            out.push_str(&self.delete_placement(rect.img_id, rect.placement_id));
        }

        let transient = self.caps.identity.transient_images();
        let keys = placement_keys(rect, transient);

        match self.caps.transport {
            GraphicsTransport::Shared => {
                let b64 = STANDARD.encode(shm_name.as_bytes());
                let seq = format!(
                    "\x1b_Ga=T,f=32,s={},v={},t=s,{keys},q=2;{b64}\x1b\\",
                    rect.img_w.max(1),
                    rect.img_h.max(1)
                );
                out.push_str(&format!("\x1b[{};{}H", rect.row + 1, rect.col + 1));
                out.push_str(&wrap_str(&seq, self.caps.wrapper));
                out
            }
            GraphicsTransport::File => {
                let expected = if byte_len > 0 {
                    byte_len
                } else {
                    (rect.img_w as usize)
                        .saturating_mul(rect.img_h as usize)
                        .saturating_mul(4)
                };
                let Ok(pixels) = read_and_unlink_shm(shm_name, expected) else {
                    return String::new();
                };
                match self.transmit_file_pixels(&pixels, rect, replacing, transient) {
                    Ok(seq) => seq,
                    Err(_) => String::new(),
                }
            }
            GraphicsTransport::Inline => {
                let expected = if byte_len > 0 {
                    byte_len
                } else {
                    (rect.img_w as usize)
                        .saturating_mul(rect.img_h as usize)
                        .saturating_mul(4)
                };
                let Ok(pixels) = read_and_unlink_shm(shm_name, expected) else {
                    return String::new();
                };
                self.transmit_inline_pixels(&pixels, rect, replacing)
            }
        }
    }

    pub fn transmit_file_pixels(
        &mut self,
        rgba: &[u8],
        rect: PlacementRect,
        replacing: bool,
        transient: bool,
    ) -> io::Result<String> {
        let path = self.next_file_slot()?;
        let mut f = OpenOptions::new()
            .mode(0o600)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        f.write_all(rgba)?;

        let mut out = String::new();
        if replacing && self.caps.identity.deletes_before_replace() {
            out.push_str(&self.delete_placement(rect.img_id, rect.placement_id));
        }
        let keys = placement_keys(rect, transient);
        let b64 = STANDARD.encode(path.to_string_lossy().as_bytes());
        let seq = format!(
            "\x1b_Ga=T,f=32,s={},v={},t=f,{keys},q=2;{b64}\x1b\\",
            rect.img_w.max(1),
            rect.img_h.max(1)
        );
        out.push_str(&format!("\x1b[{};{}H", rect.row + 1, rect.col + 1));
        out.push_str(&wrap_str(&seq, self.caps.wrapper));
        Ok(out)
    }

    pub fn transmit_inline_pixels(
        &self,
        rgba: &[u8],
        rect: PlacementRect,
        replacing: bool,
    ) -> String {
        let mut out = String::new();
        if replacing && self.caps.identity.deletes_before_replace() {
            out.push_str(&self.delete_placement(rect.img_id, rect.placement_id));
        }
        out.push_str(&format!("\x1b[{};{}H", rect.row + 1, rect.col + 1));

        let keys = placement_keys(rect, self.caps.identity.transient_images());
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        let _ = encoder.write_all(rgba);
        let compressed = encoder.finish().unwrap_or_default();
        let payload = STANDARD.encode(&compressed);
        let bytes = payload.as_bytes();
        let chunks: Vec<&[u8]> = if bytes.is_empty() {
            vec![b""]
        } else {
            bytes.chunks(KITTY_CHUNK_SIZE).collect()
        };
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.iter().enumerate() {
            let more = u8::from(i != last);
            let chunk_str = std::str::from_utf8(chunk).unwrap_or("");
            let seq = if i == 0 {
                format!(
                    "\x1b_Ga=T,f=32,o=z,s={},v={},t=d,{keys},q=2,m={more};{chunk_str}\x1b\\",
                    rect.img_w.max(1),
                    rect.img_h.max(1)
                )
            } else {
                format!("\x1b_Gm={more};{chunk_str}\x1b\\")
            };
            out.push_str(&wrap_str(&seq, self.caps.wrapper));
        }
        out
    }

    /// Transmits a dirty-rect patch from `shm_name` (via SHM or rotating temp file) at z-index
    /// and sub-cell pixel offsets without altering the base full-frame image.
    pub fn transmit_patch(
        &mut self,
        shm_name: &str,
        byte_len: usize,
        patch: PatchRect,
        replacing: bool,
    ) -> String {
        let mut out = String::new();
        if replacing && self.caps.identity.deletes_before_replace() {
            out.push_str(&self.delete_placement(patch.img_id, 1));
        }

        let transient = self.caps.identity.transient_images();
        let keys = patch_keys(patch, transient);
        let img_w = patch.img_w.max(1);
        let img_h = patch.img_h.max(1);

        match self.caps.transport {
            GraphicsTransport::Shared => {
                let b64 = STANDARD.encode(shm_name.as_bytes());
                let seq = format!(
                    "\x1b_Ga=T,f=32,s={img_w},v={img_h},t=s,{keys},q=2;{b64}\x1b\\"
                );
                out.push_str(&format!("\x1b[{};{}H", patch.row + 1, patch.col + 1));
                out.push_str(&wrap_str(&seq, self.caps.wrapper));
                out
            }
            GraphicsTransport::File => {
                let expected = if byte_len > 0 {
                    byte_len
                } else {
                    (img_w as usize).saturating_mul(img_h as usize).saturating_mul(4)
                };
                let Ok(pixels) = read_and_unlink_shm(shm_name, expected) else {
                    return String::new();
                };
                let Ok(path) = self.next_file_slot() else {
                    return String::new();
                };
                let Ok(mut f) = OpenOptions::new()
                    .mode(0o600)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&path)
                else {
                    return String::new();
                };
                if f.write_all(&pixels).is_err() {
                    return String::new();
                }
                let b64 = STANDARD.encode(path.to_string_lossy().as_bytes());
                let seq = format!(
                    "\x1b_Ga=T,f=32,s={img_w},v={img_h},t=f,{keys},q=2;{b64}\x1b\\"
                );
                out.push_str(&format!("\x1b[{};{}H", patch.row + 1, patch.col + 1));
                out.push_str(&wrap_str(&seq, self.caps.wrapper));
                out
            }
            GraphicsTransport::Inline => {
                unlink_shm_best_effort(shm_name);
                String::new()
            }
        }
    }

    /// Re-places an already uploaded patch ID (for Prompt Buffer crop/uncrop).
    pub fn place_patch(&self, patch: PatchRect, replacing: bool) -> String {
        let mut out = String::new();
        if replacing && self.caps.identity.deletes_before_replace() {
            out.push_str(&self.delete_placement(patch.img_id, 1));
        }
        let keys = patch_keys(patch, false);
        let seq = format!("\x1b_Ga=p,{keys},q=2\x1b\\");
        out.push_str(&format!("\x1b[{};{}H", patch.row + 1, patch.col + 1));
        out.push_str(&wrap_str(&seq, self.caps.wrapper));
        out
    }

    /// Re-places an already uploaded image ID with updated Prompt Buffer / pane crop without re-reading pixels.
    pub fn place_only(&self, rect: PlacementRect, replacing: bool) -> String {
        let mut out = String::new();
        if replacing && self.caps.identity.deletes_before_replace() {
            out.push_str(&self.delete_placement(rect.img_id, rect.placement_id));
        }
        let keys = placement_keys(rect, false);
        let seq = format!("\x1b_Ga=p,{keys},q=2\x1b\\");
        out.push_str(&format!("\x1b[{};{}H", rect.row + 1, rect.col + 1));
        out.push_str(&wrap_str(&seq, self.caps.wrapper));
        out
    }

    pub fn delete_placement(&self, img_id: u32, placement_id: u32) -> String {
        let seq = format!("\x1b_Ga=d,d=i,i={img_id},p={placement_id},q=2\x1b\\");
        wrap_str(&seq, self.caps.wrapper)
    }

    pub fn delete_image(&self, img_id: u32) -> String {
        let seq = format!("\x1b_Ga=d,d=I,i={img_id},q=2\x1b\\");
        wrap_str(&seq, self.caps.wrapper)
    }

    fn next_file_slot(&mut self) -> io::Result<PathBuf> {
        let idx = (self.file_seq % FILE_SLOT_COUNT) as usize;
        self.file_seq += 1;
        while self.file_slots.len() <= idx {
            let slot_num = self.file_slots.len();
            self.file_slots.push(std::env::temp_dir().join(format!(
                "sunami-frame-{}-{slot_num}.rgba",
                std::process::id()
            )));
        }
        Ok(self.file_slots[idx].clone())
    }
}

impl Drop for KittyTransmitter {
    fn drop(&mut self) {
        for p in &self.file_slots {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn patch_keys(patch: PatchRect, transient: bool) -> String {
    let mut keys = format!("i={},p=1,C=1,z={}", patch.img_id, patch.z);
    if patch.crop_h < patch.img_h {
        keys.push_str(&format!(
            ",x=0,y=0,w={},h={}",
            patch.img_w.max(1),
            patch.crop_h.max(1)
        ));
    }
    if patch.off_x > 0 {
        keys.push_str(&format!(",X={}", patch.off_x));
    }
    if patch.off_y > 0 {
        keys.push_str(&format!(",Y={}", patch.off_y));
    }
    if transient {
        keys.push_str(",N=1");
    }
    keys
}

fn placement_keys(rect: PlacementRect, transient: bool) -> String {
    let img_h = rect.img_h.max(1);
    let img_w = rect.img_w.max(1);
    let crop_h = rect.crop_h.min(img_h).max(1);
    let mut keys = if rect.is_native() {
        format!(
            "x=0,y=0,w={img_w},h={crop_h},i={},p={},C=1,z=0",
            rect.img_id, rect.placement_id
        )
    } else {
        format!(
            "x=0,y=0,w={img_w},h={crop_h},c={},r={},i={},p={},C=1,z=0",
            rect.cols.max(1),
            rect.rows.max(1),
            rect.img_id,
            rect.placement_id
        )
    };
    if transient {
        keys.push_str(",N=1");
    }
    keys
}

fn wrap_str(seq: &str, wrapper: Wrapper) -> String {
    match wrapper {
        Wrapper::None => seq.to_string(),
        Wrapper::Tmux => String::from_utf8_lossy(&wrapper.wrap(seq.as_bytes())).into_owned(),
    }
}

/// Transmits a POSIX SHM frame (`t=s,f=32`) and places a cropped slice.
pub fn encode_shm_transmit_and_place(shm_name: &str, rect: PlacementRect) -> String {
    let mut tx = KittyTransmitter::new(TerminalCapabilities {
        transport: GraphicsTransport::Shared,
        ..TerminalCapabilities::default()
    });
    tx.transmit_and_place(shm_name, 0, rect, false)
}

/// Re-places an already uploaded image ID with updated crop without re-reading SHM.
pub fn encode_replace_crop(rect: PlacementRect) -> String {
    let tx = KittyTransmitter::new(TerminalCapabilities::default());
    tx.place_only(rect, false)
}

pub fn encode_delete_placement(img_id: u32, placement_id: u32) -> String {
    format!("\x1b_Ga=d,d=i,i={img_id},p={placement_id},q=2\x1b\\")
}

pub fn encode_delete_image(img_id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={img_id},q=2\x1b\\")
}

pub fn encode_osc52_copy(text: &str, wrapper: Wrapper) -> String {
    let b64 = STANDARD.encode(text.as_bytes());
    let seq = format!("\x1b]52;c;{b64}\x1b\\");
    wrap_str(&seq, wrapper)
}

/// Maps `shm_name` read-only, copies `expected_byte_len` bytes, and unlinks `shm_name`.
pub fn read_and_unlink_shm(shm_name: &str, expected_byte_len: usize) -> io::Result<Vec<u8>> {
    if expected_byte_len == 0 {
        unlink_shm_best_effort(shm_name);
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "zero byte_len for SHM read",
        ));
    }
    let c_name =
        CString::new(shm_name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let result = (|| -> io::Result<Vec<u8>> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let len = usize::try_from(st.st_size)
            .unwrap_or(0)
            .min(expected_byte_len);
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty SHM"));
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mut out = vec![0u8; len];
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr(), len);
            libc::munmap(ptr, len);
        }
        Ok(out)
    })();

    unsafe {
        libc::close(fd);
        libc::shm_unlink(c_name.as_ptr());
    }
    result
}

pub fn unlink_shm_best_effort(shm_name: &str) {
    if let Ok(c_name) = CString::new(shm_name) {
        unsafe {
            libc::shm_unlink(c_name.as_ptr());
        }
    }
}
