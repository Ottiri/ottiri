import Foundation
import UIKit
import UserNotifications

/// What the app delegate subscriber, the notification center delegate and the module share.
final class PushState {
  static let shared = PushState()

  /// The App Group both the app and the Notification Service Extension belong to.
  static let appGroup = "group.com.ottiri.app"

  private let lock = NSLock()
  private var token: String?
  private var tokenChanged = false
  private var tap: String?
  private var tokenWaiters: [(id: Int, f: (String?) -> Void)] = []
  private var nextWaiter = 0

  var onTap: ((String) -> Void)?
  var onToken: (() -> Void)?

  /// The push directory: the App Group container's `ottiri-push` (the extension reads it), or
  /// Application Support where there is no group (an unsigned simulator build).
  static func pushDir() -> URL {
    let fm = FileManager.default
    let base = fm.containerURL(forSecurityApplicationGroupIdentifier: appGroup)
      ?? fm.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    var dir = base.appendingPathComponent("ottiri-push", isDirectory: true)
    try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
    var values = URLResourceValues()
    values.isExcludedFromBackup = true
    try? dir.setResourceValues(values)
    return dir
  }

  /// A request to APNs is on its way.
  private var inFlight = false
  /// Failed requests in a row, and when the last one failed (the back-off).
  private var failures = 0
  private var lastFailure: Date?

  /// The back-off after `n` failures in a row: 5 s, doubling, at most 5 min.
  static func backoff(_ n: Int) -> TimeInterval {
    min(300, 5 * pow(2, Double(max(0, n - 1))))
  }

  /// APNs answered `registerForRemoteNotifications` (`nil`: it failed).
  ///
  /// `onToken` (and the changed flag) for a token that differs from the known one, and for a
  /// first token nobody is waiting for (it came after `getToken` gave up): the app then syncs
  /// once. The same token again is no news, so asking cannot loop through a sync.
  func setToken(_ data: Data?) {
    let hex = data.map { $0.map { String(format: "%02x", $0) }.joined() }
    lock.lock()
    inFlight = false
    var changed = false
    if let hex = hex {
      failures = 0
      lastFailure = nil
      changed = token == nil ? tokenWaiters.isEmpty : hex != token
      token = hex
      if changed {
        tokenChanged = true
      }
    } else {
      failures += 1
      lastFailure = Date()
    }
    let waiters = tokenWaiters
    tokenWaiters = []
    lock.unlock()
    waiters.forEach { $0.f(hex) }
    if changed {
      onToken?()
    }
  }

  /// Whether to ask APNs now: not with a token known, not while a request is on its way, and
  /// after a failure only once its back-off passed.
  func shouldAsk(now: Date = Date()) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    if token != nil || inFlight {
      return false
    }
    if let last = lastFailure, now.timeIntervalSince(last) < Self.backoff(failures) {
      return false
    }
    inFlight = true
    return true
  }

  func currentToken() -> String? {
    lock.lock()
    defer { lock.unlock() }
    return token
  }

  func clearToken() {
    lock.lock()
    token = nil
    inFlight = false
    failures = 0
    lastFailure = nil
    tokenChanged = false
    tap = nil
    lock.unlock()
  }

  /// Waits for `didRegisterForRemoteNotifications` (or its failure); its id, for
  /// [`giveUp`]. A known token answers at once (id -1).
  @discardableResult
  func waitForToken(_ f: @escaping (String?) -> Void) -> Int {
    lock.lock()
    if let t = token {
      lock.unlock()
      f(t)
      return -1
    }
    nextWaiter += 1
    let id = nextWaiter
    tokenWaiters.append((id: id, f: f))
    lock.unlock()
    return id
  }

  /// Waiter `id` stopped waiting (its timeout). With nobody left waiting, an unanswered
  /// request counts as a failure: the next ask is allowed after the back-off, and a token
  /// that still comes later is news (`onToken`).
  func giveUp(_ id: Int) {
    lock.lock()
    tokenWaiters.removeAll { $0.id == id }
    if tokenWaiters.isEmpty && inFlight && token == nil {
      inFlight = false
      failures += 1
      lastFailure = Date()
    }
    lock.unlock()
  }

  func takeTokenChanged() -> Bool {
    lock.lock()
    defer { lock.unlock() }
    let c = tokenChanged
    tokenChanged = false
    return c
  }

  func queueTap(_ handle: String) {
    lock.lock()
    tap = handle
    lock.unlock()
    onTap?(handle)
  }

  func takeTap() -> String? {
    lock.lock()
    defer { lock.unlock() }
    let t = tap
    tap = nil
    return t
  }

  func clearTap() {
    lock.lock()
    tap = nil
    lock.unlock()
  }
}

/// Foreground presentation and taps.
final class PushCenterDelegate: NSObject, UNUserNotificationCenterDelegate {
  static let shared = PushCenterDelegate()

  /// The app is in front: nothing is shown (the Relay holds pushes back too).
  func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    willPresent notification: UNNotification,
    withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
  ) {
    completionHandler([])
  }

  /// A tap: only the opaque handle the extension put in `userInfo["ottiri"]["tap"]`; the
  /// Rust core resolves it, or ignores it.
  func userNotificationCenter(
    _ center: UNUserNotificationCenter,
    didReceive response: UNNotificationResponse,
    withCompletionHandler completionHandler: @escaping () -> Void
  ) {
    let info = response.notification.request.content.userInfo
    if let x = info["ottiri"] as? [String: Any], let tap = x["tap"] as? String,
       !tap.isEmpty, tap.count <= 64 {
      PushState.shared.queueTap(tap)
    }
    completionHandler()
  }
}
