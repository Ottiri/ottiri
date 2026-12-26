package com.ottiri.app.push

import android.content.Context
import android.content.Intent
import java.io.File

/** What the push service and the module share in this process. */
object PushState {
  /** The app is in front (the module's activity lifecycle); a dead process is not. */
  @Volatile
  var foreground: Boolean = false

  /** The newest notification tap not yet taken by JavaScript: an opaque handle. */
  @Volatile
  private var tap: String? = null

  /** Called with each tap handle while the module is alive (it emits `onTap`). */
  @Volatile
  var onTap: ((String) -> Unit)? = null

  /** Called when FCM hands out a new token while the module is alive. */
  @Volatile
  var onToken: (() -> Unit)? = null

  const val EXTRA_TAP = "com.ottiri.app.push.TAP"
  private const val PREFS = "ottiri-push"
  private const val TOKEN_CHANGED = "tokenChanged"

  /** A tap's handle from `intent`, taken off it so a recreated activity does not repeat it. */
  fun tapFrom(intent: Intent?): String? {
    val h = intent?.getStringExtra(EXTRA_TAP) ?: return null
    intent.removeExtra(EXTRA_TAP)
    return h.takeIf { it.isNotEmpty() && it.length <= 64 }
  }

  @Synchronized
  fun queueTap(handle: String) {
    tap = handle
    onTap?.invoke(handle)
  }

  @Synchronized
  fun takeTap(): String? {
    val t = tap
    tap = null
    return t
  }

  /** Drops a queued tap (Forget). */
  @Synchronized
  fun clearTap() {
    tap = null
  }

  /** The push directory: app-private, never in Auto Backup. */
  fun dir(context: Context): File {
    val d = File(context.noBackupFilesDir, "ottiri-push")
    d.mkdirs()
    return d
  }

  fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

  /** FCM rotated the token: the app registers again on its next start. */
  fun markTokenChanged(context: Context) {
    prefs(context).edit().putBoolean(TOKEN_CHANGED, true).apply()
    onToken?.invoke()
  }

  fun takeTokenChanged(context: Context): Boolean {
    val p = prefs(context)
    val changed = p.getBoolean(TOKEN_CHANGED, false)
    if (changed) {
      p.edit().remove(TOKEN_CHANGED).apply()
    }
    return changed
  }
}
