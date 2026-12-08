use std::ffi::c_void;

/// Every makepad component calls this first, on the main thread, before any app code runs.
///
/// # Safety
/// `env` and `app_context` must be the JNI env and Application context its JNI call got.
pub unsafe fn process_start(_env: *mut c_void, _app_context: *const c_void) {
    crate::app_main::run_init_process();
}
