package com.ottiri.app.snapshot

import android.content.Context
import expo.modules.core.interfaces.Package
import expo.modules.core.interfaces.ReactActivityLifecycleListener

/** Found by Expo autolinking (a `*Package.kt` importing `Package`); it has no JS module. */
class SnapshotGuardPackage : Package {
  override fun createReactActivityLifecycleListeners(
    activityContext: Context?,
  ): List<ReactActivityLifecycleListener> = listOf(SnapshotGuardActivityListener())
}
