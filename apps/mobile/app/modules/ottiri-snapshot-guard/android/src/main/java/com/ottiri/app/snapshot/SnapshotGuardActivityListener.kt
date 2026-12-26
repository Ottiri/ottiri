package com.ottiri.app.snapshot

import android.app.Activity
import android.os.Bundle
import expo.modules.core.interfaces.ReactActivityLifecycleListener

/** Applies [SnapshotGuard] each time the React activity is (re)created. */
class SnapshotGuardActivityListener : ReactActivityLifecycleListener {
  override fun onCreate(activity: Activity, savedInstanceState: Bundle?) {
    SnapshotGuard.apply(activity)
  }
}
