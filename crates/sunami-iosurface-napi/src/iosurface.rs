use std::ffi::c_void;
use std::ptr;

use crate::shm::{create_and_write_shm, write_pooled_shm};
use crate::swizzle::{
    copy_bgra_rect_to_rgba, copy_bgra_to_rgba, copy_rgba_rect_rows, copy_rgba_rows,
};

const K_IO_SURFACE_LOCK_READ_ONLY: u32 = 0x0000_0001;
const PIXEL_FMT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const PIXEL_FMT_RGBA: u32 = u32::from_be_bytes(*b"RGBA");

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetWidth(buffer: *mut c_void) -> usize;
    fn IOSurfaceGetHeight(buffer: *mut c_void) -> usize;
    fn IOSurfaceGetBytesPerRow(buffer: *mut c_void) -> usize;
    fn IOSurfaceGetBaseAddress(buffer: *mut c_void) -> *const u8;
    fn IOSurfaceGetPixelFormat(buffer: *mut c_void) -> u32;
}

struct LockGuard(*mut c_void);

impl Drop for LockGuard {
    fn drop(&mut self) {
        // Must pass `kIOSurfaceLockReadOnly` symmetrically to lock and unlock.
        unsafe {
            IOSurfaceUnlock(self.0, K_IO_SURFACE_LOCK_READ_ONLY, ptr::null_mut());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameCopyStats {
    pub width: u32,
    pub height: u32,
    pub byte_len: u32,
}

/// Extracts an `IOSurfaceRef` from a Node `Buffer` (`sharedTextureHandle.ioSurface`)
/// and copies tightly packed RGBA pixels into POSIX shared memory `shm_name`.
pub fn copy_iosurface_buf_to_shm(
    io_surface_ptr_bytes: &[u8],
    shm_name: &str,
    hint_rgba: bool,
) -> Result<FrameCopyStats, String> {
    if io_surface_ptr_bytes.len() < std::mem::size_of::<*mut c_void>() {
        return Err(format!(
            "ioSurface handle buffer too short: {} bytes",
            io_surface_ptr_bytes.len()
        ));
    }

    // SAFETY: Electron encodes `IOSurfaceRef` as a pointer-sized native handle inside `Buffer`.
    let surface = unsafe { ptr::read_unaligned(io_surface_ptr_bytes.as_ptr().cast::<*mut c_void>()) };
    if surface.is_null() {
        return Err("IOSurfaceRef pointer is null".to_string());
    }

    let kr = unsafe { IOSurfaceLock(surface, K_IO_SURFACE_LOCK_READ_ONLY, ptr::null_mut()) };
    if kr != 0 {
        return Err(format!("IOSurfaceLock failed with kern_return {kr}"));
    }
    let _guard = LockGuard(surface);

    let width = unsafe { IOSurfaceGetWidth(surface) };
    let height = unsafe { IOSurfaceGetHeight(surface) };
    let stride = unsafe { IOSurfaceGetBytesPerRow(surface) };
    let base = unsafe { IOSurfaceGetBaseAddress(surface) };
    let pixel_fmt = unsafe { IOSurfaceGetPixelFormat(surface) };

    if width == 0 || height == 0 || base.is_null() {
        return Err("IOSurface dimensions or base address invalid".to_string());
    }
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "IOSurface width overflow".to_string())?;
    if stride < row_bytes {
        return Err(format!(
            "IOSurface bytesPerRow {stride} < row bytes {row_bytes}"
        ));
    }
    let src_len = (height - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(row_bytes))
        .ok_or_else(|| "IOSurface byte range overflow".to_string())?;
    let byte_len = row_bytes
        .checked_mul(height)
        .ok_or_else(|| "output image byte_len overflow".to_string())?;

    // SAFETY: `_guard` holds `IOSurfaceLock` across the entire slice lifetime.
    let src_slice = unsafe { std::slice::from_raw_parts(base, src_len) };

    let is_rgba = match pixel_fmt {
        PIXEL_FMT_RGBA => true,
        PIXEL_FMT_BGRA => false,
        0 if hint_rgba => true,
        _ => false,
    };

    create_and_write_shm(shm_name, byte_len, |dst| {
        if is_rgba {
            copy_rgba_rows(src_slice, stride, width, height, dst)
        } else {
            copy_bgra_to_rgba(src_slice, stride, width, height, dst)
        }
    })?;

    Ok(FrameCopyStats {
        width: u32::try_from(width).map_err(|_| "width exceeds u32".to_string())?,
        height: u32::try_from(height).map_err(|_| "height exceeds u32".to_string())?,
        byte_len: u32::try_from(byte_len).map_err(|_| "byte_len exceeds u32".to_string())?,
    })
}

/// Copies CPU BGRA bitmap bytes (from `NativeImage.toBitmap()`) into POSIX SHM as RGBA.
pub fn copy_bgra_bitmap_to_shm(
    bitmap: &[u8],
    width: u32,
    height: u32,
    shm_name: &str,
    stride: Option<u32>,
) -> Result<FrameCopyStats, String> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        return Err("bitmap width and height must be > 0".to_string());
    }
    let row_bytes = w
        .checked_mul(4)
        .ok_or_else(|| "bitmap width overflow".to_string())?;
    let src_stride = stride.map(|s| s as usize).unwrap_or(row_bytes);
    let byte_len = row_bytes
        .checked_mul(h)
        .ok_or_else(|| "bitmap byte_len overflow".to_string())?;

