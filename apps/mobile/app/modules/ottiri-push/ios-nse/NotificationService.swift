import Foundation
import UserNotifications

/// One completion for a notification: whichever of the opener and the expiry comes first
/// wins; a late one does nothing.
final class CompletionGate {
  private let lock = NSLock()
  private var handler: ((UNNotificationContent) -> Void)?

  func arm(_ h: @escaping (UNNotificationContent) -> Void) {
    lock.lock()
    handler = h
    lock.unlock()
  }

  /// True when this call delivered `content`.
  @discardableResult
  func complete(_ content: UNNotificationContent) -> Bool {
    lock.lock()
    let h = handler
    handler = nil
    lock.unlock()
    guard let h = h else { return false }
    h(content)
    return true
  }
}

/// Opens the sealed payload (`p`) in Rust and shows what PUSH.md allows. It never
/// leaves the gateway's placeholder text and never keeps routing metadata from the payload
/// as delivered: a tap carries only the opaque handle the opener made.
final class NotificationService: UNNotificationServiceExtension {
  static let appGroup = "group.com.ottiri.app"
  /// Well under the extension's budget (about 30 s), so a stalled lock still completes.
  static let lockTimeoutMs: UInt32 = 3000
  static let fallbackDropped = "Couldn't show the notification details."

  private let gate = CompletionGate()
  private var fallback: UNNotificationContent?

  override func didReceive(
    _ request: UNNotificationRequest,
    withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
  ) {
    gate.arm(contentHandler)
    let base = (request.content.mutableCopy() as? UNMutableNotificationContent) ?? UNMutableNotificationContent()
    // Anything the payload brought for routing goes (a forged `ottiri` key), and `p` with it.
    base.userInfo = [:]
    let dropped = Self.dropped(base, text: nil)
    fallback = dropped
    guard let p = request.content.userInfo["p"] as? String, let dir = Self.pushDir() else {
      gate.complete(dropped)
      return
    }
    // Off the callback thread: the lock wait is bounded, the expiry can still answer.
    DispatchQueue.global(qos: .userInitiated).async { [gate] in
      let (content, generation) = Self.content(base: base, dir: dir, sealed: p)
      guard let generation = generation else {
        gate.complete(content)
        return
      }
      // Handed to the system under the push lock Forget's wipe takes: a Forget is wholly
      // before (nothing shown) or wholly after (its cleanup removes it).
      let post = PostBox(gate: gate, content: content)
      let ctx = Unmanaged.passRetained(post).toOpaque()
      let posted = ottiri_push_post_if_current(dir, generation, Self.lockTimeoutMs, { ctx in
        guard let ctx = ctx else { return }
        let box = Unmanaged<PostBox>.fromOpaque(ctx).takeUnretainedValue()
        box.gate.complete(box.content)
      }, ctx)
      Unmanaged<PostBox>.fromOpaque(ctx).release()
      if !posted {
        gate.complete(Self.dropped(base, text: nil))
      }
    }
  }

  override func serviceExtensionTimeWillExpire() {
    gate.complete(fallback ?? Self.dropped(UNMutableNotificationContent(), text: nil))
  }

  static func pushDir() -> String? {
    FileManager.default
      .containerURL(forSecurityApplicationGroupIdentifier: appGroup)?
      .appendingPathComponent("push", isDirectory: true)
      .path
  }

  /// What a push that cannot be shown becomes: with the filtering entitlement nothing;
  /// without it a neutral, passive text that claims no update and routes nowhere.
  static func dropped(_ base: UNMutableNotificationContent, text: String?) -> UNNotificationContent {
    #if OTTIRI_NSE_FILTERING
      return UNNotificationContent()
    #else
      let c = (base.mutableCopy() as? UNMutableNotificationContent) ?? UNMutableNotificationContent()
      c.title = Bundle.main.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String ?? ""
      c.subtitle = ""
      c.body = text ?? fallbackDropped
      c.userInfo = [:]
      c.threadIdentifier = ""
      if #available(iOS 15.0, *) {
        c.interruptionLevel = .passive
        c.relevanceScore = 0
      }
      return c
    #endif
  }

  /// The content, and the enrollment generation to post it under (`nil`: a drop, shown as is).
  static func content(
    base: UNMutableNotificationContent, dir: String, sealed: String
  ) -> (UNNotificationContent, String?) {
    let now = UInt64(Date().timeIntervalSince1970 * 1000)
    guard let raw = ottiri_push_open(dir, sealed, now, lockTimeoutMs) else {
      return (dropped(base, text: nil), nil)
    }
    let json = String(cString: raw)
    ottiri_push_free(raw)
    guard let data = json.data(using: .utf8),
          let o = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
    else {
      return (dropped(base, text: nil), nil)
    }
    guard let show = o["show"] as? [String: Any] else {
      return (dropped(base, text: o["text"] as? String), nil)
    }
    let generation = show["generation"] as? String ?? ""
    let c = (base.mutableCopy() as? UNMutableNotificationContent) ?? UNMutableNotificationContent()
    c.title = show["title"] as? String ?? ""
    c.subtitle = show["subtitle"] as? String ?? ""
    let body = show["body"] as? String ?? ""
    if let extra = show["extra"] as? String, !extra.isEmpty {
      c.body = body + "\n" + extra
    } else {
      c.body = body
    }
    c.threadIdentifier = show["threadId"] as? String ?? ""
    // The tap's handle, and what it tells: the app removes it once that was seen. What was seen
    // elsewhere needs no work here: a newer push of a Host takes the place of the older one.
    let ours = ["tap", "notice"].reduce(into: [String: String]()) { $0[$1] = show[$1] as? String }
    c.userInfo = ours.isEmpty ? [:] : ["ottiri": ours]
    let silent = show["silent"] as? Bool ?? false
    // The gateway asks for no sound: it cannot know whether this one makes one.
    c.sound = silent ? nil : .default
    if #available(iOS 15.0, *) {
      let status = show["status"] as? String
      c.interruptionLevel = silent ? .passive
        : (status == "needs-you" || status == "asks-access") ? .timeSensitive : .active
    }
    return (c, generation)
  }
}

/// What the post callback needs (a C function pointer captures nothing).
final class PostBox {
  let gate: CompletionGate
  let content: UNNotificationContent

  init(gate: CompletionGate, content: UNNotificationContent) {
    self.gate = gate
    self.content = content
  }
}
