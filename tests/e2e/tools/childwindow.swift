// An app whose window opens a second window a moment after a click, as a
// chat app's image viewer does (#342): "Main clicks=N" fills with one
// button-like view; a press on it opens "Child N" CHILD_DELAY_MS (default
// 0) later, in the middle of the main screen, the user's, where an app
// that centers a new window puts it. CHILD_OUT names a file for the time it
// opened, in ms since 1970. It never activates itself.
import AppKit

final class Opener: NSView {
  var clicks = 0
  var opened: [NSWindow] = []

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  override func mouseDown(with event: NSEvent) {
    clicks += 1
    window?.title = "Main clicks=\(clicks)"
    let ms = Double(ProcessInfo.processInfo.environment["CHILD_DELAY_MS"] ?? "") ?? 0
    let n = clicks
    DispatchQueue.main.asyncAfter(deadline: .now() + ms / 1000) { [unowned self] in
      let screen = NSScreen.screens[0].visibleFrame
      let size = NSSize(width: 360, height: 240)
      let frame = NSRect(x: screen.midX - size.width / 2, y: screen.midY - size.height / 2,
                         width: size.width, height: size.height)
      let child = NSWindow(contentRect: frame, styleMask: [.titled, .closable],
                           backing: .buffered, defer: false)
      child.title = "Child \(n)"
      child.isReleasedWhenClosed = false
      child.setFrame(frame, display: false)
      child.orderFrontRegardless()
      self.opened.append(child)
      if let out = ProcessInfo.processInfo.environment["CHILD_OUT"] {
        let ms = Int(Date().timeIntervalSince1970 * 1000)
        try? "\(ms)".write(toFile: out, atomically: true, encoding: .utf8)
      }
    }
  }

  override func draw(_ dirtyRect: NSRect) {
    NSColor.systemTeal.setFill()
    bounds.fill()
  }
}

final class Delegate: NSObject, NSApplicationDelegate {
  var window: NSWindow!

  func applicationDidFinishLaunching(_ note: Notification) {
    window = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 480, height: 320),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
    window.title = "Main clicks=0"
    window.isReleasedWhenClosed = false
    window.contentView = Opener(frame: NSRect(x: 0, y: 0, width: 480, height: 320))
    window.orderFrontRegardless()
  }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
