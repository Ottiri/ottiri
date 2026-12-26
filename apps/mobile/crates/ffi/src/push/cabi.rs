//! The push opener's C ABI, for the iOS Notification Service Extension. The
//! extension links the xcframework `npm run ffi:ios` builds (dead-stripped to these
//! functions' call graph) and declares them in its bridging header (`ottiri_push.h`):
//!
//! ```c
//! char *ottiri_push_open(const char *push_dir, const char *sealed, uint64_t now_ms,
//!                        uint32_t lock_timeout_ms);
//! bool ottiri_push_current(const char *push_dir, const char *generation);
//! bool ottiri_push_post_if_current(const char *push_dir, const char *generation,
//!                                  uint32_t lock_timeout_ms, void (*post)(void *), void *ctx);
//! void ottiri_push_free(char *s);
//! ```
//!
//! `ottiri_push_open` returns `{"show": {…}}` or `{"drop": "<code>", "text"?: "…"}` (see
//! [`super::open::Outcome::to_json`]); free it with `ottiri_push_free`. A panic becomes
//! `{"drop":"internal"}`; a null or non-UTF-8 argument `{"drop":"internal"}` too. Compiled for
//! iOS (and the host tests).

use super::files::PushDir;
use super::open::{guarded, is_current, open_notification, post_if_current, DropReason, Outcome};
use std::ffi::{c_char, CStr, CString};
use std::panic::catch_unwind;
use std::time::Duration;

