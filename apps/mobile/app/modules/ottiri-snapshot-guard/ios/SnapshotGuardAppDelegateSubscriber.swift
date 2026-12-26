import ExpoModulesCore
import UIKit
import os.log

/// Keeps the app's content out of the app switcher: anyone holding the
/// unlocked phone could otherwise read the Inbox, a Chat View or a Terminal View on the
/// switcher's card or the stored snapshot without unlocking the App lock.
///
/// From `willResignActive` until `didBecomeActive` a plain white window (like the lock's cover)
/// sits above the app, its Modals and Alerts. On `willResignActive` the app's windows also end
/// editing: the keyboard and its suggestions live in a system window above any cover. The
/// keyboard is not brought back; the composer keeps its draft.
///
/// UIApplication notifications, not the delegate methods, so it works with and without the
/// UIScene lifecycle. It never locks, prompts or talks to JS: the App lock's behaviour is
/// unchanged (Face ID's sheet shows over the white cover).
public class SnapshotGuardAppDelegateSubscriber: ExpoAppDelegateSubscriber {
  private static let log = OSLog(subsystem: "com.ottiri.app", category: "SnapshotGuard")

  private var cover: UIWindow?
  private var observing = false

  public func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
  ) -> Bool {
    if !observing {
      observing = true
      let center = NotificationCenter.default
      center.addObserver(
        self, selector: #selector(willResignActive),
        name: UIApplication.willResignActiveNotification, object: nil)
      center.addObserver(
        self, selector: #selector(didEnterBackground),
        name: UIApplication.didEnterBackgroundNotification, object: nil)
      center.addObserver(
        self, selector: #selector(didBecomeActive),
        name: UIApplication.didBecomeActiveNotification, object: nil)
    }
    return true
  }

  @objc private func willResignActive() {
    for window in contentWindows() {
      window.endEditing(true)
    }
    show()
  }

  @objc private func didEnterBackground() {
    show()
  }

  @objc private func didBecomeActive() {
    cover?.isHidden = true
    cover = nil
  }

  /// The app's own windows (never the cover), with or without scenes.
  private func contentWindows() -> [UIWindow] {
    var windows = UIApplication.shared.connectedScenes
      .compactMap { $0 as? UIWindowScene }
      .flatMap { $0.windows }
    if windows.isEmpty, let main = UIApplication.shared.delegate?.window ?? nil {
      windows = [main]
    }
    return windows.filter { $0 !== cover }
  }

  private func show() {
    if cover != nil {
      return
    }
    let windows = contentWindows()
    let content = windows.first(where: { $0.isKeyWindow }) ?? windows.first
    let window: UIWindow
    if let scene = content?.windowScene {
      window = UIWindow(windowScene: scene)
    } else if let content = content {
      window = UIWindow(frame: content.bounds)
    } else {
      os_log("no app window to cover; the snapshot is not hidden", log: Self.log, type: .error)
      return
    }
    let root = UIViewController()
    root.view.backgroundColor = .white
    window.rootViewController = root
    window.windowLevel = UIWindow.Level(rawValue: UIWindow.Level.alert.rawValue + 1)
    window.isHidden = false
    if window.isHidden {
      os_log("the cover window did not show; the snapshot is not hidden", log: Self.log, type: .error)
      return
    }
    cover = window
  }
}
