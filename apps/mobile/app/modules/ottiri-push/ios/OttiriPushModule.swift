import ExpoModulesCore
import UIKit
import UserNotifications

/// Push for JavaScript on iOS: the permission, the APNs token, taps. Opening a push is
/// the Notification Service Extension's job (Rust over the C ABI), never JavaScript's.
public class OttiriPushModule: Module {
  /// The APNs environment this build's token belongs to. A simulator's token is always a
  /// sandbox one, whatever the build configuration.
  private static var apnsEnv: String {
    #if DEBUG || targetEnvironment(simulator)
      return "development"
    #else
      return "production"
    #endif
  }

  private static func permission(_ s: UNAuthorizationStatus) -> String {
    switch s {
    case .authorized, .provisional, .ephemeral: return "granted"
    case .denied: return "denied"
    default: return "undetermined"
    }
  }

  public func definition() -> ModuleDefinition {
    Name("OttiriPush")

    Events("onTap", "onToken")

    OnCreate {
      PushState.shared.onTap = { [weak self] h in self?.sendEvent("onTap", ["handle": h]) }
      PushState.shared.onToken = { [weak self] in self?.sendEvent("onToken", [:]) }
    }

    OnDestroy {
      PushState.shared.onTap = nil
      PushState.shared.onToken = nil
    }

    Function("pushDir") { () -> String in
      PushState.pushDir().path
    }

    AsyncFunction("permission") { (promise: Promise) in
      UNUserNotificationCenter.current().getNotificationSettings { s in
        promise.resolve(Self.permission(s.authorizationStatus))
      }
    }

    AsyncFunction("requestPermission") { (promise: Promise) in
      UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { granted, _ in
        if granted {
          DispatchQueue.main.async { UIApplication.shared.registerForRemoteNotifications() }
        }
        UNUserNotificationCenter.current().getNotificationSettings { s in
          promise.resolve(Self.permission(s.authorizationStatus))
        }
      }
    }

    AsyncFunction("getToken") { (promise: Promise) in
      UNUserNotificationCenter.current().getNotificationSettings { s in
        guard Self.permission(s.authorizationStatus) == "granted" else {
          promise.resolve(nil)
          return
        }
        let done = NSLock()
        var settled = false
        let finish: (String?) -> Void = { t in
          done.lock()
          defer { done.unlock() }
          if settled { return }
          settled = true
          promise.resolve(t.map { ["platform": "ios", "token": $0, "apnsEnv": Self.apnsEnv] })
        }
        // A known token is answered at once; APNs is asked only while there is none and no
        // request is on its way (after a failure, with a back-off).
        let waiter = PushState.shared.waitForToken(finish)
        if PushState.shared.shouldAsk() {
          DispatchQueue.main.async { UIApplication.shared.registerForRemoteNotifications() }
        }
        DispatchQueue.global().asyncAfter(deadline: .now() + 15) {
          PushState.shared.giveUp(waiter)
          finish(PushState.shared.currentToken())
        }
      }
    }

    AsyncFunction("deleteToken") { (promise: Promise) in
      DispatchQueue.main.async {
        UIApplication.shared.unregisterForRemoteNotifications()
        PushState.shared.clearToken()
        promise.resolve(nil)
      }
    }

    Function("takeTokenChanged") { () -> Bool in
      PushState.shared.takeTokenChanged()
    }

    Function("takeTap") { () -> String? in
      PushState.shared.takeTap()
    }

    Function("keepNotices") { (thread: String, notices: [String]) in
      let center = UNUserNotificationCenter.current()
      center.getDeliveredNotifications { shown in
        let gone = shown.map(\.request).filter { r in
          guard r.content.threadIdentifier == thread,
                let ours = r.content.userInfo["ottiri"] as? [String: Any],
                let notice = ours["notice"] as? String
          else { return false }
          return !notices.contains(notice)
        }
        if !gone.isEmpty {
          center.removeDeliveredNotifications(withIdentifiers: gone.map(\.identifier))
        }
      }
    }

    Function("clearDelivered") {
      UNUserNotificationCenter.current().removeAllDeliveredNotifications()
      PushState.shared.clearTap()
    }

    Function("openSettings") {
      DispatchQueue.main.async {
        let s: String
        if #available(iOS 16.0, *) {
          s = UIApplication.openNotificationSettingsURLString
        } else {
          s = UIApplication.openSettingsURLString
        }
        if let url = URL(string: s) {
          UIApplication.shared.open(url)
        }
      }
    }
  }
}
