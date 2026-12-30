// A window that is one big button, for realclick. It takes a click only
// while the HID system reads the mouse button down, as apps that check the
// session's button state do (#134): a click posted to the process leaves it
// red, a real click turns it green. The title counts presses (down), real
// clicks (real), the highest click count of a real click (clicks) and real
// right clicks (right). SIGUSR1 paints it white, as a list that reordered
// under the point. HIDCLICK_DISPLAY names the Agent Display to open on.
// HIDCLICK_EDGE=left opens it instead as a narrow borderless strip flush
// with the left edge of the main screen, the user's, for `glow`, which
// clicks through the Red Glow there; HIDCLICK_OUT names a file the counts
// go to as well. HIDCLICK_ESCAPE=once moves the window onto the user's main
// screen after the first real click, as an app that lays itself out again
// does; `always` moves it there again each time it comes back.
// HIDCLICK_ESCAPE_MS delays the first move. The title counts the moves
// (escapes). With HIDCLICK_MENU=1 a right press opens a menu, as a row of
// a chat list does, and counts then, since the menu takes the release;
// picked counts the choices of its one item.
import AppKit

final class Target: NSView {
  var down = 0, real = 0, clicks = 0, right = 0, picked = 0, escapes = 0
  var pending = false
  var moved = false

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func mouseDown(with event: NSEvent) { press(.left) }
  override func mouseUp(with event: NSEvent) { release(event) }
  override func rightMouseDown(with event: NSEvent) {
    press(.right)
    guard ProcessInfo.processInfo.environment["HIDCLICK_MENU"] == "1" else { return }
    if pending { right += 1 }
    pending = false
    show()
    let menu = NSMenu()
    menu.addItem(withTitle: "Pick this one", action: #selector(pick), keyEquivalent: "").target = self
    NSMenu.popUpContextMenu(menu, with: event, for: self)
  }
  override func rightMouseUp(with event: NSEvent) { release(event) }

  @objc func pick() {
    picked += 1
    show()
  }

  func press(_ button: CGMouseButton) {
    down += 1
    pending = CGEventSource.buttonState(.hidSystemState, button: button)
    show()
  }

  func release(_ event: NSEvent) {
    if pending {
      real += 1
      clicks = max(clicks, event.clickCount)
      if event.type == .rightMouseUp { right += 1 }
      if real == 1 { startEscaping() }
    }
    pending = false
    show()
  }

  func startEscaping() {
    let env = ProcessInfo.processInfo.environment
    guard let mode = env["HIDCLICK_ESCAPE"] else { return }
    let delay = Double(env["HIDCLICK_ESCAPE_MS"] ?? "0") ?? 0
    DispatchQueue.main.asyncAfter(deadline: .now() + delay / 1000) {
      self.escape()
      guard mode == "always" else { return }
      Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { _ in self.escape() }
    }
  }

  /// Move the window onto the main screen, the user's, unless it is there.
  func escape() {
    guard let window, let main = NSScreen.screens.first?.frame,
          !main.contains(NSPoint(x: window.frame.midX, y: window.frame.midY)) else { return }
    window.setFrameOrigin(NSPoint(x: main.midX - window.frame.width / 2, y: main.midY - window.frame.height / 2))
    escapes += 1
    show()
  }

  func show() {
    needsDisplay = true
    let counts = "HID down=\(down) real=\(real) clicks=\(clicks) right=\(right) picked=\(picked) escapes=\(escapes)"
    window?.title = counts
    if let out = ProcessInfo.processInfo.environment["HIDCLICK_OUT"] {
      try? counts.write(toFile: out, atomically: true, encoding: .utf8)
    }
  }

  override func draw(_ dirtyRect: NSRect) {
    (moved ? NSColor.white : real > 0 ? NSColor.systemGreen : NSColor.systemRed).setFill()
    bounds.fill()
  }
}

final class Delegate: NSObject, NSApplicationDelegate {
  var window: NSWindow!
  var moved: DispatchSourceSignal?

  func applicationDidFinishLaunching(_ note: Notification) {
    window = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 400, height: 300),
                      styleMask: [.titled], backing: .buffered, defer: false)
    let target = Target(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    window.contentView = target
    target.show()
    signal(SIGUSR1, SIG_IGN)
    moved = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .main)
    moved?.setEventHandler {
      target.moved = true
      target.show()
    }
    moved?.resume()
    if ProcessInfo.processInfo.environment["HIDCLICK_EDGE"] == "left", let main = NSScreen.screens.first {
      // A panel that never activates: the click leaves the user's front app.
      let strip = NSPanel(contentRect: NSRect(x: main.frame.minX, y: main.frame.midY - 120, width: 60, height: 240),
                          styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
      strip.level = .statusBar
      strip.contentView = target
      target.frame = NSRect(x: 0, y: 0, width: 60, height: 240)
      window = strip
      target.show()
      window.orderFrontRegardless()
      DispatchQueue.main.asyncAfter(deadline: .now() + 60) { exit(0) }
      return
    }
    // Never fall back to the user's screen.
    guard let value = ProcessInfo.processInfo.environment["HIDCLICK_DISPLAY"],
          let id = UInt32(value), CGDisplayVendorNumber(id) == 0x5353,
          let screen = NSScreen.screens.first(where: {
            ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == id
          }) else { exit(2) }
    window.setFrameOrigin(NSPoint(x: screen.frame.minX + 120, y: screen.frame.maxY - 420))
    window.orderFront(nil)
    DispatchQueue.main.asyncAfter(deadline: .now() + 180) { exit(0) }
  }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
