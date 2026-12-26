package com.ottiri.app.push

/**
 * The push opener in the Rust core (crates/ffi/src/push/jni.rs), in the ottiri-ffi turbo
 * module's library. Never throws: a failure is a `{"drop": …}`.
 */
object PushBridge {
  init {
    System.loadLibrary("ottiri-ffi")
  }

  /** `{"show": {…}}` or `{"drop": "<code>"}` for one sealed payload (`p`). */
  @JvmStatic
  external fun open(dir: String, sealed: String, nowMs: Long): String

  /** Whether enrollment `generation` is still current. */
  @JvmStatic
  external fun current(dir: String, generation: String): Boolean

  /**
   * Runs `post` only while enrollment `generation` is current, holding the push lock that
   * Forget's wipe takes across the check and `post`. False: nothing was run.
   */
  @JvmStatic
  external fun postIfCurrent(dir: String, generation: String, post: Runnable): Boolean
}
