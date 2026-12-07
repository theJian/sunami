#![allow(non_camel_case_types)]

use std::ffi::{CString, c_char, c_void};
use std::ptr;

use crate::iosurface::{
    FrameCopyStats, PooledFrameCopyStats, copy_bgra_bitmap_pooled, copy_bgra_bitmap_to_shm,
    copy_iosurface_buf_to_shm, copy_iosurface_pooled,
};
use crate::shm::{cleanup_shm_pool, unlink_shm};

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_callback = unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value;

const NAPI_OK: napi_status = 0;
const NAPI_UNDEFINED: i32 = 0;
const NAPI_NULL: i32 = 1;

unsafe extern "C" {
    fn napi_create_function(
        env: napi_env,
        utf8name: *const c_char,
        length: usize,
        cb: napi_callback,
        data: *mut c_void,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_set_named_property(
        env: napi_env,
        object: napi_value,
        utf8name: *const c_char,
        value: napi_value,
    ) -> napi_status;
    fn napi_get_cb_info(
        env: napi_env,
        cbinfo: napi_callback_info,
        argc: *mut usize,
        argv: *mut napi_value,
        this_arg: *mut napi_value,
        data: *mut *mut c_void,
    ) -> napi_status;
    fn napi_get_buffer_info(
        env: napi_env,
        value: napi_value,
        data: *mut *mut c_void,
        length: *mut usize,
    ) -> napi_status;
    fn napi_get_value_string_utf8(
        env: napi_env,
        value: napi_value,
        buf: *mut c_char,
        bufsize: usize,
        result: *mut usize,
    ) -> napi_status;
    fn napi_get_value_uint32(env: napi_env, value: napi_value, result: *mut u32) -> napi_status;
    fn napi_typeof(env: napi_env, value: napi_value, result: *mut i32) -> napi_status;
    fn napi_create_object(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_create_uint32(env: napi_env, value: u32, result: *mut napi_value) -> napi_status;
    fn napi_create_string_utf8(
        env: napi_env,
        str_: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_get_undefined(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_throw_error(env: napi_env, code: *const c_char, msg: *const c_char) -> napi_status;
}

fn throw_js_error(env: napi_env, msg: &str) -> napi_value {
    let c_msg = CString::new(msg).unwrap_or_else(|_| CString::new("native addon error").unwrap());
    unsafe {
        napi_throw_error(env, ptr::null(), c_msg.as_ptr());
    }
    ptr::null_mut()
}

fn read_utf8_arg(env: napi_env, val: napi_value) -> Result<String, String> {
    let mut len = 0usize;
    let status = unsafe { napi_get_value_string_utf8(env, val, ptr::null_mut(), 0, &mut len) };
    if status != NAPI_OK {
        return Err("expected string argument".to_string());
    }
    let mut buf = vec![0u8; len + 1];
    let mut written = 0usize;
    let status = unsafe {
        napi_get_value_string_utf8(
            env,
            val,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
            &mut written,
        )
    };
    if status != NAPI_OK {
        return Err("failed to read UTF-8 string".to_string());
    }
    buf.truncate(written);
    String::from_utf8(buf).map_err(|_| "invalid UTF-8 string".to_string())
}

fn read_buffer_arg<'a>(env: napi_env, val: napi_value) -> Result<&'a [u8], String> {
    let mut ptr_out: *mut c_void = ptr::null_mut();
    let mut len = 0usize;
    let status = unsafe { napi_get_buffer_info(env, val, &mut ptr_out, &mut len) };
    if status != NAPI_OK || ptr_out.is_null() {
        return Err("expected Node Buffer argument".to_string());
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr_out.cast::<u8>(), len) })
}

fn read_optional_uint32(env: napi_env, val: napi_value) -> Result<Option<u32>, String> {
    let mut kind = NAPI_UNDEFINED;
    let status = unsafe { napi_typeof(env, val, &mut kind) };
    if status != NAPI_OK {
        return Err("napi_typeof failed".to_string());
    }
    if kind == NAPI_UNDEFINED || kind == NAPI_NULL {
        return Ok(None);
    }
    let mut out = 0u32;
    let status = unsafe { napi_get_value_uint32(env, val, &mut out) };
    if status != NAPI_OK {
        return Err("expected uint32 argument".to_string());
    }
    Ok(Some(out))
}

fn stats_to_js_object(env: napi_env, stats: FrameCopyStats) -> napi_value {
    let mut obj: napi_value = ptr::null_mut();
    if unsafe { napi_create_object(env, &mut obj) } != NAPI_OK {
        return throw_js_error(env, "napi_create_object failed");
    }

    let pairs = [
        (c"width", stats.width),
        (c"height", stats.height),
        (c"byteLen", stats.byte_len),
    ];
    for (key, value) in pairs {
        let mut js_num: napi_value = ptr::null_mut();
        if unsafe { napi_create_uint32(env, value, &mut js_num) } != NAPI_OK {
            return throw_js_error(env, "napi_create_uint32 failed");
        }
        if unsafe { napi_set_named_property(env, obj, key.as_ptr(), js_num) } != NAPI_OK {
            return throw_js_error(env, "napi_set_named_property failed");
        }
    }
    obj
}

fn pooled_stats_to_js_object(env: napi_env, stats: PooledFrameCopyStats) -> napi_value {
    let mut obj: napi_value = ptr::null_mut();
    if unsafe { napi_create_object(env, &mut obj) } != NAPI_OK {
        return throw_js_error(env, "napi_create_object failed");
    }

    let mut js_name: napi_value = ptr::null_mut();
    if unsafe {
        napi_create_string_utf8(
            env,
            stats.shm_name.as_ptr().cast::<c_char>(),
            stats.shm_name.len(),
            &mut js_name,
        )
    } != NAPI_OK
    {
        return throw_js_error(env, "napi_create_string_utf8 failed");
    }
    if unsafe { napi_set_named_property(env, obj, c"shmName".as_ptr(), js_name) } != NAPI_OK {
        return throw_js_error(env, "napi_set_named_property failed");
    }

    let pairs = [
        (c"width", stats.width),
        (c"height", stats.height),
        (c"fullWidth", stats.full_width),
        (c"fullHeight", stats.full_height),
        (c"dirtyX", stats.dirty_x),
        (c"dirtyY", stats.dirty_y),
        (c"byteLen", stats.byte_len),
    ];
    for (key, value) in pairs {
        let mut js_num: napi_value = ptr::null_mut();
        if unsafe { napi_create_uint32(env, value, &mut js_num) } != NAPI_OK {
            return throw_js_error(env, "napi_create_uint32 failed");
        }
        if unsafe { napi_set_named_property(env, obj, key.as_ptr(), js_num) } != NAPI_OK {
            return throw_js_error(env, "napi_set_named_property failed");
        }
    }
    obj
}

fn read_optional_rect(
    env: napi_env,
    args: &[napi_value],
) -> Result<Option<(u32, u32, u32, u32)>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    let Some(x) = read_optional_uint32(env, args[0])? else {
        return Ok(None);
    };
    if args.len() < 4 {
        return Err("dirty rect requires all 4 args (x, y, w, h)".to_string());
    }
    let y = read_optional_uint32(env, args[1])?
        .ok_or_else(|| "dirty rect y must be a uint32".to_string())?;
    let w = read_optional_uint32(env, args[2])?
        .ok_or_else(|| "dirty rect w must be a uint32".to_string())?;
    let h = read_optional_uint32(env, args[3])?
        .ok_or_else(|| "dirty rect h must be a uint32".to_string())?;
    Ok(Some((x, y, w, h)))
}

unsafe extern "C" fn js_copy_iosurface_to_shm(
    env: napi_env,
    info: napi_callback_info,
) -> napi_value {
    let mut argc = 3usize;
    let mut argv = [ptr::null_mut(); 3];
    if unsafe {
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } != NAPI_OK
        || argc < 2
    {
        return throw_js_error(env, "copyIosurfaceToShm(ioSurfaceBuf, shmName, pixelFormat?) requires at least 2 args");
    }

    let buf = match read_buffer_arg(env, argv[0]) {
        Ok(b) => b,
        Err(e) => return throw_js_error(env, &e),
    };
    let shm_name = match read_utf8_arg(env, argv[1]) {
        Ok(s) => s,
        Err(e) => return throw_js_error(env, &e),
    };
    let hint_rgba = if argc >= 3 {
        read_utf8_arg(env, argv[2])
            .map(|fmt| fmt.eq_ignore_ascii_case("rgba"))
            .unwrap_or(false)
    } else {
        false
    };

    match copy_iosurface_buf_to_shm(buf, &shm_name, hint_rgba) {
        Ok(stats) => stats_to_js_object(env, stats),
        Err(e) => throw_js_error(env, &e),
    }
}

unsafe extern "C" fn js_copy_bitmap_to_shm(
    env: napi_env,
    info: napi_callback_info,
) -> napi_value {
    let mut argc = 5usize;
    let mut argv = [ptr::null_mut(); 5];
    if unsafe {
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } != NAPI_OK
        || argc < 4
    {
        return throw_js_error(
            env,
            "copyBitmapToShm(bitmapBuf, width, height, shmName, stride?) requires at least 4 args",
        );
    }

    let buf = match read_buffer_arg(env, argv[0]) {
        Ok(b) => b,
        Err(e) => return throw_js_error(env, &e),
    };
    let width = match read_optional_uint32(env, argv[1]) {
        Ok(Some(v)) => v,
        _ => return throw_js_error(env, "width must be a uint32"),
    };
    let height = match read_optional_uint32(env, argv[2]) {
        Ok(Some(v)) => v,
        _ => return throw_js_error(env, "height must be a uint32"),
    };
    let shm_name = match read_utf8_arg(env, argv[3]) {
        Ok(s) => s,
        Err(e) => return throw_js_error(env, &e),
    };
    let stride = if argc >= 5 {
        match read_optional_uint32(env, argv[4]) {
            Ok(v) => v,
            Err(e) => return throw_js_error(env, &e),
        }
    } else {
        None
    };

    match copy_bgra_bitmap_to_shm(buf, width, height, &shm_name, stride) {
        Ok(stats) => stats_to_js_object(env, stats),
        Err(e) => throw_js_error(env, &e),
    }
}

unsafe extern "C" fn js_unlink_shm(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argc = 1usize;
    let mut argv = [ptr::null_mut(); 1];
    if unsafe {
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } != NAPI_OK
        || argc < 1
    {
        return throw_js_error(env, "unlinkShm(shmName) requires 1 arg");
    }

    let shm_name = match read_utf8_arg(env, argv[0]) {
        Ok(s) => s,
        Err(e) => return throw_js_error(env, &e),
    };
    if let Err(e) = unlink_shm(&shm_name) {
        return throw_js_error(env, &e);
    }
    let mut undef: napi_value = ptr::null_mut();
    unsafe {
        napi_get_undefined(env, &mut undef);
    }
    undef
}

unsafe extern "C" fn js_copy_iosurface_pooled(
    env: napi_env,
    info: napi_callback_info,
) -> napi_value {
    let mut argc = 6usize;
    let mut argv = [ptr::null_mut(); 6];
    if unsafe {
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } != NAPI_OK
        || argc < 1
    {
        return throw_js_error(
            env,
            "copyIosurfacePooled(ioSurfaceBuf, pixelFormat?, x?, y?, w?, h?) requires at least 1 arg",
        );
    }

    let buf = match read_buffer_arg(env, argv[0]) {
        Ok(b) => b,
        Err(e) => return throw_js_error(env, &e),
    };
    let hint_rgba = if argc >= 2 {
        read_utf8_arg(env, argv[1])
            .map(|fmt| fmt.eq_ignore_ascii_case("rgba"))
            .unwrap_or(false)
    } else {
        false
    };
    let rect_args = if argc > 2 { &argv[2..argc.min(6)] } else { &[] };
    let rect = match read_optional_rect(env, rect_args) {
        Ok(r) => r,
        Err(e) => return throw_js_error(env, &e),
    };

    match copy_iosurface_pooled(buf, hint_rgba, rect) {
        Ok(stats) => pooled_stats_to_js_object(env, stats),
        Err(e) => throw_js_error(env, &e),
    }
}

unsafe extern "C" fn js_copy_bitmap_pooled(
    env: napi_env,
    info: napi_callback_info,
) -> napi_value {
    let mut argc = 8usize;
    let mut argv = [ptr::null_mut(); 8];
    if unsafe {
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } != NAPI_OK
        || argc < 3
    {
        return throw_js_error(
            env,
            "copyBitmapPooled(bitmapBuf, width, height, stride?, x?, y?, w?, h?) requires at least 3 args",
        );
    }

    let buf = match read_buffer_arg(env, argv[0]) {
        Ok(b) => b,
        Err(e) => return throw_js_error(env, &e),
    };
    let width = match read_optional_uint32(env, argv[1]) {
        Ok(Some(v)) => v,
        _ => return throw_js_error(env, "width must be a uint32"),
    };
    let height = match read_optional_uint32(env, argv[2]) {
        Ok(Some(v)) => v,
        _ => return throw_js_error(env, "height must be a uint32"),
    };
    let stride = if argc >= 4 {
        match read_optional_uint32(env, argv[3]) {
            Ok(v) => v,
            Err(e) => return throw_js_error(env, &e),
        }
    } else {
        None
    };
    let rect_args = if argc > 4 { &argv[4..argc.min(8)] } else { &[] };
    let rect = match read_optional_rect(env, rect_args) {
        Ok(r) => r,
        Err(e) => return throw_js_error(env, &e),
    };

    match copy_bgra_bitmap_pooled(buf, width, height, stride, rect) {
        Ok(stats) => pooled_stats_to_js_object(env, stats),
        Err(e) => throw_js_error(env, &e),
    }
}

unsafe extern "C" fn js_cleanup_shm_pool(env: napi_env, _info: napi_callback_info) -> napi_value {
    cleanup_shm_pool();
    let mut undef: napi_value = ptr::null_mut();
    unsafe {
        napi_get_undefined(env, &mut undef);
    }
    undef
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn napi_register_module_v1(
    env: napi_env,
    exports: napi_value,
) -> napi_value {
    let fns: [(&str, &std::ffi::CStr, napi_callback); 6] = [
        ("copyIosurfaceToShm", c"copyIosurfaceToShm", js_copy_iosurface_to_shm),
        ("copyBitmapToShm", c"copyBitmapToShm", js_copy_bitmap_to_shm),
        ("copyIosurfacePooled", c"copyIosurfacePooled", js_copy_iosurface_pooled),
        ("copyBitmapPooled", c"copyBitmapPooled", js_copy_bitmap_pooled),
        ("unlinkShm", c"unlinkShm", js_unlink_shm),
        ("cleanupShmPool", c"cleanupShmPool", js_cleanup_shm_pool),
    ];

    for (name, c_name, cb) in fns {
        let mut func: napi_value = ptr::null_mut();
        if unsafe {
            napi_create_function(
                env,
                c_name.as_ptr(),
                name.len(),
                cb,
                ptr::null_mut(),
                &mut func,
            )
        } != NAPI_OK
        {
            return throw_js_error(env, "failed to create native function");
        }
        if unsafe { napi_set_named_property(env, exports, c_name.as_ptr(), func) } != NAPI_OK {
            return throw_js_error(env, "failed to attach export property");
        }
    }

    exports
}
