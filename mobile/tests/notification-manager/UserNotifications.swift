import Foundation

// Boundary doubles avoid creating a simulator app or contacting the OS service.
// Registry state, locking, replay and completion dispatch stay in Expo's source.
public final class UNNotification: NSObject {}
public final class UNNotificationResponse: NSObject {}

public struct UNNotificationPresentationOptions: OptionSet {
  public let rawValue: UInt
  public init(rawValue: UInt) { self.rawValue = rawValue }
}

public protocol UNUserNotificationCenterDelegate: AnyObject {
  func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
    withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void)
  func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
    withCompletionHandler completionHandler: @escaping () -> Void)
  func userNotificationCenter(_ center: UNUserNotificationCenter, openSettingsFor notification: UNNotification?)
}

public final class UNUserNotificationCenter: NSObject {
  private static let instance = UNUserNotificationCenter()
  public weak var delegate: UNUserNotificationCenterDelegate?
  public static func current() -> UNUserNotificationCenter { instance }
}
