package com.ottiri.app.push

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Debug builds only (src/debug): `adb -s <emulator> shell am broadcast -n
 * com.ottiri.app/com.ottiri.app.push.DebugPushReceiver -a
 * com.ottiri.app.push.DEBUG_DELIVER --es p <sealedPayload>` delivers a push as FCM would,
 * through the same [PushHandler] (the emulator check without Firebase).
 */
class DebugPushReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val p = intent.getStringExtra("p") ?: return
    val pending = goAsync()
    Thread {
      try {
        PushHandler.handle(context, p)
      } finally {
        pending.finish()
      }
    }.start()
  }
}
