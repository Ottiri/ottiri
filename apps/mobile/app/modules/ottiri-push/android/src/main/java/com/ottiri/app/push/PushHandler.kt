package com.ottiri.app.push

import android.content.Context
import android.util.Log
import com.ottiri.app.vault.KeyVault
import com.ottiri.app.vault.VaultBridge
import org.json.JSONObject

/**
 * One sealed payload, from FCM ([PushService]) or the debug receiver: open it in Rust, then
 * post the notification unless the app is in front. Logs only the drop's reason code,
 * never content.
 */
object PushHandler {
  const val TAG = "OttiriPush"

  fun handle(context: Context, sealed: String) {
    val app = context.applicationContext
    val dir = PushState.dir(app).absolutePath
    val json = try {
      // A cold start runs no Expo module: the seal vault is installed here.
      VaultBridge.installSeal(KeyVault(app, KeyVault.SEAL_ALIAS))
      PushBridge.open(dir, sealed, System.currentTimeMillis())
    } catch (e: Throwable) {
      Log.i(TAG, "dropped internal")
      return
    }
    val o = try {
      JSONObject(json)
    } catch (e: Exception) {
      Log.i(TAG, "dropped internal")
      return
    }
    if (o.has("drop")) {
      Log.i(TAG, "dropped " + o.optString("drop"))
      return
    }
    o.optJSONObject("seen")?.let { seen ->
      val ids = seen.optJSONArray("notices") ?: return
      val gone = (0 until ids.length()).map { ids.optString(it) }.toSet()
      Notifier.removeIf(app, seen.optString("threadId")) { it in gone }
      Log.i(TAG, "seen elsewhere")
      return
    }
    val show = o.optJSONObject("show") ?: return
    if (PushState.foreground) {
      // Opened (the seq is recorded) but not shown: the app is in front.
      Log.i(TAG, "opened in the foreground, not shown")
      return
    }
    val generation = show.optString("generation")
    // Checked and posted under the push lock Forget's wipe takes: a Forget is wholly before
    // (nothing is posted) or wholly after (its cleanup removes it).
    if (!PushBridge.postIfCurrent(dir, generation, Runnable { Notifier.post(app, show) })) {
      Log.i(TAG, "dropped forgotten")
      return
    }
    Log.i(TAG, "shown " + show.optString("status"))
  }
}
