package com.ottiri.app.push

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging
import expo.modules.interfaces.permissions.PermissionsResponseListener
import expo.modules.interfaces.permissions.PermissionsStatus
import expo.modules.kotlin.Promise
import expo.modules.kotlin.exception.Exceptions
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import java.security.SecureRandom

/**
 * Push for JavaScript: the permission, the device token, taps and the foreground flag.
 * Decryption is not here: it runs in the push service, in Rust ([PushHandler]).
 */
class OttiriPushModule : Module() {
  private val context: Context
    get() = appContext.reactContext ?: throw Exceptions.ReactContextLost()

  /** A debuggable build (never a release build): the fake token without Firebase. */
  private fun debuggable(): Boolean =
    (context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0

  private fun hasFirebase(): Boolean =
    try {
      FirebaseApp.getApps(context).isNotEmpty()
    } catch (e: Throwable) {
      false
    }

  private fun devToken(): String {
    val p = PushState.prefs(context)
    val existing = p.getString("devToken", null)
    if (existing != null) return existing
    val b = ByteArray(12)
    SecureRandom().nextBytes(b)
    val t = "dev-" + b.joinToString("") { "%02x".format(it) }
    p.edit().putString("devToken", t).apply()
    return t
  }

  private fun permission(): String {
    val enabled = NotificationManagerCompat.from(context).areNotificationsEnabled()
    if (Build.VERSION.SDK_INT < 33) {
      return if (enabled) "granted" else "denied"
    }
    val granted = ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
      PackageManager.PERMISSION_GRANTED
    return when {
      granted && enabled -> "granted"
      granted -> "denied"
      PushState.prefs(context).getBoolean("asked", false) -> "denied"
      else -> "undetermined"
    }
  }

  override fun definition() = ModuleDefinition {
    Name("OttiriPush")

    Events("onTap", "onToken")

    OnCreate {
      PushState.onTap = { h -> sendEvent("onTap", mapOf("handle" to h)) }
      PushState.onToken = { sendEvent("onToken", emptyMap<String, Any?>()) }
    }

    OnDestroy {
      PushState.onTap = null
      PushState.onToken = null
    }

    OnActivityEntersForeground {
      PushState.foreground = true
      // A cold start's tap: the launch intent is there once the activity is.
      PushState.tapFrom(appContext.currentActivity?.intent)?.let { PushState.queueTap(it) }
    }

    OnActivityEntersBackground {
      PushState.foreground = false
    }

    OnNewIntent { intent ->
      PushState.tapFrom(intent)?.let { PushState.queueTap(it) }
    }

    Function("pushDir") {
      PushState.dir(context).absolutePath
    }

    AsyncFunction("permission") {
      permission()
    }

    AsyncFunction("requestPermission") { promise: Promise ->
      if (Build.VERSION.SDK_INT < 33 || permission() == "granted") {
        promise.resolve(permission())
        return@AsyncFunction
      }
      val perms = appContext.permissions
      if (perms == null) {
        promise.resolve(permission())
        return@AsyncFunction
      }
      PushState.prefs(context).edit().putBoolean("asked", true).apply()
      perms.askForPermissions(
        PermissionsResponseListener { result ->
          val r = result[Manifest.permission.POST_NOTIFICATIONS]
          promise.resolve(if (r?.status == PermissionsStatus.GRANTED) permission() else "denied")
        },
        Manifest.permission.POST_NOTIFICATIONS,
      )
    }

    AsyncFunction("getToken") { promise: Promise ->
      if (!hasFirebase()) {
        promise.resolve(
          if (debuggable()) mapOf("platform" to "android", "token" to devToken()) else null,
        )
        return@AsyncFunction
      }
      FirebaseMessaging.getInstance().token.addOnCompleteListener { t ->
        if (t.isSuccessful && !t.result.isNullOrEmpty()) {
          promise.resolve(mapOf("platform" to "android", "token" to t.result))
        } else {
          promise.resolve(null)
        }
      }
    }

    AsyncFunction("deleteToken") { promise: Promise ->
      PushState.prefs(context).edit().remove("devToken").apply()
      PushState.clearTap()
      if (!hasFirebase()) {
        promise.resolve(null)
        return@AsyncFunction
      }
      FirebaseMessaging.getInstance().deleteToken().addOnCompleteListener { promise.resolve(null) }
    }

    Function("takeTokenChanged") {
      PushState.takeTokenChanged(context)
    }

    Function("takeTap") {
      PushState.takeTap() ?: PushState.tapFrom(appContext.currentActivity?.intent)
    }

    Function("keepNotices") { thread: String, notices: List<String> ->
      Notifier.removeIf(context, thread) { it !in notices }
    }

    Function("clearDelivered") {
      Notifier.cancelAll(context)
      PushState.clearTap()
    }

    Function("openSettings") {
      val activity: Activity? = appContext.currentActivity
      val i = if (Build.VERSION.SDK_INT >= 26) {
        Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
          .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
      } else {
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
          .setData(android.net.Uri.parse("package:" + context.packageName))
      }
      if (activity != null) {
        activity.startActivity(i)
      } else {
        context.startActivity(i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
      }
    }
  }
}
