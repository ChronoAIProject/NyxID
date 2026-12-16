import Foundation
import UserNotifications

private final class ResponseDelegate: NotificationDelegate {
  let receive: (UNNotificationResponse, @escaping () -> Void) -> Bool
  init(_ receive: @escaping (UNNotificationResponse, @escaping () -> Void) -> Bool) {
    self.receive = receive
  }
  func didReceive(_ response: UNNotificationResponse, completionHandler: @escaping () -> Void) -> Bool {
    receive(response, completionHandler)
  }
}

private final class ReceiptCounts {
  private let lock = NSLock()
  private var counts: [ObjectIdentifier: Int] = [:]
  func record(_ response: UNNotificationResponse) {
    lock.withLock { counts[ObjectIdentifier(response), default: 0] += 1 }
  }
  func count(_ response: UNNotificationResponse) -> Int {
    lock.withLock { counts[ObjectIdentifier(response), default: 0] }
  }
}

@main
struct NotificationManagerTests {
  static let manager = NotificationCenterManager.shared
  static let center = UNUserNotificationCenter.current()

  static func deliver(_ response: UNNotificationResponse, completion: @escaping () -> Void) {
    manager.userNotificationCenter(center, didReceive: response, withCompletionHandler: completion)
  }

  static func main() {
    oneCompletion()
    selectiveReplay()
    reentrantRegistration()
    concurrentReplay()
    concurrentRegistry()
  }

  static func oneCompletion() {
    let first = ResponseDelegate { _, done in done(); done(); return true }
    let second = ResponseDelegate { _, done in done(); return true }
    manager.addDelegate(first)
    manager.addDelegate(second)
    defer { manager.removeDelegate(first); manager.removeDelegate(second) }
    var completions = 0
    deliver(UNNotificationResponse()) { completions += 1 }
    precondition(completions == 1, "Each OS response must complete once, regardless of delegate completion calls")
    print("PASS: completion")
  }

  static func selectiveReplay() {
    let handled = UNNotificationResponse()
    let pending = UNNotificationResponse()
    var completions = 0
    deliver(handled) { completions += 1 }
    deliver(pending) { completions += 1 }
    precondition(completions == 2, "Responses without delegates still complete")
    var firstSeen: [ObjectIdentifier] = []
    let first = ResponseDelegate { response, done in
      firstSeen.append(ObjectIdentifier(response))
      done()
      return response === handled
    }
    manager.addDelegate(first)
    manager.removeDelegate(first)
    precondition(firstSeen == [ObjectIdentifier(handled), ObjectIdentifier(pending)])
    var laterSeen: [ObjectIdentifier] = []
    let later = ResponseDelegate { response, done in
      laterSeen.append(ObjectIdentifier(response))
      done()
      return true
    }
    manager.addDelegate(later)
    manager.removeDelegate(later)
    precondition(laterSeen == [ObjectIdentifier(pending)], "Handling one response must retain the other pending response")
    precondition(completions == 2, "Replay must not repeat an OS completion")
    let unexpected = ResponseDelegate { _, _ in preconditionFailure("Handled responses must not replay") }
    manager.addDelegate(unexpected)
    manager.removeDelegate(unexpected)
    print("PASS: selective replay")
  }

  static func reentrantRegistration() {
    let response = UNNotificationResponse()
    var laterCount = 0
    let later = ResponseDelegate { received, _ in
      precondition(received === response)
      laterCount += 1
      return true
    }
    var first: ResponseDelegate!
    first = ResponseDelegate { received, _ in
      precondition(received === response)
      manager.removeDelegate(first!)
      manager.addDelegate(later)
      return false
    }
    manager.addDelegate(first)
    var completions = 0
    deliver(response) { completions += 1 }
    manager.removeDelegate(later)
    precondition(laterCount == 1, "A delegate registered during dispatch must receive the queued response")
    precondition(completions == 1)
    first = nil
    print("PASS: reentrancy")
  }

  static func concurrentReplay() {
    let entered = DispatchSemaphore(value: 0)
    let release = DispatchSemaphore(value: 0)
    let finished = DispatchSemaphore(value: 0)
    let response = UNNotificationResponse()
    let receipts = ReceiptCounts()
    let completions = ReceiptCounts()
    let first = ResponseDelegate { _, _ in
      entered.signal()
      precondition(release.wait(timeout: .now() + 5) == .success)
      return false
    }
    manager.addDelegate(first)
    DispatchQueue.global().async {
      deliver(response) { completions.record(response) }
      finished.signal()
    }
    precondition(entered.wait(timeout: .now() + 5) == .success)
    let later = ResponseDelegate { received, _ in receipts.record(received); return true }
    manager.addDelegate(later)
    manager.removeDelegate(first)
    release.signal()
    precondition(finished.wait(timeout: .now() + 5) == .success)
    manager.removeDelegate(later)
    precondition(receipts.count(response) == 1, "A concurrent registration must not miss the pending response")
    precondition(completions.count(response) == 1)
    let unexpected = ResponseDelegate { _, _ in preconditionFailure("Concurrent handling must consume the pending response") }
    manager.addDelegate(unexpected)
    manager.removeDelegate(unexpected)
    print("PASS: concurrent replay")
  }

  static func concurrentRegistry() {
    let responses = (0..<200).map { _ in UNNotificationResponse() }
    let receipts = ReceiptCounts()
    let completions = ReceiptCounts()
    let observer = ResponseDelegate { response, done in
      receipts.record(response)
      done()
      return true
    }
    manager.addDelegate(observer)
    DispatchQueue.concurrentPerform(iterations: responses.count) { index in
      let transient = ResponseDelegate { _, done in done(); return true }
      manager.addDelegate(transient)
      deliver(responses[index]) { completions.record(responses[index]) }
      manager.removeDelegate(transient)
    }
    manager.removeDelegate(observer)
    for response in responses {
      precondition(receipts.count(response) == 1)
      precondition(completions.count(response) == 1)
    }
    print("PASS: concurrent registry (200 registration/dispatch/removal cycles)")
  }
}
