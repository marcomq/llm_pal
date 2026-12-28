//! Android: the same three hooks as `desktop.rs`.

use std::ffi::{CStr, c_char};

/// Android drops a native library's stderr; this sends its lines (`llm_pal: ...`) to logcat, tag "llm_pal".
pub(crate) fn init_log() {
    use std::io::{BufRead, BufReader};
    use std::os::fd::FromRawFd;

    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(priority: i32, tag: *const c_char, text: *const c_char) -> i32;
    }
    const INFO: i32 = 4;
    let mut fds = [0; 2];
    // SAFETY: `pipe` fills both fds; fd 2 becomes a copy of the write end, which is then closed.
    let read = unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 || libc::dup2(fds[1], 2) < 0 {
            return;
        }
        libc::close(fds[1]);
        std::fs::File::from_raw_fd(fds[0])
    };
    std::thread::spawn(move || {
        for line in BufReader::new(read).lines().map_while(Result::ok) {
            if let Ok(text) = std::ffi::CString::new(line) {
                // SAFETY: both strings are NUL-terminated and outlive the call.
                unsafe { __android_log_write(INFO, c"llm_pal".as_ptr(), text.as_ptr()) };
            }
        }
    });
}

/// The tracing filter: apps get no environment, so it comes from `adb shell setprop debug.pal.log pal=debug`.
pub(crate) fn log_filter() -> String {
    let mut value = [0 as c_char; libc::PROP_VALUE_MAX as usize];
    // SAFETY: the name is NUL-terminated and `value` holds PROP_VALUE_MAX bytes, the most the call writes.
    unsafe { libc::__system_property_get(c"debug.pal.log".as_ptr(), value.as_mut_ptr()) };
    // SAFETY: the call leaves a NUL-terminated string, empty if the property isn't set.
    unsafe { CStr::from_ptr(value.as_ptr()) }.to_string_lossy().into_owned()
}

/// Nice 10 for the calling thread and the threads it starts later (llama.cpp's workers inherit it), so speech
/// and the microphone get the few fast cores first.
pub(crate) fn background_thread() {
    // SAFETY: changes only the calling thread's niceness.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, libc::gettid() as _, 10);
    }
}
