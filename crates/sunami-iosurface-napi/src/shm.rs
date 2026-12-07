use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

/// macOS `PSHMNAMLEN` limits POSIX shared memory names to 31 bytes including leading `/`.
pub const MACOS_SHM_MAX_NAME_LEN: usize = 31;

const READY_PER_SIZE: usize = 6;
const SIZES_KEPT: usize = 6;
const SMALLEST_CLASS: usize = 64 * 1024;
const PAGE_SIZE: usize = 4096;

struct PooledRegion {
    name: String,
    ptr: *mut u8,
    len: usize,
    fd: libc::c_int,
    unconsumed: bool,
}

// SAFETY: PooledRegion owns an independent mmap'd SHM region and fd.
unsafe impl Send for PooledRegion {}

impl PooledRegion {
    fn create(name: &str, len: usize) -> Result<Self, String> {
        let c_name = validate_shm_name(name)?;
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
        if unsafe { libc::ftruncate(fd, len as libc::off_t) } != 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                libc::close(fd);
                libc::shm_unlink(c_name.as_ptr());
            }
            return Err(format!("ftruncate({name}, {len}) failed: {err}"));
        }
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let err = std::io::Error::last_os_error();
            unsafe {
                libc::close(fd);
                libc::shm_unlink(c_name.as_ptr());
            }
            return Err(format!("mmap({name}, {len}) failed: {err}"));
        }

        // Pre-fault every page off the paint callback path so frame writes stay fast.
        let slice = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), len) };
        for page in slice.chunks_mut(PAGE_SIZE) {
            page[0] = 0;
        }

        Ok(Self {
            name: name.to_string(),
            ptr: ptr.cast::<u8>(),
            len,
            fd,
            unconsumed: true,
        })
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    fn finish_write(mut self) -> String {
        self.unconsumed = false;
        let name = std::mem::take(&mut self.name);
        if !self.ptr.is_null() {
            unsafe {
                libc::munmap(self.ptr.cast::<libc::c_void>(), self.len);
            }
            self.ptr = ptr::null_mut();
        }
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
        name
    }
}

impl Drop for PooledRegion {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                libc::munmap(self.ptr.cast::<libc::c_void>(), self.len);
            }
        }
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
        }
        if self.unconsumed && !self.name.is_empty() {
            let _ = unlink_shm(&self.name);
        }
    }
}

struct ShmPool {
    ready: Arc<Mutex<HashMap<usize, VecDeque<PooledRegion>>>>,
    wanted: Sender<usize>,
}

impl ShmPool {
    fn new() -> Self {
        let ready = Arc::new(Mutex::new(HashMap::new()));
        let (wanted, requests) = channel();
        let filled = Arc::clone(&ready);
        let _ = std::thread::Builder::new()
            .name("sunami-shm-pool".to_string())
            .spawn(move || refill_worker(requests, filled));
        Self { ready, wanted }
    }

    fn take(&self, byte_len: usize) -> Option<PooledRegion> {
        let class = byte_len.next_power_of_two().max(SMALLEST_CLASS);
        let region = self
            .ready
            .lock()
            .ok()?
            .get_mut(&class)
            .and_then(VecDeque::pop_front);
        let _ = self.wanted.send(class);
        region
    }
}

static GLOBAL_POOL: OnceLock<Mutex<Option<ShmPool>>> = OnceLock::new();
static NEXT_POOL_SEQ: AtomicU64 = AtomicU64::new(1);

fn with_global_pool<R>(f: impl FnOnce(&mut ShmPool) -> R) -> R {
    let cell = GLOBAL_POOL.get_or_init(|| Mutex::new(Some(ShmPool::new())));
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let pool = guard.get_or_insert_with(ShmPool::new);
    f(pool)
}

fn refill_worker(
    requests: Receiver<usize>,
    ready: Arc<Mutex<HashMap<usize, VecDeque<PooledRegion>>>>,
) {
    let pid = std::process::id();
    let mut recent: VecDeque<usize> = VecDeque::new();
    while let Ok(class) = requests.recv() {
        recent.retain(|&c| c != class);
        recent.push_back(class);
        if recent.len() > SIZES_KEPT
            && let Some(evicted) = recent.pop_front()
            && let Ok(mut map) = ready.lock()
        {
            // Dropping evicted PooledRegions closes + unlinks them.
            map.remove(&evicted);
        }
        loop {
            let have = ready
                .lock()
                .map(|map| map.get(&class).map_or(0, VecDeque::len))
                .unwrap_or(READY_PER_SIZE);
            if have >= READY_PER_SIZE {
                break;
            }
            let seq = NEXT_POOL_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!("/snp_{pid:x}_{seq:x}");
            let Ok(region) = PooledRegion::create(&name, class) else {
                break;
            };
            match ready.lock() {
                Ok(mut map) => map.entry(class).or_default().push_back(region),
                Err(_) => return,
            }
        }
    }
}

/// Writes `byte_len` bytes using a pre-faulted SHM object when ready, falling back
/// to direct SHM allocation while the pool warms up. Returns the POSIX SHM name.
pub fn write_pooled_shm<F>(byte_len: usize, writer: F) -> Result<String, String>
where
    F: FnOnce(&mut [u8]) -> Result<(), String>,
{
    if byte_len == 0 {
        return Err("SHM allocation byte_len must be > 0".to_string());
    }
    if let Some(mut region) = with_global_pool(|pool| pool.take(byte_len)) {
        let res = writer(&mut region.bytes_mut()[..byte_len]);
        return match res {
            Ok(()) => Ok(region.finish_write()),
            Err(e) => {
                // Dropping `region` with `unconsumed == true` unlinks it.
                drop(region);
                Err(e)
            }
        };
    }

    let seq = NEXT_POOL_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("/snp_{:x}_{:x}", std::process::id(), seq);
    create_and_write_shm(&name, byte_len, writer)?;
    Ok(name)
}

/// Unlinks any unused pre-allocated SHM buffers held in the pool.
pub fn cleanup_shm_pool() {
    if let Some(cell) = GLOBAL_POOL.get()
        && let Ok(mut guard) = cell.lock()
    {
        guard.take();
    }
}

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
