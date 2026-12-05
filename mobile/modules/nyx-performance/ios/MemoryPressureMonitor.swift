import Foundation
import MetricKit
import UIKit

/// UIKit observations and incoming MetricKit payloads are reduced on the main queue.
final class MemoryPressureMonitor: NSObject, MXMetricManagerSubscriber {
  static let shared = MemoryPressureMonitor()
  static let didRecord = Notification.Name("NyxPerformanceDidRecordMemorySignal")

  private let defaults: UserDefaults
  private let build: String?
  private let key = "nyxid.performance.memory-grant.v1"
  private var binding: String?
  private var since = Date.distantFuture
  private var handledEnds = Set<Date>()
  private var pendingEnds = Set<Date>()
  private var warningObserver: NSObjectProtocol?
  private var counts: [Bucket: Int] = [:]

  private struct Bucket: Hashable {
    let source: String
    let state: String
  }

  init(defaults: UserDefaults = .standard, build: String? = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String) {
    self.defaults = defaults
    self.build = build
    super.init()
  }

  // The caller supplies only a binding validated against the installed binary.
  func setBinding(_ value: String?) {
    if binding == value, value != nil || defaults.object(forKey: key) == nil { return }
    if let observer = warningObserver {
      NotificationCenter.default.removeObserver(observer)
      warningObserver = nil
      MXMetricManager.shared.remove(self)
    }
    counts.removeAll()
    pendingEnds.removeAll()
    handledEnds.removeAll()
    binding = value
    guard let value, let build else {
      defaults.removeObject(forKey: key)
      return
    }
    if let record = defaults.dictionary(forKey: key), record["binding"] as? String == value,
       record["build"] as? String == build, let start = record["since"] as? Date,
       let ends = record["handledEnds"] as? [Date] {
      since = start
      handledEnds = Set(ends)
    } else {
      // A new grant or build excludes any OS reporting period spanning the change.
      since = Date()
      saveBoundaries()
    }

    warningObserver = NotificationCenter.default.addObserver(forName: UIApplication.didReceiveMemoryWarningNotification,
                                                             object: nil, queue: .main) { [weak self] _ in
      guard let self, self.binding == value else { return }
      let state: String
      switch UIApplication.shared.applicationState {
      case .active: state = "foreground"
      case .background: state = "background"
      default: state = "unknown"
      }
      self.add(1, source: "ios_uikit", state: state)
      NotificationCenter.default.post(name: Self.didRecord, object: self)
    }
    MXMetricManager.shared.add(self)
    // MetricKit can have a previous delivery that the app did not drain before exiting.
    DispatchQueue.global(qos: .utility).async { [weak self] in
      self?.didReceive(MXMetricManager.shared.pastPayloads)
    }
  }

  func didReceive(_ payloads: [MXMetricPayload]) {
    DispatchQueue.main.async { [weak self] in
      guard let self, self.binding != nil else { return }
      for payload in payloads {
        guard let exits = payload.applicationExitMetrics else { continue }
        self.recordPeriod(start: payload.timeStampBegin, end: payload.timeStampEnd,
                          multipleVersions: payload.includesMultipleApplicationVersions,
                          build: payload.metaData?.applicationBuildVersion,
                          foregroundLimit: exits.foregroundExitData.cumulativeMemoryResourceLimitExitCount,
                          backgroundLimit: exits.backgroundExitData.cumulativeMemoryResourceLimitExitCount,
                          backgroundPressure: exits.backgroundExitData.cumulativeMemoryPressureExitCount)
      }
      if !self.counts.isEmpty { NotificationCenter.default.post(name: Self.didRecord, object: self) }
    }
  }

  func recordPeriod(start: Date, end: Date, multipleVersions: Bool, build: String?,
                    foregroundLimit: Int, backgroundLimit: Int, backgroundPressure: Int) {
    guard binding != nil, let build, build == self.build, !multipleVersions,
          start >= since, end > start, end <= Date(),
          !handledEnds.contains(end), pendingEnds.insert(end).inserted else { return }
    add(foregroundLimit, source: "ios_metrickit_memory_resource_limit", state: "foreground")
    add(backgroundLimit, source: "ios_metrickit_memory_resource_limit", state: "background")
    add(backgroundPressure, source: "ios_metrickit_memory_pressure", state: "background")
  }

  private func add(_ count: Int, source: String, state: String) {
    guard count > 0 else { return }
    let bucket = Bucket(source: source, state: state)
    counts[bucket] = min(1_000_000, (counts[bucket] ?? 0) + min(count, 1_000_000))
  }

  func drain() -> [[String: Any]] {
    guard binding != nil else { return [] }
    if !pendingEnds.isEmpty {
      handledEnds.formUnion(pendingEnds)
      pendingEnds.removeAll()
      // Once the oldest retained windows expire, keep their lower bound so old
      // redeliveries remain ineligible. Newer delayed windows may arrive out of order.
      for end in handledEnds.sorted().dropLast(32) {
        since = max(since, end)
        handledEnds.remove(end)
      }
      saveBoundaries()
    }
    let rows: [[String: Any]] = counts.map { bucket, count in
      ["signal": bucket.source == "ios_uikit" ? "warning" : "termination",
       "source": bucket.source, "app_state": bucket.state, "count": count]
    }
    counts.removeAll()
    return rows
  }

  private func saveBoundaries() {
    guard let binding, let build else { return }
    defaults.set(["binding": binding, "build": build, "since": since, "handledEnds": Array(handledEnds)], forKey: key)
  }
}
