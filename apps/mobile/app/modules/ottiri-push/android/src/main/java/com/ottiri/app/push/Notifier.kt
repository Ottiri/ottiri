package com.ottiri.app.push

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import org.json.JSONObject

/**
 * Posts what the opener returned: one notification per Host (tag = its collapse id), a private
 * version with the text and a public one without it (the lock screen when the phone hides
 * sensitive content), and a tap that carries only the opaque handle.
 */
object Notifier {
  private const val ID = 1
  /** What a notification tells: it goes once that was seen. */
  private const val NOTICE = "com.ottiri.app.push.NOTICE"

  private fun ensureChannel(context: Context, id: String, name: String) {
    if (Build.VERSION.SDK_INT < 26) return
    val nm = context.getSystemService(NotificationManager::class.java) ?: return
    val importance = if (id == "needs-you" || id == "asks-access") {
      NotificationManager.IMPORTANCE_HIGH
    } else {
      NotificationManager.IMPORTANCE_DEFAULT
    }
    val ch = NotificationChannel(id, name.ifEmpty { id }, importance)
    ch.lockscreenVisibility = NotificationCompat.VISIBILITY_PRIVATE
    // Creating an existing channel only updates its name.
    nm.createNotificationChannel(ch)
  }

  fun post(context: Context, show: JSONObject) {
    val nm = NotificationManagerCompat.from(context)
    if (!nm.areNotificationsEnabled()) return
    val channel = show.optString("channel", "needs-you")
    ensureChannel(context, channel, show.optString("channelName"))
    val tag = show.optString("threadId")
    val launch = context.packageManager.getLaunchIntentForPackage(context.packageName)
      ?: return
    launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
    show.optString("tap").takeIf { it.isNotEmpty() }?.let { launch.putExtra(PushState.EXTRA_TAP, it) }
    val pi = PendingIntent.getActivity(
      context,
      tag.hashCode(),
      launch,
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
    val body = show.optString("body")
    val extra = show.optString("extra")
    val big = if (extra.isEmpty()) body else body + "\n" + extra
    val public = NotificationCompat.Builder(context, channel)
      .setSmallIcon(R.drawable.ottiri_notification)
      .setContentTitle(show.optString("publicTitle"))
      .setContentText(show.optString("publicBody"))
      .build()
    val notice = Bundle()
    show.optString("notice").takeIf { it.isNotEmpty() }?.let { notice.putString(NOTICE, it) }
    val n = NotificationCompat.Builder(context, channel)
      .addExtras(notice)
      .setSilent(show.optBoolean("silent"))
      .setSmallIcon(R.drawable.ottiri_notification)
      .setContentTitle(show.optString("title"))
      .setContentText(body)
      .setSubText(show.optString("subtitle"))
      .setStyle(NotificationCompat.BigTextStyle().bigText(big))
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setPublicVersion(public)
      .setCategory(NotificationCompat.CATEGORY_MESSAGE)
      .setPriority(
        if (channel == "needs-you" || channel == "asks-access") NotificationCompat.PRIORITY_HIGH else NotificationCompat.PRIORITY_DEFAULT,
      )
      .setOnlyAlertOnce(false)
      .setAutoCancel(true)
      .setContentIntent(pi)
      .build()
    try {
      nm.notify(tag, ID, n)
    } catch (e: SecurityException) {
      // No POST_NOTIFICATIONS: nothing to show.
    }
  }

  /** Removes the notification of `thread` if `gone` says so of the notice it tells. */
  fun removeIf(context: Context, thread: String, gone: (String) -> Boolean) {
    val nm = context.getSystemService(NotificationManager::class.java) ?: return
    for (n in nm.activeNotifications) {
      val notice = n.notification.extras.getString(NOTICE) ?: continue
      if (n.tag == thread && gone(notice)) nm.cancel(n.tag, n.id)
    }
  }

  fun cancelAll(context: Context) {
    NotificationManagerCompat.from(context).cancelAll()
  }
}
