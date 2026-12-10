package dev.nyxid.performance

import android.app.ActivityManager
import android.app.ActivityManager.RunningAppProcessInfo
import android.app.Application
import android.app.ApplicationExitInfo
import android.content.ComponentCallbacks2
import android.content.SharedPreferences
import android.content.res.Configuration
import android.os.Build
import java.util.concurrent.CopyOnWriteArraySet

/** One instance per continuous grant. Android retains its own bounded exit history. */
@Suppress("DEPRECATION", "OVERRIDE_DEPRECATION")
internal class MemorySignals(
  private val app: Application,
  private val prefs: SharedPreferences,
  private val isVisible: () -> Boolean,
) : ComponentCallbacks2 {
  companion object {
    const val EXIT_CURSOR = "memory_exit_cursor"
    val listeners = CopyOnWriteArraySet<() -> Unit>()
  }

  // Only counts are kept, in memory. A process death can lose its last warning.
  private val warnings = mutableMapOf<String, Int>()
  private var active = true
  private var reading = false
  private var checkedHistory = false

  fun start() {
    // Existing installs which consented before OS memory collection was added
    // start coverage now. Never import an earlier history window on upgrade.
    if (!prefs.contains(EXIT_CURSOR)) prefs.edit().putLong(EXIT_CURSOR, System.currentTimeMillis()).apply()
    app.registerComponentCallbacks(this)
  }

  @Synchronized
  fun stop() {
    active = false
    warnings.clear()
    app.unregisterComponentCallbacks(this)
  }

  override fun onConfigurationChanged(newConfig: Configuration) = Unit
  override fun onLowMemory() = warning()
  override fun onTrimMemory(level: Int) {
    if (isRunningMemoryWarning(level)) warning()
  }

  private fun warning() {
    synchronized(this) {
      if (!active) return
      val state = if (isVisible()) "foreground" else "background"
      warnings[state] = ((warnings[state] ?: 0) + 1).coerceAtMost(10000)
    }
    listeners.forEach { it() }
  }

  /** Called on the module's background queue. A revoke invalidates an in-flight OS read. */
  fun read(): List<Map<String, Any>> {
    val needsHistory = synchronized(this) {
      if (!active || reading) return emptyList()
      reading = true
      !checkedHistory && Build.VERSION.SDK_INT >= 30
    }
    try {
      val history = if (needsHistory) runCatching { recentExits() }.getOrNull() else null
      synchronized(this) {
        if (!active) return emptyList()
        val rows = mutableListOf<Map<String, Any>>()
        if (history != null) {
          // Commit before releasing any counts. A restart or overlapping RN runtime
          // must not emit the same exit twice.
          val newest = history.newest
          if (newest == null || prefs.edit().putLong(EXIT_CURSOR, newest).commit()) {
            for ((state, count) in history.counts) {
              rows.add(signalRow("termination", "android_application_exit_info", state, count))
            }
            checkedHistory = true
          }
        }
        for ((state, count) in warnings) {
          rows.add(signalRow("warning", "android_component_callbacks", state, count))
        }
        warnings.clear()
        return rows
      }
    } finally {
      synchronized(this) { reading = false }
    }
  }

  private data class ExitCounts(val newest: Long?, val counts: Map<String, Int>)

  @android.annotation.TargetApi(30)
  private fun recentExits(): ExitCounts {
    // A relaunch after an update must never credit the previous binary's exits
    // to this build. The package update time and exit reason timestamps use epoch milliseconds.
    val lastUpdate = app.packageManager.getPackageInfo(app.packageName, 0).lastUpdateTime
    val since = maxOf(lastUpdate, prefs.getLong(EXIT_CURSOR, Long.MAX_VALUE))
    val manager = app.getSystemService(ActivityManager::class.java)
    val exits = manager.getHistoricalProcessExitReasons(app.packageName, 0, 64).filter {
      isCurrentMemoryExit(it.reason, it.processName, app.applicationInfo.processName, it.timestamp, since)
    }
    return ExitCounts(exits.maxOfOrNull { it.timestamp }, exits.groupingBy { exitAppState(it.importance) }.eachCount())
  }
}

private fun signalRow(signal: String, source: String, state: String, count: Int): Map<String, Any> =
  mapOf("signal" to signal, "source" to source, "app_state" to state, "count" to count)

@Suppress("DEPRECATION")
internal fun isRunningMemoryWarning(level: Int): Boolean =
  level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW || level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL

internal fun isCurrentMemoryExit(reason: Int, name: String?, mainName: String, timestamp: Long, since: Long): Boolean =
  reason == ApplicationExitInfo.REASON_LOW_MEMORY && name == mainName && timestamp > since

internal fun exitAppState(importance: Int): String = when (importance) {
  RunningAppProcessInfo.IMPORTANCE_FOREGROUND -> "foreground"
  in RunningAppProcessInfo.IMPORTANCE_CACHED until RunningAppProcessInfo.IMPORTANCE_GONE -> "background"
  else -> "unknown"
}
