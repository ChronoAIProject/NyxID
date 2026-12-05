import Foundation

@main
struct MemoryPressureTests {
  static func main() {
    let suite = "dev.nyxid.memory-pressure-tests." + UUID().uuidString
    let defaults = UserDefaults(suiteName: suite)!
    defer { defaults.removePersistentDomain(forName: suite) }
    let build = "123"
    let now = Date()
    let start = now.addingTimeInterval(-10)
    let end = now.addingTimeInterval(-1)
    let key = "nyxid.performance.memory-grant.v1"
    let monitor = MemoryPressureMonitor(defaults: defaults, build: build)

    func record(_ receiver: MemoryPressureMonitor, from: Date = start, to: Date = end,
                build: String? = "123", multi: Bool = false) {
      receiver.recordPeriod(start: from, end: to, multipleVersions: multi, build: build,
                            foregroundLimit: 2, backgroundLimit: 3, backgroundPressure: 4)
    }
    record(monitor)
    precondition(monitor.drain().isEmpty)
    defaults.set(["binding": "trusted", "build": build, "since": now.addingTimeInterval(-60),
                  "handledEnds": [Date]()], forKey: key)
    monitor.setBinding("trusted")
    record(monitor, from: now.addingTimeInterval(-100))
    record(monitor, build: "124")
    record(monitor, build: nil)
    record(monitor, multi: true)
    precondition(monitor.drain().isEmpty, "A report must be entirely within this grant and version")
    record(monitor)
    record(monitor)
    let rows = monitor.drain()
    precondition(rows.count == 3)
    precondition(rows.allSatisfy { $0["signal"] as? String == "termination" && $0.count == 4 })
    let counts = Dictionary(uniqueKeysWithValues: rows.map {
      ($0["source"] as! String + "/" + ($0["app_state"] as! String), $0["count"] as! Int)
    })
    precondition(counts == ["ios_metrickit_memory_resource_limit/foreground": 2,
                            "ios_metrickit_memory_resource_limit/background": 3,
                            "ios_metrickit_memory_pressure/background": 4])
    precondition(monitor.drain().isEmpty)
    let restored = MemoryPressureMonitor(defaults: defaults, build: build)
    restored.setBinding("trusted")
    record(restored)
    precondition(restored.drain().isEmpty, "A payload returned again after launch must be counted once")
    record(restored, from: now.addingTimeInterval(-30), to: now.addingTimeInterval(-20))
    precondition(restored.drain().count == 3, "A distinct late window remains eligible")
    restored.setBinding(nil)
    precondition(defaults.object(forKey: key) == nil)
    restored.setBinding("trusted")
    record(restored)
    precondition(restored.drain().isEmpty, "A regrant must not authorize an earlier period")
    monitor.setBinding(nil)
    restored.setBinding(nil)
    print("PASS: MetricKit consent intervals, release attribution, pressure vs limits, replay and withdrawal")
  }
}
