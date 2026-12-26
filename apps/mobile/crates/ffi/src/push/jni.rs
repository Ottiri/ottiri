//! The push opener over JNI, for the Android push service:
//! `com.ottiri.app.push.PushBridge.open(dir, sealed, nowMs)` returns the same JSON as the
//! C ABI ([`super::cabi`]), and `PushBridge.current(dir, generation)` the poster's last
//! check. The service installs the seal vault first (`VaultBridge.installSeal`): a
//! cold start runs no Expo module. Nothing throws into Java: a failure is a drop.

use super::files::PushDir;
use super::open::{guarded, is_current, open_notification, post_if_current, DropReason, Outcome};
use super::OPEN_LOCK_TIMEOUT;
use jni::objects::{JClass, JObject, JString};
use jni::sys::{jboolean, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

fn string(env: &mut JNIEnv, s: &JString) -> Option<String> {
    env.get_string(s).ok().map(String::from)
}

/// `PushBridge.open(dir: String, sealed: String, nowMs: Long): String`.
#[no_mangle]
pub extern "system" fn Java_com_ottiri_app_push_PushBridge_open(
    mut env: JNIEnv,
    _class: JClass,
    dir: JString,
    sealed: JString,
    now_ms: jlong,
) -> jstring {
    let dir = string(&mut env, &dir);
    let sealed = string(&mut env, &sealed);
    let json = guarded(|| {
        let (Some(dir), Some(sealed)) = (dir, sealed) else {
            return Outcome::Drop(DropReason::Internal, None);
        };
        let dir = PushDir::new(dir);
        let vault = crate::vault::seal_platform(dir.path());
        open_notification(
            &dir,
            vault.as_ref(),
            &sealed,
            u64::try_from(now_ms).unwrap_or(0),
            OPEN_LOCK_TIMEOUT,
        )
    });
    env.new_string(json)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// `PushBridge.current(dir: String, generation: String): Boolean`.
#[no_mangle]
pub extern "system" fn Java_com_ottiri_app_push_PushBridge_current(
    mut env: JNIEnv,
    _class: JClass,
    dir: JString,
    generation: JString,
) -> jboolean {
    let dir = string(&mut env, &dir);
    let generation = string(&mut env, &generation);
    let ok = std::panic::catch_unwind(|| match (dir, generation) {
        (Some(d), Some(g)) => is_current(&PushDir::new(d), &g),
        _ => false,
    })
    .unwrap_or(false);
    if ok {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

/// `PushBridge.postIfCurrent(dir: String, generation: String, post: Runnable): Boolean`: runs
/// `post` (posting the notification) only while `generation` is the current enrollment, under
/// the push lock Forget's wipe takes.
#[no_mangle]
pub extern "system" fn Java_com_ottiri_app_push_PushBridge_postIfCurrent(
    mut env: JNIEnv,
    _class: JClass,
    dir: JString,
    generation: JString,
    post: JObject,
) -> jboolean {
    let (Some(dir), Some(generation)) = (string(&mut env, &dir), string(&mut env, &generation))
    else {
        return JNI_FALSE;
    };
    let posted = post_if_current(&PushDir::new(dir), &generation, OPEN_LOCK_TIMEOUT, || {
        let _ = env.call_method(&post, "run", "()V", &[]);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    });
    if posted {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}
