// A plain window for Viewer Passthrough's checks (ADR 0029). It writes, for
// every mouse event it sees, where the event says it is and where the
// pointer itself is (+[NSEvent mouseLocation]), both in global top-left
// points. Its right half shows the I-beam cursor while the app is active,
// so the Viewer's cursor layer has a second shape to follow.
//
// PAD_MENU=1: a mouse up opens a menu at the pointer, placed by
// +[NSEvent mouseLocation] as #348's app placed its menus. The state then
// says where the menu opened and which item was picked.
//
// PAD_STATE names a JSON file the app rewrites on each change: its window's
// frame, the counts, the last event, the menu. PAD_LOG names a file each
// event is appended to.
import AppKit

let env = ProcessInfo.processInfo.environment
let menuMode = env["PAD_MENU"] == "1"

func top(_ p: NSPoint) -> [CGFloat] {
  [p.x, NSScreen.screens[0].frame.height - p.y]
}

func note(_ line: String) {
  guard let path = env["PAD_LOG"] else { return }
  let text = String(format: "%.3f ", Date().timeIntervalSince1970) + line + "\n"
  if let handle = FileHandle(forWritingAtPath: path) {
    handle.seekToEndOfFile(); handle.write(text.data(using: .utf8)!); handle.closeFile()
  } else {
    FileManager.default.createFile(atPath: path, contents: text.data(using: .utf8))
  }
}

final class Pad: NSView {
  weak var app: App?
  override var isFlipped: Bool { true }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func draw(_ dirty: NSRect) {
    NSColor(white: 0.95, alpha: 1).setFill(); bounds.fill()
    NSColor(calibratedRed: 0.85, green: 0.9, blue: 1, alpha: 1).setFill()
    NSRect(x: bounds.midX, y: 0, width: bounds.width / 2, height: bounds.height).fill()
    "pad: arrow | I-beam".draw(at: NSPoint(x: 16, y: 16), withAttributes: [.font: NSFont.boldSystemFont(ofSize: 15)])
  }
  override func resetCursorRects() {
    addCursorRect(NSRect(x: bounds.midX, y: 0, width: bounds.width / 2, height: bounds.height), cursor: .iBeam)
  }
  override func updateTrackingAreas() {
    trackingAreas.forEach(removeTrackingArea)
    addTrackingArea(NSTrackingArea(rect: bounds, options: [.mouseMoved, .activeAlways, .inVisibleRect], owner: self))
  }
  override func mouseDown(with event: NSEvent) { app?.saw("down", event) }
  override func mouseDragged(with event: NSEvent) { app?.saw("drag", event) }
  override func mouseMoved(with event: NSEvent) { app?.saw("move", event) }
  override func mouseUp(with event: NSEvent) {
    app?.saw("up", event)
    if menuMode { app?.openMenu() }
  }
}

final class App: NSObject, NSApplicationDelegate, NSWindowDelegate {
  var window: NSWindow!
  var counts: [String: Int] = [:]
  var last: [String: Any] = [:]
  var menuAt: [CGFloat]? = nil
  var menus = 0
  var picked: [String] = []

  func applicationDidFinishLaunching(_ notification: Notification) {
    window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 600), styleMask: [.titled, .resizable], backing: .buffered, defer: false)
    window.title = "pad"
    window.delegate = self
    window.acceptsMouseMovedEvents = true
    let pad = Pad(frame: window.contentView!.bounds)
    pad.autoresizingMask = [.width, .height]
    pad.app = self
    window.contentView = pad
    window.makeKeyAndOrderFront(nil)
    update()
  }

  func saw(_ kind: String, _ event: NSEvent) {
    counts[kind, default: 0] += 1
    let at = top(window.convertPoint(toScreen: event.locationInWindow))
    let pointer = top(NSEvent.mouseLocation)
    last = ["kind": kind, "event": at, "pointer": pointer, "clicks": event.clickCount]
    if kind != "move" {
      note(String(format: "%@ event=(%.1f,%.1f) pointer=(%.1f,%.1f) active=%d", kind, at[0], at[1], pointer[0], pointer[1], NSApp.isActive ? 1 : 0))
      last["\(kind)Event"] = at
      last["\(kind)Pointer"] = pointer
    }
    lastByKind[kind] = last
    update()
  }
  var lastByKind: [String: [String: Any]] = [:]

  func openMenu() {
    let menu = NSMenu(title: "pad")
    for title in ["One", "Two", "Three"] {
      let item = NSMenuItem(title: title, action: #selector(pick(_:)), keyEquivalent: "")
      item.target = self
      menu.addItem(item)
    }
    let at = NSEvent.mouseLocation
    menuAt = top(at)
    menus += 1
    note(String(format: "menu at (%.1f,%.1f)", menuAt![0], menuAt![1]))
    update()
    menu.popUp(positioning: nil, at: at, in: nil)
    note("menu closed")
    update()
  }

  @objc func pick(_ item: NSMenuItem) {
    picked.append(item.title)
    note("picked \(item.title)")
    update()
  }

  func windowDidMove(_ notification: Notification) { update() }
  func windowDidResize(_ notification: Notification) { update() }
  func applicationDidBecomeActive(_ notification: Notification) { update() }
  func applicationDidResignActive(_ notification: Notification) { update() }

  func update() {
    guard let path = env["PAD_STATE"], window != nil else { return }
    let f = window.frame
    let content = window.contentLayoutRect
    let state: [String: Any] = [
      "frame": [f.minX, NSScreen.screens[0].frame.height - f.maxY, f.width, f.height],
      "content": [f.minX + content.minX, NSScreen.screens[0].frame.height - (f.minY + content.maxY), content.width, content.height],
      "counts": counts,
      "last": lastByKind,
      "menuAt": menuAt as Any,
      "menus": menus,
      "picked": picked,
      "active": NSApp.isActive,
    ]
    if let data = try? JSONSerialization.data(withJSONObject: state) {
      try? data.write(to: URL(fileURLWithPath: path), options: .atomic)
    }
  }
}

let app = NSApplication.shared
let delegate = App()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