    create_and_write_shm(shm_name, byte_len, |dst| {
        copy_bgra_to_rgba(bitmap, src_stride, w, h, dst)
    })?;

    Ok(FrameCopyStats {
        width,
        height,
        byte_len: u32::try_from(byte_len).map_err(|_| "byte_len exceeds u32".to_string())?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PooledFrameCopyStats {
    pub shm_name: String,
    pub width: u32,
    pub height: u32,
    pub full_width: u32,
    pub full_height: u32,
    pub dirty_x: u32,
    pub dirty_y: u32,
    pub byte_len: u32,
}

fn clamp_copy_rect(
    full_w: usize,
    full_h: usize,
    rect: Option<(u32, u32, u32, u32)>,
) -> Result<(usize, usize, usize, usize), String> {
    let Some((rx, ry, rw, rh)) = rect else {
        return Ok((0, 0, full_w, full_h));
    };
    let x = (rx as usize).min(full_w);
    let y = (ry as usize).min(full_h);
    let w = (rw as usize).min(full_w.saturating_sub(x));
    let h = (rh as usize).min(full_h.saturating_sub(y));
    if w == 0 || h == 0 {
        return Err("clamped dirty rect is empty".to_string());
    }
    Ok((x, y, w, h))
}

/// Extracts an `IOSurfaceRef` from a Node `Buffer` and copies either the full frame or a clamped
/// sub-rectangle `(x, y, w, h)` into a pre-faulted pooled SHM segment as tightly packed RGBA.
pub fn copy_iosurface_pooled(
    io_surface_ptr_bytes: &[u8],
    hint_rgba: bool,
    rect: Option<(u32, u32, u32, u32)>,
) -> Result<PooledFrameCopyStats, String> {
    if io_surface_ptr_bytes.len() < std::mem::size_of::<*mut c_void>() {
        return Err(format!(
            "ioSurface handle buffer too short: {} bytes",
            io_surface_ptr_bytes.len()
        ));
    }

    let surface = unsafe { ptr::read_unaligned(io_surface_ptr_bytes.as_ptr().cast::<*mut c_void>()) };
    if surface.is_null() {
        return Err("IOSurfaceRef pointer is null".to_string());
    }

    let kr = unsafe { IOSurfaceLock(surface, K_IO_SURFACE_LOCK_READ_ONLY, ptr::null_mut()) };
    if kr != 0 {
        return Err(format!("IOSurfaceLock failed with kern_return {kr}"));
    }
    let _guard = LockGuard(surface);

    let full_w = unsafe { IOSurfaceGetWidth(surface) };
    let full_h = unsafe { IOSurfaceGetHeight(surface) };
    let stride = unsafe { IOSurfaceGetBytesPerRow(surface) };
    let base = unsafe { IOSurfaceGetBaseAddress(surface) };
    let pixel_fmt = unsafe { IOSurfaceGetPixelFormat(surface) };

    if full_w == 0 || full_h == 0 || base.is_null() {
        return Err("IOSurface dimensions or base address invalid".to_string());
    }
    let full_row_bytes = full_w
        .checked_mul(4)
        .ok_or_else(|| "IOSurface width overflow".to_string())?;
    if stride < full_row_bytes {
        return Err(format!(
            "IOSurface bytesPerRow {stride} < row bytes {full_row_bytes}"
        ));
    }
    let src_len = (full_h - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(full_row_bytes))
        .ok_or_else(|| "IOSurface byte range overflow".to_string())?;

    let (dx, dy, cw, ch) = clamp_copy_rect(full_w, full_h, rect)?;
    let byte_len = cw
        .checked_mul(4)
        .and_then(|r| r.checked_mul(ch))
        .ok_or_else(|| "output image byte_len overflow".to_string())?;

    // SAFETY: `_guard` holds `IOSurfaceLock` across the entire slice lifetime.
    let src_slice = unsafe { std::slice::from_raw_parts(base, src_len) };

    let is_rgba = match pixel_fmt {
        PIXEL_FMT_RGBA => true,
        PIXEL_FMT_BGRA => false,
        0 if hint_rgba => true,
        _ => false,
    };

    let shm_name = write_pooled_shm(byte_len, |dst| {
        if is_rgba {
            copy_rgba_rect_rows(src_slice, stride, dx, dy, cw, ch, dst)
        } else {
            copy_bgra_rect_to_rgba(src_slice, stride, dx, dy, cw, ch, dst)
        }
    })?;

    Ok(PooledFrameCopyStats {
        shm_name,
        width: u32::try_from(cw).map_err(|_| "width exceeds u32".to_string())?,
        height: u32::try_from(ch).map_err(|_| "height exceeds u32".to_string())?,
        full_width: u32::try_from(full_w).map_err(|_| "full_width exceeds u32".to_string())?,
        full_height: u32::try_from(full_h).map_err(|_| "full_height exceeds u32".to_string())?,
        dirty_x: u32::try_from(dx).map_err(|_| "dirty_x exceeds u32".to_string())?,
        dirty_y: u32::try_from(dy).map_err(|_| "dirty_y exceeds u32".to_string())?,
        byte_len: u32::try_from(byte_len).map_err(|_| "byte_len exceeds u32".to_string())?,
    })
}

/// Copies CPU BGRA bitmap bytes (full frame or clamped sub-rect) into a pooled SHM segment as RGBA.
pub fn copy_bgra_bitmap_pooled(
    bitmap: &[u8],
    full_width: u32,
    full_height: u32,
    stride: Option<u32>,
    rect: Option<(u32, u32, u32, u32)>,
) -> Result<PooledFrameCopyStats, String> {
    let full_w = full_width as usize;
    let full_h = full_height as usize;
    if full_w == 0 || full_h == 0 {
        return Err("bitmap width and height must be > 0".to_string());
    }
    let full_row_bytes = full_w
        .checked_mul(4)
        .ok_or_else(|| "bitmap width overflow".to_string())?;
    let src_stride = stride.map(|s| s as usize).unwrap_or(full_row_bytes);
    let (dx, dy, cw, ch) = clamp_copy_rect(full_w, full_h, rect)?;
    let byte_len = cw
        .checked_mul(4)
        .and_then(|r| r.checked_mul(ch))
        .ok_or_else(|| "bitmap byte_len overflow".to_string())?;

    let shm_name = write_pooled_shm(byte_len, |dst| {
        copy_bgra_rect_to_rgba(bitmap, src_stride, dx, dy, cw, ch, dst)
    })?;

    Ok(PooledFrameCopyStats {
        shm_name,
        width: u32::try_from(cw).map_err(|_| "width exceeds u32".to_string())?,
        height: u32::try_from(ch).map_err(|_| "height exceeds u32".to_string())?,
        full_width,
        full_height,
        dirty_x: u32::try_from(dx).map_err(|_| "dirty_x exceeds u32".to_string())?,
        dirty_y: u32::try_from(dy).map_err(|_| "dirty_y exceeds u32".to_string())?,
        byte_len: u32::try_from(byte_len).map_err(|_| "byte_len exceeds u32".to_string())?,
    })
}