fn into_c(s: String) -> *mut c_char {
    // The JSON never holds a NUL (serde escapes it).
    CString::new(s)
        .unwrap_or_else(|_| CString::new(r#"{"drop":"internal"}"#).expect("no NUL"))
        .into_raw()
}

/// # Safety
/// `ptr` is null or a NUL-terminated string valid for this call.
unsafe fn arg<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller's contract.
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

/// Opens one push. See the module docs.
///
/// # Safety
/// `push_dir` and `sealed` are null or NUL-terminated strings valid for this call.
#[no_mangle]
pub unsafe extern "C" fn ottiri_push_open(
    push_dir: *const c_char,
    sealed: *const c_char,
    now_ms: u64,
    lock_timeout_ms: u32,
) -> *mut c_char {
    // SAFETY: the caller's contract.
    let (dir, sealed) = unsafe { (arg(push_dir), arg(sealed)) };
    let json = guarded(|| {
        let (Some(dir), Some(sealed)) = (dir, sealed) else {
            return Outcome::Drop(DropReason::Internal, None);
        };
        let dir = PushDir::new(dir);
        let vault = crate::vault::seal_platform(dir.path());
        open_notification(
            &dir,
            vault.as_ref(),
            sealed,
            now_ms,
            Duration::from_millis(u64::from(lock_timeout_ms)),
        )
    });
    into_c(json)
}

/// Whether enrollment `generation` is still current: the extension's last check before it
/// hands the content to the system. False on any error.
///
/// # Safety
/// `push_dir` and `generation` are null or NUL-terminated strings valid for this call.
#[no_mangle]
pub unsafe extern "C" fn ottiri_push_current(
    push_dir: *const c_char,
    generation: *const c_char,
) -> bool {
    // SAFETY: the caller's contract.
    let (dir, generation) = unsafe { (arg(push_dir), arg(generation)) };
    catch_unwind(|| match (dir, generation) {
        (Some(d), Some(g)) => is_current(&PushDir::new(d), g),
        _ => false,
    })
    .unwrap_or(false)
}

/// Calls `post(ctx)` (handing the content to the system) only while `generation` is the
/// current enrollment, under the push lock that Forget's wipe takes. False when not
/// current, the lock was not taken in time, or an argument is null; `post` is not called then.
///
/// # Safety
/// `push_dir` and `generation` are null or NUL-terminated strings valid for this call; `post`
/// is safe to call with `ctx` once, on this thread.
#[no_mangle]
pub unsafe extern "C" fn ottiri_push_post_if_current(
    push_dir: *const c_char,
    generation: *const c_char,
    lock_timeout_ms: u32,
    post: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
    ctx: *mut std::ffi::c_void,
) -> bool {
    // SAFETY: the caller's contract.
    let (dir, generation) = unsafe { (arg(push_dir), arg(generation)) };
    let (Some(dir), Some(generation), Some(post)) = (dir, generation, post) else {
        return false;
    };
    post_if_current(
        &PushDir::new(dir),
        generation,
        Duration::from_millis(u64::from(lock_timeout_ms)),
        // SAFETY: the caller's contract.
        || unsafe { post(ctx) },
    )
}

/// Frees a string `ottiri_push_open` returned. Null is ignored.
///
/// # Safety
/// `s` is null or a pointer `ottiri_push_open` returned, not freed before.
#[no_mangle]
pub unsafe extern "C" fn ottiri_push_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: the caller's contract: it came from `CString::into_raw`.
        drop(unsafe { CString::from_raw(s) });
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;
    use crate::push::open::tests::{Fixture, NOW};
    use ottiri_protocol::ring::push::PushStatus;

    fn c(s: &str) -> CString {
        CString::new(s).unwrap()
    }

    #[test]
    fn c_abi_returns_json_and_frees() {
        let f = Fixture::new();
        let sealed = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        let dir = c(f.dir.path().to_str().unwrap());
        let p = c(&sealed);
        // SAFETY: valid C strings; the result is freed once.
        let out = unsafe { ottiri_push_open(dir.as_ptr(), p.as_ptr(), NOW, 2000) };
        assert!(!out.is_null());
        // SAFETY: a NUL-terminated string from ottiri_push_open.
        let json = unsafe { CStr::from_ptr(out) }.to_str().unwrap().to_string();
        unsafe { ottiri_push_free(out) };
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["show"]["title"], "Claude Code needs you");
        let generation = c(v["show"]["generation"].as_str().unwrap());
        // SAFETY: valid C strings.
        assert!(unsafe { ottiri_push_current(dir.as_ptr(), generation.as_ptr()) });
        // The same payload again: replayed.
        let out = unsafe { ottiri_push_open(dir.as_ptr(), p.as_ptr(), NOW, 2000) };
        let json = unsafe { CStr::from_ptr(out) }.to_str().unwrap().to_string();
        unsafe { ottiri_push_free(out) };
        assert!(json.starts_with(r#"{"drop":"replayed""#), "{json}");
        // Null arguments: a drop, never a crash; null frees nothing.
        let out = unsafe { ottiri_push_open(std::ptr::null(), p.as_ptr(), NOW, 10) };
        let json = unsafe { CStr::from_ptr(out) }.to_str().unwrap().to_string();
        unsafe { ottiri_push_free(out) };
        assert_eq!(json, r#"{"drop":"internal"}"#);
        unsafe { ottiri_push_free(std::ptr::null_mut()) };
        assert!(!unsafe { ottiri_push_current(std::ptr::null(), generation.as_ptr()) });
        let other = c("other");
        assert!(!unsafe { ottiri_push_current(dir.as_ptr(), other.as_ptr()) });
    }

    #[test]
    fn c_abi_posts_only_while_current() {
        unsafe extern "C" fn mark(ctx: *mut std::ffi::c_void) {
            // SAFETY: the test passes a valid `*mut u32`.
            unsafe { *(ctx as *mut u32) += 1 };
        }
        let f = Fixture::new();
        let sealed = f.sealed(&f.payload(PushStatus::NeedsYou, 1, NOW));
        let dir = c(f.dir.path().to_str().unwrap());
        let p = c(&sealed);
        // SAFETY: valid C strings; the result is freed once.
        let out = unsafe { ottiri_push_open(dir.as_ptr(), p.as_ptr(), NOW, 2000) };
        let json = unsafe { CStr::from_ptr(out) }.to_str().unwrap().to_string();
        unsafe { ottiri_push_free(out) };
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let generation = c(v["show"]["generation"].as_str().unwrap());
        let mut n = 0u32;
        let ctx = &mut n as *mut u32 as *mut std::ffi::c_void;
        // SAFETY: valid strings, `mark` takes the counter.
        assert!(unsafe {
            ottiri_push_post_if_current(dir.as_ptr(), generation.as_ptr(), 1000, Some(mark), ctx)
        });
        assert_eq!(n, 1);
        let l = f.dir.lock(Duration::from_secs(1)).unwrap();
        f.dir.wipe(&l).unwrap();
        drop(l);
        assert!(!unsafe {
            ottiri_push_post_if_current(dir.as_ptr(), generation.as_ptr(), 1000, Some(mark), ctx)
        });
        assert!(!unsafe {
            ottiri_push_post_if_current(dir.as_ptr(), generation.as_ptr(), 1000, None, ctx)
        });
        assert_eq!(n, 1);
    }

    #[test]
    fn panic_becomes_drop_internal() {
        let json = guarded(|| panic!("boom"));
        assert_eq!(json, r#"{"drop":"internal"}"#);
    }
}
