import ExpoModulesCore
import UIKit
import os.log

/// Keeps the app's content out of the app switcher: anyone holding the
/// unlocked phone could otherwise read the Inbox, a Chat View or a Terminal View on the
/// switcher's card or the stored snapshot without unlocking the App lock.
///
/// From `willResignActive` until `didBecomeActive` a dark window with a muted otter
/// ([CoverView]) sits above the app, its Modals and Alerts. On `willResignActive` the app's windows also end
/// editing: the keyboard and its suggestions live in a system window above any cover. The
/// keyboard is not brought back; the composer keeps its draft.
///
/// UIApplication notifications, not the delegate methods, so it works with and without the
/// UIScene lifecycle. It never locks, prompts or talks to JS: the App lock's behaviour is
/// unchanged (Face ID's sheet shows over the cover).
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
    let root = CoverController()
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

private final class CoverController: UIViewController {
  override func loadView() {
    view = CoverView()
  }

  override var preferredStatusBarStyle: UIStatusBarStyle { .lightContent }
}

/// Dark in every appearance. The system takes its picture right after the app leaves the front, so
/// the otter is drawn from shapes in here: no file that could be missing or late, no animation.
/// It is the head of `assets/art/otti.svg`, in one tone, with the face cut out of it.
private final class CoverView: UIView {
  private static let ground = UIColor(red: 0x10 / 255, green: 0x17 / 255, blue: 0x18 / 255, alpha: 1)
  private static let otter = UIColor(red: 0x2B / 255, green: 0x3A / 255, blue: 0x3B / 255, alpha: 1)
  /// The head is 216 units wide in the drawing.
  private static let scale: CGFloat = 150 / 216

  override init(frame: CGRect) {
    super.init(frame: frame)
    backgroundColor = Self.ground
    isOpaque = true
    contentMode = .redraw
    isAccessibilityElement = false
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) {
    fatalError("not from a storyboard")
  }

  override func draw(_ rect: CGRect) {
    Self.ground.setFill()
    UIRectFill(rect)
    guard let context = UIGraphicsGetCurrentContext() else {
      return
    }
    context.translateBy(x: bounds.midX, y: bounds.midY)
    context.scaleBy(x: Self.scale, y: Self.scale)

    Self.otter.setFill()
    circle(-72, -44, 22).fill()
    circle(72, -44, 22).fill()
    let head = UIBezierPath()
    head.move(to: CGPoint(x: -108, y: 10))
    curve(head, (-108, -42), (-61, -79), (0, -79))
    curve(head, (61, -79), (108, -42), (108, 10))
    curve(head, (108, 57), (60, 79), (0, 79))
    curve(head, (-60, 79), (-108, 57), (-108, 10))
    head.close()
    head.fill()

    Self.ground.setFill()
    circle(-46, -4, 11).fill()
    circle(46, -4, 11).fill()
    let nose = UIBezierPath()
    nose.move(to: CGPoint(x: -16, y: 14))
    bend(nose, (-16, 7), (0, 7))
    bend(nose, (16, 7), (16, 14))
    bend(nose, (16, 24), (0, 27))
    bend(nose, (-16, 24), (-16, 14))
    nose.close()
    nose.fill()

    Self.ground.setStroke()
    let lines = UIBezierPath()
    lines.lineWidth = 6
    lines.lineCapStyle = .round
    lines.lineJoinStyle = .round
    lines.move(to: CGPoint(x: 0, y: 27))
    lines.addLine(to: CGPoint(x: 0, y: 32))
    bend(lines, (-11, 45), (-22, 33))
    lines.move(to: CGPoint(x: 0, y: 32))
    bend(lines, (11, 45), (22, 33))
    for side: CGFloat in [-1, 1] {
      lines.move(to: CGPoint(x: 77 * side, y: 26))
      lines.addLine(to: CGPoint(x: 101 * side, y: 22))
      lines.move(to: CGPoint(x: 78 * side, y: 36))
      lines.addLine(to: CGPoint(x: 100 * side, y: 41))
    }
    lines.stroke()
  }

  private func circle(_ x: CGFloat, _ y: CGFloat, _ r: CGFloat) -> UIBezierPath {
    UIBezierPath(ovalIn: CGRect(x: x - r, y: y - r, width: 2 * r, height: 2 * r))
  }

  private func curve(
    _ path: UIBezierPath, _ a: (CGFloat, CGFloat), _ b: (CGFloat, CGFloat), _ to: (CGFloat, CGFloat)
  ) {
    path.addCurve(
      to: CGPoint(x: to.0, y: to.1), controlPoint1: CGPoint(x: a.0, y: a.1),
      controlPoint2: CGPoint(x: b.0, y: b.1))
  }

  private func bend(_ path: UIBezierPath, _ by: (CGFloat, CGFloat), _ to: (CGFloat, CGFloat)) {
    path.addQuadCurve(to: CGPoint(x: to.0, y: to.1), controlPoint: CGPoint(x: by.0, y: by.1))
  }
}
