//! Dynamic `libpulse.so.0` loader shared by audio and Bluetooth card watchers.

use std::ffi::{CString, c_char, c_int, c_void};

pub const PA_CONTEXT_READY: c_int = 4;
pub const PA_CONTEXT_FAILED: c_int = 5;
pub const PA_CONTEXT_TERMINATED: c_int = 6;
pub const PA_SUBSCRIPTION_MASK_CARD: u32 = 0x0200;
pub const PA_SUBSCRIPTION_MASK_ALL: u32 = 0x02ff;
pub const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: u32 = 0x000F;
pub const PA_SUBSCRIPTION_EVENT_TYPE_MASK: u32 = 0x0030;
pub const PA_SUBSCRIPTION_EVENT_CARD: u32 = 0x0009;

pub type StateCb = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;
pub type SubscribeCb = Option<unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void)>;
pub type SuccessCb = Option<unsafe extern "C" fn(*mut c_void, c_int, *mut c_void)>;

/// Dynamically loaded `libpulse.so.0` symbol table.
///
/// The underlying `dlopen` handle is kept private and closed exactly once in [`Drop`].
/// Callers must invoke all loaded function pointers according to PulseAudio's
/// single-threaded `pa_mainloop` C ABI contract and must not outlive `self`.
pub struct PulseLib {
    handle: *mut c_void,
    pub mainloop_new: unsafe extern "C" fn() -> *mut c_void,
    pub mainloop_free: unsafe extern "C" fn(*mut c_void),
    pub mainloop_get_api: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub mainloop_run: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    pub mainloop_quit: unsafe extern "C" fn(*mut c_void, c_int),
    pub context_new: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub context_unref: unsafe extern "C" fn(*mut c_void),
    pub context_connect:
        unsafe extern "C" fn(*mut c_void, *const c_char, u32, *const c_void) -> c_int,
    pub context_disconnect: unsafe extern "C" fn(*mut c_void),
    pub context_set_state_callback: unsafe extern "C" fn(*mut c_void, StateCb, *mut c_void),
    pub context_get_state: unsafe extern "C" fn(*const c_void) -> c_int,
    pub context_set_subscribe_callback: unsafe extern "C" fn(*mut c_void, SubscribeCb, *mut c_void),
    pub context_subscribe:
        unsafe extern "C" fn(*mut c_void, u32, SuccessCb, *mut c_void) -> *mut c_void,
    pub operation_unref: unsafe extern "C" fn(*mut c_void),
}

impl Drop for PulseLib {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `dlopen("libpulse.so.0")` and is closed once on drop.
            unsafe { libc::dlclose(self.handle) };
        }
    }
}

/// Resolve a NUL-terminated symbol from `handle` and transmute it to function pointer type `T`.
///
/// # Safety
/// - `handle` must be a live handle returned by `dlopen`.
/// - `name` must be NUL-terminated.
/// - `T` must be a `Copy` function pointer type matching the symbol's exact C ABI signature.
unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    // SAFETY: Caller supplies a valid `dlopen` handle and NUL-terminated symbol name.
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr().cast::<c_char>()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and caller guarantees it matches the C ABI signature `T`.
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

impl PulseLib {
    /// Load `libpulse.so.0` via `dlopen(RTLD_NOW | RTLD_LOCAL)` and resolve all required symbols.
    ///
    /// Returns `None` (closing the handle if partially opened) if `libpulse.so.0` or any required
    /// symbol cannot be resolved.
    #[must_use]
    pub fn open() -> Option<Self> {
        let soname = CString::new("libpulse.so.0").ok()?;
        // SAFETY: `soname` is NUL-terminated; `RTLD_NOW | RTLD_LOCAL` resolves symbols immediately
        // without polluting the global symbol namespace.
        let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: Symbol names and function pointer signatures match `libpulse.so.0` C API headers.
        unsafe {
            let loaded = (|| {
                Some(Self {
                    handle,
                    mainloop_new: load_sym(handle, b"pa_mainloop_new\0")?,
                    mainloop_free: load_sym(handle, b"pa_mainloop_free\0")?,
                    mainloop_get_api: load_sym(handle, b"pa_mainloop_get_api\0")?,
                    mainloop_run: load_sym(handle, b"pa_mainloop_run\0")?,
                    mainloop_quit: load_sym(handle, b"pa_mainloop_quit\0")?,
                    context_new: load_sym(handle, b"pa_context_new\0")?,
                    context_unref: load_sym(handle, b"pa_context_unref\0")?,
                    context_connect: load_sym(handle, b"pa_context_connect\0")?,
                    context_disconnect: load_sym(handle, b"pa_context_disconnect\0")?,
                    context_set_state_callback: load_sym(
                        handle,
                        b"pa_context_set_state_callback\0",
                    )?,
                    context_get_state: load_sym(handle, b"pa_context_get_state\0")?,
                    context_set_subscribe_callback: load_sym(
                        handle,
                        b"pa_context_set_subscribe_callback\0",
                    )?,
                    context_subscribe: load_sym(handle, b"pa_context_subscribe\0")?,
                    operation_unref: load_sym(handle, b"pa_operation_unref\0")?,
                })
            })();
            if loaded.is_none() {
                libc::dlclose(handle);
            }
            loaded
        }
    }
}
