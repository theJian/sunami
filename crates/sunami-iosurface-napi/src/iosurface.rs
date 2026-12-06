use std::ffi::c_void;
use std::ptr;

use crate::shm::create_and_write_shm;
use crate::swizzle::{copy_bgra_to_rgba, copy_rgba_rows};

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
