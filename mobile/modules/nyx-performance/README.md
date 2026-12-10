# Native performance measurements

This local Expo module measures application launch milestones, chat frame
timing and OS memory pressure. The JavaScript consent layer in `src/lib/performance` supplies a valid,
sampled grant before calling `startFrames` and rechecks it before sending the
result.

One native frame observer serves up to two overlapping drag and streaming
windows. JS ends each window within ten seconds. The native observer expires
fifteen seconds after its first window opens. Backgrounding the app, calling
`cancelFrames`, or destroying the module removes the observer.

Android samples `FrameMetrics.TOTAL_DURATION` against `DEADLINE` on API 31+ and
the current display refresh period on older supported versions. Android's
`dropped_callback_count` is an observer-delivery diagnostic, not a dropped frame
count. iOS measures successive `CADisplayLink` timestamps against the previous
callback's requested display period. This is main runloop/display cadence and
cannot claim GPU presentation hitch, frozen-frame or dropped-callback counts.
Budgets follow dynamic refresh rates, with a ten percent tolerance before an
observation counts as over budget. Analyze platforms and sources separately.

Android reports `frozen_frame_count` for observed frames with a total render
duration over 700 ms. iOS reports `long_display_link_interval_count` for
display callbacks separated by more than 700 ms. For a rate, filter to windows
carrying the relevant count, then divide its sum by the sum of `sample_count`
within one platform and scenario. Older binaries omit the count.

After an eligible window finishes, the bridge reads a single process-lifetime
RSS high-water mark. Android reads `VmHWM` from `/proc/self/status` off the
UI thread and converts KiB to bytes. Darwin returns `getrusage`'s `ru_maxrss`
in bytes. The event carries `peak_rss_bytes` and `peak_rss_source` together
when the OS read succeeds. Compare within one platform, environment and build.

The destination-bound device consent also enables process-wide OS memory
signals. UIKit warnings and Android low-memory callbacks count notifications.
MetricKit supplies per-period foreground and background memory-limit exits
and background memory-pressure exits. Android API 30+ exposes recent OS-confirmed
low-memory deaths through ApplicationExitInfo. Devices that omit the reason
and processes that never reopen can leave a gap in coverage. JS consumes bounded
counts through `readMemorySignals` on foreground entry and native wake-up.
Only the source, warning or termination, app state and count leave the module.
PostHog uses the report receipt date. RSS is separate from these signals.

The `observed_fps` field counts observed frame callbacks per second of elapsed
window time. Compare windows of the same platform, source and gesture.

Both implementations use a fixed 1,002-bin histogram, one millisecond percentile
precision and a maximum of 10,000 observations per window. Values over one second
share an overflow bin whose percentile uses the window's observed maximum.
Percentiles may round up by less than one millisecond. Do not average window P95s
as a global frame P95. JS projects a closed set of numeric fields. A scope change,
loss of focus or foreground, consent change, or disposal invalidates pending
frame results even if the original scope and visibility return before native
completion.

Launch measurement requires a pre-existing native consent mirror bound to the
build's configured performance destination. The mirror contains only a SHA-256
binding; the module does not transmit it. `setLaunchConsent(null)` invalidates
the current launch immediately. Granting consent during a launch authorizes a
subsequent cold launch or real background-to-foreground transition, without
reviving the launch that was already in progress. Rehydrating the same prior
grant preserves an eligible launch. JavaScript remains responsible for checking
the authoritative saved choice and current consent epoch before transmission.
Settings shows a loaded JavaScript choice and lets the user withdraw it even
when reconciliation of the native mirror fails. Explicit saves and withdrawals
continue to report native persistence errors.

On iOS, the supported cold origin is `didFinishLaunching`, excluding pre-main
time. A hot origin is `willEnterForeground` following `didEnterBackground`.
App-active uses `didBecomeActive`. The first-frame source is explicitly
`ios_window_commit_then_display_link_proxy`: a normal application window's
layer transaction completes and a later display-link callback occurs. This
proxy does not prove React Native content presentation or GPU completion.
Display observation starts only for a previously authorized launch.

On Android, a temporary Activity pause preserves the original sample for the
same native launch, including a cold launch paused before its first JavaScript
snapshot. An Activity stop ends that launch. A fresh hot launch receives a new
native ID and its own sampling decision.

`getLaunchSnapshot` exposes the launch kind, a process-local launch ID and
elapsed milestone values. `measureLaunchMilestone(id)` returns an elapsed value
only for the same authorized launch while the app is active. JavaScript combines
it with the visible, enabled login or chat input and navigation/overlay checks
to measure interaction readiness. Native launch values are bounded to two
minutes and contain no content or absolute timestamps.

The pure native histogram checks under `tests/` cover dynamic 120/60 Hz budgets,
invalid input, observation/time caps, Android callback drops and overflow values.
For Swift, run from `mobile/`:

```sh
xcrun swiftc modules/nyx-performance/ios/FrameHistogram.swift modules/nyx-performance/ios/LaunchTimingState.swift modules/nyx-performance/tests/main.swift -o /tmp/nyx-performance-swift-histogram-tests
/tmp/nyx-performance-swift-histogram-tests
```

For Kotlin, compile `FrameHistogram.kt`, `ProcessMemory.kt` and `tests/FrameHistogramTest.kt` together
with the project's Kotlin compiler and stdlib, then run
`dev.nyxid.performance.FrameHistogramTestKt`. Compile the Expo module against
the affected Android library target after autolinking. Full application builds,
device lifecycle checks and Apple framework integration remain separate from
these pure histogram checks.
