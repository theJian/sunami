use std::ffi::CString;
use std::ptr;

/// macOS `PSHMNAMLEN` limits POSIX shared memory names to 31 bytes including leading `/`.
pub const MACOS_SHM_MAX_NAME_LEN: usize = 31;

/// Validates a POSIX shared memory object name for macOS compatibility.
pub fn validate_shm_name(name: &str) -> Result<CString, String> {
    if !name.starts_with('/') {
        return Err("SHM name must start with '/'".to_string());
    }
    if name.len() < 2 {
        return Err("SHM name must not be empty".to_string());
    }
    if name.len() > MACOS_SHM_MAX_NAME_LEN {
        return Err(format!(
            "SHM name '{name}' exceeds macOS limit of {MACOS_SHM_MAX_NAME_LEN} bytes"
        ));
    }
    if name[1..].contains('/') {
        return Err("SHM name must contain only the leading '/'".to_string());
    }
    CString::new(name).map_err(|_| "SHM name must not contain NUL bytes".to_string())
}

/// Creates a fresh POSIX shared memory object (`0600`), maps it, invokes `writer`,
/// and unmaps/closes the FD. On failure, unlinks the SHM object before returning.
pub fn create_and_write_shm<F>(name: &str, byte_len: usize, writer: F) -> Result<(), String>
where
    F: FnOnce(&mut [u8]) -> Result<(), String>,
{
    if byte_len == 0 {
        return Err("SHM allocation byte_len must be > 0".to_string());
    }
    let c_name = validate_shm_name(name)?;

    // Ensure a leftover name from a prior crash does not block O_EXCL creation.
    unsafe {
        libc::shm_unlink(c_name.as_ptr());
    }

    let fd = unsafe {
        libc::shm_open(
            c_name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(format!(
            "shm_open({name}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let result = (|| -> Result<(), String> {
        let trunc_rc = unsafe { libc::ftruncate(fd, byte_len as libc::off_t) };
        if trunc_rc != 0 {
            return Err(format!(
                "ftruncate({name}, {byte_len}) failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                byte_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(format!(
                "mmap({name}, {byte_len}) failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        let write_res = {
            // SAFETY: `ptr` points to a newly mapped `MAP_SHARED` region of `byte_len` bytes.
            let slice = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), byte_len) };
            writer(slice)
        };

        unsafe {
            libc::munmap(ptr, byte_len);
        }
        write_res
    })();

    unsafe {
        libc::close(fd);
    }

    if result.is_err() {
        unsafe {
            libc::shm_unlink(c_name.as_ptr());
        }
    }
    result
}

/// Unlinks a POSIX shared memory object by name, ignoring `ENOENT`.
pub fn unlink_shm(name: &str) -> Result<(), String> {
    let c_name = validate_shm_name(name)?;
    let rc = unsafe { libc::shm_unlink(c_name.as_ptr()) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            return Err(format!("shm_unlink({name}) failed: {err}"));
        }
    }
    Ok(())
}
