/// Stride-aware BGRA -> RGBA conversion and straight RGBA stride copies.
pub fn copy_bgra_to_rgba(
    src: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    dst: &mut [u8],
) -> Result<(), String> {
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "image width overflow".to_string())?;
    let expected_dst = row_bytes
        .checked_mul(height)
        .ok_or_else(|| "image byte length overflow".to_string())?;
    if dst.len() < expected_dst {
        return Err(format!(
            "destination buffer too small: {} < {expected_dst}",
            dst.len()
        ));
    }
    if src_stride < row_bytes {
        return Err(format!("source stride {src_stride} < row bytes {row_bytes}"));
    }
    if height > 0 {
        let min_src = (height - 1)
            .checked_mul(src_stride)
            .and_then(|v| v.checked_add(row_bytes))
            .ok_or_else(|| "source size overflow".to_string())?;
        if src.len() < min_src {
            return Err(format!("source buffer too small: {} < {min_src}", src.len()));
        }
    }

    for y in 0..height {
        let s_off = y * src_stride;
        let d_off = y * row_bytes;
        let s_row = &src[s_off..s_off + row_bytes];
        let d_row = &mut dst[d_off..d_off + row_bytes];
        swizzle_row_bgra_to_rgba(s_row, d_row);
    }
    Ok(())
}

/// Copies RGBA rows cleanly into a tightly packed destination slice.
pub fn copy_rgba_rows(
    src: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    dst: &mut [u8],
) -> Result<(), String> {
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "image width overflow".to_string())?;
    let expected_dst = row_bytes
        .checked_mul(height)
        .ok_or_else(|| "image byte length overflow".to_string())?;
    if dst.len() < expected_dst {
        return Err(format!(
            "destination buffer too small: {} < {expected_dst}",
            dst.len()
        ));
    }
    if src_stride < row_bytes {
        return Err(format!("source stride {src_stride} < row bytes {row_bytes}"));
    }
    if height > 0 {
        let min_src = (height - 1)
            .checked_mul(src_stride)
            .and_then(|v| v.checked_add(row_bytes))
            .ok_or_else(|| "source size overflow".to_string())?;
        if src.len() < min_src {
            return Err(format!("source buffer too small: {} < {min_src}", src.len()));
        }
    }

    for y in 0..height {
        let s_off = y * src_stride;
        let d_off = y * row_bytes;
        dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
    }
    Ok(())
}

#[inline]
fn swizzle_row_bgra_to_rgba(src_row: &[u8], dst_row: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: `aarch64` always guarantees NEON (`asimd`), and `swizzle_row_neon`
        // processes strictly in-bounds 16-byte chunks before handling the scalar tail.
        unsafe {
            swizzle_row_neon(src_row, dst_row);
        }
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    swizzle_row_scalar(src_row, dst_row);
}

#[inline]
fn swizzle_row_scalar(src_row: &[u8], dst_row: &mut [u8]) {
    for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn swizzle_row_neon(src_row: &[u8], dst_row: &mut [u8]) {
    use std::arch::aarch64::{uint8x16_t, vld1q_u8, vqtbl1q_u8, vst1q_u8};

    const SHUFFLE_BGRA_TO_RGBA: [u8; 16] = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];
    let len = src_row.len();
    let simd_len = len & !15;

    let mask: uint8x16_t = unsafe { vld1q_u8(SHUFFLE_BGRA_TO_RGBA.as_ptr()) };
    let mut i = 0usize;
    while i < simd_len {
        unsafe {
            let v = vld1q_u8(src_row.as_ptr().add(i));
            let swapped = vqtbl1q_u8(v, mask);
            vst1q_u8(dst_row.as_mut_ptr().add(i), swapped);
        }
        i += 16;
    }

    if i < len {
        swizzle_row_scalar(&src_row[i..], &mut dst_row[i..]);
    }
}
