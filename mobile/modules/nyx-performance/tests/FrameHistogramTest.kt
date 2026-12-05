package dev.nyxid.performance

fun main() {
  check(parsePeakRssBytes("Name:\tqa\nVmHWM:\t 12345 kB\nVmRSS:\t 100 kB\n") == 12345L * 1024)
  for (invalid in listOf("VmRSS: 123 kB", "VmHWM: 0 kB", "VmHWM: -1 kB", "VmHWM: 123 MB", "VmHWM: 999999999999999999999 kB")) {
    check(parsePeakRssBytes(invalid) == null)
  }
  val histogram = FrameHistogram(100.0)
  histogram.add(10.0, 1000.0 / 120, 2)
  histogram.add(16.0, 1000.0 / 60, 3)
  histogram.add(Double.NaN, 16.0)
  histogram.add(20.0, 0.0)
  val result = histogram.result(400.0)!!
  check(result["sample_count"] == 2)
  check(result["over_budget_count"] == 1)
  check(result["interval_p50_ms"] == 10.0)
  check(result["interval_p95_ms"] == 16.0)
  check(result["dropped_callback_count"] == 5)
  check(result["observed_fps"] == 2 * 1000.0 / 300)
  check(histogram.result(15101.0) == null)
  val bounded = FrameHistogram(0.0)
  repeat(12000) { bounded.add(8.33, 1000.0 / 120) }
  check(bounded.result(10000.0)!!["sample_count"] == 10000)
  check(bounded.result(10000.0)!!["over_budget_count"] == 0)
  val overflow = FrameHistogram(0.0)
  overflow.add(1400.0, 16.0)
  overflow.add(1300.0, 16.0)
  check(overflow.result(2000.0)!!["interval_p95_ms"] == 1400.0)
  val stalls = FrameHistogram(0.0)
  for (duration in listOf(699.99, 700.0, 700.01, 1500.0)) {
    stalls.add(duration, 16.0, droppedCallbacks = 3)
  }
  check(stalls.result(4000.0)!!["frozen_frame_count"] == 2)
  check(result["frozen_frame_count"] == 0)
  // Equal frame work durations can have very different observed render rates.
  val fast = FrameHistogram(0.0)
  repeat(120) { fast.add(2.0, 1000.0 / 120) }
  val slow = FrameHistogram(0.0)
  repeat(30) { slow.add(2.0, 1000.0 / 60) }
  check(fast.result(1000.0)!!["observed_fps"] == 120.0)
  check(slow.result(1000.0)!!["observed_fps"] == 30.0)
  println("PASS: Kotlin histogram honors dynamic budgets, invalid values, bounded counts and overflow percentiles")
}
