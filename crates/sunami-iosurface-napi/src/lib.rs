pub mod iosurface;
#[cfg(not(test))]
pub mod napi;
pub mod shm;
pub mod swizzle;

#[cfg(test)]
mod tests {
    use std::ptr;

    use crate::iosurface::{copy_bgra_bitmap_pooled, copy_bgra_bitmap_to_shm};
    use crate::shm::{MACOS_SHM_MAX_NAME_LEN, cleanup_shm_pool, unlink_shm, validate_shm_name};
    use crate::swizzle::copy_bgra_to_rgba;

    #[test]
    fn bgra_swizzle_handles_simd_and_tail_with_padding_stride() {
        // 5 pixels wide (20 bytes per row, 16 SIMD + 4 scalar tail) and padded 24-byte stride.
        let mut src = vec![0u8; 24 * 2];
        for y in 0..2usize {
            for x in 0..5usize {
                let off = y * 24 + x * 4;
                src[off] = (x * 10 + y) as u8; // B
                src[off + 1] = 100 + x as u8; // G
                src[off + 2] = 200 + y as u8; // R
                src[off + 3] = 255; // A
            }
        }

        let mut dst = vec![0u8; 5 * 2 * 4];
        copy_bgra_to_rgba(&src, 24, 5, 2, &mut dst).unwrap();

        for y in 0..2usize {
            for x in 0..5usize {
                let off = (y * 5 + x) * 4;
                assert_eq!(dst[off], 200 + y as u8); // R
                assert_eq!(dst[off + 1], 100 + x as u8); // G
                assert_eq!(dst[off + 2], (x * 10 + y) as u8); // B
                assert_eq!(dst[off + 3], 255); // A
            }
        }
    }

    #[test]
    fn shm_name_validation_enforces_macos_limit() {
        assert!(validate_shm_name("/sn_1a_2b").is_ok());
        assert!(validate_shm_name("missing_slash").is_err());
        assert!(validate_shm_name("/two/slashes").is_err());
        let too_long = format!("/{}", "a".repeat(MACOS_SHM_MAX_NAME_LEN));
        assert!(validate_shm_name(&too_long).is_err());
    }

    #[test]
    fn shm_write_read_and_unlink_round_trip() {
        let shm_name = format!("/sn_tst_{}", std::process::id());
        let _ = unlink_shm(&shm_name);

        let bgra = [10u8, 20, 30, 255, 40, 50, 60, 128];
        let stats = copy_bgra_bitmap_to_shm(&bgra, 2, 1, &shm_name, None).unwrap();
        assert_eq!(stats.width, 2);
        assert_eq!(stats.height, 1);
        assert_eq!(stats.byte_len, 8);

        let c_name = validate_shm_name(&shm_name).unwrap();
        let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0) };
        assert!(fd >= 0);
        let mapped = unsafe {
            libc::mmap(
                ptr::null_mut(),
                8,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        assert_ne!(mapped, libc::MAP_FAILED);
        let read_back = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), 8).to_vec() };
        unsafe {
            libc::munmap(mapped, 8);
            libc::close(fd);
        }
        unlink_shm(&shm_name).unwrap();

        assert_eq!(read_back, vec![30, 20, 10, 255, 60, 50, 40, 128]);
    }

    #[test]
    fn pooled_bitmap_copies_full_and_sub_rect_and_cleans_pool() {
        // 4x3 BGRA image where pixel (x, y) is (B=x, G=y, R=x*10+y, A=255).
        let w = 4u32;
        let h = 3u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                bgra[off] = x as u8;
                bgra[off + 1] = y as u8;
                bgra[off + 2] = (x * 10 + y) as u8;
                bgra[off + 3] = 255;
            }
        }

        // First call warms pool and extracts sub-rect (1, 1, 2, 2).
        let sub = copy_bgra_bitmap_pooled(&bgra, w, h, None, Some((1, 1, 2, 2))).unwrap();
        assert_eq!(sub.width, 2);
        assert_eq!(sub.height, 2);
        assert_eq!(sub.full_width, 4);
        assert_eq!(sub.full_height, 3);
        assert_eq!(sub.dirty_x, 1);
        assert_eq!(sub.dirty_y, 1);
        assert_eq!(sub.byte_len, 16);

        let c_name = validate_shm_name(&sub.shm_name).unwrap();
        let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0) };
        assert!(fd >= 0);
        let mapped =
            unsafe { libc::mmap(ptr::null_mut(), 16, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
        assert_ne!(mapped, libc::MAP_FAILED);
        let got = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), 16).to_vec() };
        unsafe {
            libc::munmap(mapped, 16);
            libc::close(fd);
        }
        unlink_shm(&sub.shm_name).unwrap();

        // Expected RGBA for (1,1), (2,1), (1,2), (2,2):
        assert_eq!(
            got,
            vec![
                11, 1, 1, 255, // (1,1)
                21, 1, 2, 255, // (2,1)
                12, 2, 1, 255, // (1,2)
                22, 2, 2, 255, // (2,2)
            ]
        );

        // Give refill worker a moment and do a pooled full-frame copy, then clean pool.
        std::thread::sleep(std::time::Duration::from_millis(25));
        let full = copy_bgra_bitmap_pooled(&bgra, w, h, None, None).unwrap();
        assert_eq!(full.byte_len, 48);
        unlink_shm(&full.shm_name).unwrap();
        cleanup_shm_pool();
    }
}
