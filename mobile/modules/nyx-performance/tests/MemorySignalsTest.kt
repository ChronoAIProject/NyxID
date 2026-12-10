package dev.nyxid.performance

import android.app.ActivityManager.RunningAppProcessInfo
import android.app.ApplicationExitInfo
import android.content.ComponentCallbacks2

@Suppress("DEPRECATION")
fun main() {
  check(isRunningMemoryWarning(ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW))
  check(isRunningMemoryWarning(ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL))
  for (level in listOf(ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN, ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE,
    ComponentCallbacks2.TRIM_MEMORY_BACKGROUND, ComponentCallbacks2.TRIM_MEMORY_COMPLETE)) {
    check(!isRunningMemoryWarning(level))
  }
  val name = "dev.nyxid.app"
  val low = ApplicationExitInfo.REASON_LOW_MEMORY
  check(isCurrentMemoryExit(low, name, name, 102, 101))
  check(!isCurrentMemoryExit(low, name, name, 101, 101)) // consumed, old build or prior grant
  check(!isCurrentMemoryExit(low, name, name, 100, 101))
  check(!isCurrentMemoryExit(low, "$name:worker", name, 102, 101))
  for (other in listOf(ApplicationExitInfo.REASON_USER_REQUESTED, ApplicationExitInfo.REASON_SIGNALED,
    ApplicationExitInfo.REASON_ANR, ApplicationExitInfo.REASON_CRASH, ApplicationExitInfo.REASON_OTHER)) {
    check(!isCurrentMemoryExit(other, name, name, 102, 101))
  }
  check(exitAppState(RunningAppProcessInfo.IMPORTANCE_FOREGROUND) == "foreground")
  check(exitAppState(RunningAppProcessInfo.IMPORTANCE_CACHED) == "background")
  check(exitAppState(RunningAppProcessInfo.IMPORTANCE_VISIBLE) == "unknown")
  check(exitAppState(RunningAppProcessInfo.IMPORTANCE_GONE) == "unknown")
  println("PASS: Android warning levels, confirmed main-process exit scope and ambiguous importance")
}
