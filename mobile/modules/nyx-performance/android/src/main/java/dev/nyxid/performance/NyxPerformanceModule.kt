package dev.nyxid.performance

import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.FrameMetrics
import android.view.Window
import expo.modules.kotlin.functions.Queues
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition

/** Frame observers run only during a JS-authorized session. */
class NyxPerformanceModule : Module() {
  // A callback can overlap JS teardown. A later active drain still sees the count.
  private val notifyMemory: () -> Unit = {
    try { sendEvent("onMemorySignal") } catch (_: RuntimeException) { }
  }
  private val main = Handler(Looper.getMainLooper())
  private val sessions = LinkedHashMap<String, FrameHistogram>()
  private var attached: Window? = null
  private var foreground = true
  private val expires = Runnable { cancelAll() }
  private fun now() = SystemClock.uptimeMillis().toDouble()
  private val listener = Window.OnFrameMetricsAvailableListener { window, metrics, dropped ->
    if (foreground) {
      val refreshBudget = 1000.0 / (window.decorView.display?.refreshRate?.takeIf { it > 0 } ?: 60f)
      val deadline = if (Build.VERSION.SDK_INT >= 31) metrics.getMetric(FrameMetrics.DEADLINE) / 1_000_000.0 else 0.0
      val duration = metrics.getMetric(FrameMetrics.TOTAL_DURATION) / 1_000_000.0
      for (histogram in sessions.values) histogram.add(duration, if (deadline > 0) deadline else refreshBudget, dropped)
    }
  }
  private fun cancelAll() {
    sessions.clear()
    attached?.removeOnFrameMetricsAvailableListener(listener)
    attached = null
    main.removeCallbacks(expires)
  }
  private fun pause() {
    foreground = false
    cancelAll()
  }
  override fun definition() = ModuleDefinition {
    Name("NyxPerformance")
    Events("onMemorySignal")
    OnStartObserving("onMemorySignal") { MemorySignals.listeners.add(notifyMemory) }
    OnStopObserving("onMemorySignal") { MemorySignals.listeners.remove(notifyMemory) }
    AsyncFunction("readMemorySignals") { LaunchMonitor.readMemorySignals() }.runOnQueue(Queues.DEFAULT)
    // Expo's default async module queue keeps the bounded procfs read off the UI thread.
    AsyncFunction("getPeakRssBytes") { readPeakRssBytes() }.runOnQueue(Queues.DEFAULT)
    OnActivityEntersForeground {
      main.post {
        foreground = true
      }
    }
    OnActivityEntersBackground { main.post { pause() } }
    OnDestroy {
      MemorySignals.listeners.remove(notifyMemory)
      main.post { pause(); LaunchMonitor.invalidate() }
    }
    AsyncFunction("setLaunchConsent") { binding: String? ->
      LaunchMonitor.consent(binding, appContext.currentActivity)
    }.runOnQueue(Queues.MAIN)
    AsyncFunction("getLaunchSnapshot") { LaunchMonitor.snapshot() }.runOnQueue(Queues.MAIN)
    AsyncFunction("measureLaunchMilestone") { launchId: Long -> LaunchMonitor.milestone(launchId) }.runOnQueue(Queues.MAIN)
    AsyncFunction("startFrames") { token: String ->
      val window = appContext.currentActivity?.window
      if (!foreground || window == null || !token.matches(Regex("^[a-z0-9-]{1,64}$")) || sessions.size >= 2 || sessions.containsKey(token)) false
      else {
        if (attached !== window) {
          cancelAll()
          attached = window
          window.addOnFrameMetricsAvailableListener(listener, main)
        }
        sessions[token] = FrameHistogram(now())
        if (sessions.size == 1) main.postDelayed(expires, 15000)
        true
      }
    }.runOnQueue(Queues.MAIN)
    AsyncFunction("stopFrames") { token: String ->
      val value = sessions.remove(token)?.result(now())?.plus("measurement_source" to "android_frame_metrics")
      if (sessions.isEmpty()) cancelAll()
      value
    }.runOnQueue(Queues.MAIN)
    AsyncFunction("cancelFrames") { cancelAll() }.runOnQueue(Queues.MAIN)
  }
}
