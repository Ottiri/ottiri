package com.ottiri.app.snapshot

import android.app.Activity
import android.app.ActivityManager
import android.content.pm.ApplicationInfo
import android.os.Build
import android.view.WindowManager

/**
 * Keeps the app's content out of the recents (app switcher) thumbnail: anyone
 * holding the unlocked phone could otherwise read the Inbox, a Chat View or a Terminal View there
 * without unlocking the App lock.
 *
 * - Android 13+ (API 33): the task snapshot is turned off. Screenshots and `adb screencap` read
 *   the display, not task snapshots, so they keep working (the emulator checks rely on that).
 * - Android 12 and older: there is no such switch, so release builds set FLAG_SECURE for the
 *   activity's whole life (no user screenshots there). It is never cleared on resume: on API
 *   24/25 the thumbnail is taken before onPause, so a toggle would race. Debuggable builds skip
 *   it, so `adb screencap` works on any API.
 *
 * The system draws the card itself then: a plain area in the task's background colour. It takes no
 * picture of ours, so there is no logo. [darken] makes it dark instead of white, and up to
 * Android 12 `plugins/withDarkCard.js` does.
 *
 * It never locks, prompts or talks to JS: the App lock's behaviour is unchanged.
 */
object SnapshotGuard {
  fun apply(activity: Activity) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      activity.setRecentsScreenshotEnabled(false)
    } else if (activity.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE == 0) {
      // Not BuildConfig.DEBUG: AGP 8 library modules have no BuildConfig by default.
      activity.window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
    }
    darken(activity)
  }

  /** The card's colour, in the light and the dark appearance. Older versions cannot be told here. */
  fun darken(activity: Activity) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      activity.setTaskDescription(
        ActivityManager.TaskDescription.Builder()
          .setPrimaryColor(GROUND)
          .setBackgroundColor(GROUND)
          .setStatusBarColor(GROUND)
          .setNavigationBarColor(GROUND)
          .build(),
      )
    }
  }

  /** `#101718`, the background of the app's dark appearance and its splash screen. */
  private const val GROUND = 0xFF101718.toInt()
}
