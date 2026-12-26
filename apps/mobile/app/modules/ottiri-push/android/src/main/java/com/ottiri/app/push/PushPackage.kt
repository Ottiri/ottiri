package com.ottiri.app.push

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Bundle
import expo.modules.core.interfaces.Package
import expo.modules.core.interfaces.ReactActivityLifecycleListener

/**
 * Takes a notification tap's handle off the activity's intent as early as the activity
 * exists (a cold start's launch intent may be replaced before JavaScript asks), and off
 * every new intent. Found by Expo autolinking.
 */
class PushPackage : Package {
  override fun createReactActivityLifecycleListeners(
    activityContext: Context?,
  ): List<ReactActivityLifecycleListener> = listOf(PushTapListener())
}

class PushTapListener : ReactActivityLifecycleListener {
  override fun onCreate(activity: Activity?, savedInstanceState: Bundle?) {
    PushState.tapFrom(activity?.intent)?.let { PushState.queueTap(it) }
  }

  override fun onNewIntent(intent: Intent?): Boolean {
    PushState.tapFrom(intent)?.let { PushState.queueTap(it) }
    return false
  }
}
