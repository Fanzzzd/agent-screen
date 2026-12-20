// A chat list that switches its selection the way WeCom's sidebar does
// (ADR 0029): a row highlights on mouseDown, and on mouseUp the selection
// moves to it only if +[NSEvent mouseLocation], the pointer itself, is
// inside the row. The event's own location doesn't count. A click Agent
// Screen sends while the real pointer is elsewhere flashes the row and
// leaves the selection where it was.
//
// The title says "chatlist selected=<row>". CHATLIST_STATE names a JSON
// file the app rewrites on each change:
//
//   selected   the selected row's name
//   rows       each row's frame [x, y, width, height] in points from the
//              window's top-left corner
//   downs      each press's row, post time and AppKit click count
//   ups        each mouse up: the row, whether the event's location and the
//              pointer itself were inside it, and the pointer in global
//              top-left points, and milliseconds from post to pointer read
import AppKit

let rowHeight: CGFloat = 52
let names = ["alice", "bob", "carol", "dave"]
let statePath = ProcessInfo.processInfo.environment["CHATLIST_STATE"]

/// The pointer itself, in global top-left points.
func pointerTopLeft(_ p: NSPoint) -> [Double] {
  let primary = NSScreen.screens.first?.frame.height ?? 0
  return [Double(p.x), Double(primary - p.y)]
}

final class Row: NSView {
  let name: String
  weak var list: List?
  var pressed = false { didSet { needsDisplay = true } }
  let avatar = NSRect(x: 10, y: 10, width: 32, height: 32)
  var pressedAvatar = false
  var dragPoint: NSPoint?

  init(_ name: String) {
    self.name = name
    super.init(frame: .zero)
  }
  required init?(coder: NSCoder) { fatalError() }

  override var isFlipped: Bool { true }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func draw(_ dirty: NSRect) {
    let on = list?.selected == name
    (pressed ? NSColor(white: 0.65, alpha: 1) : on ? NSColor.systemBlue : NSColor(white: 0.92, alpha: 1)).setFill()
    bounds.insetBy(dx: 4, dy: 3).fill()
    NSColor.systemOrange.setFill()
    NSBezierPath(ovalIn: avatar).fill()
    name.draw(at: NSPoint(x: 54, y: 16), withAttributes: [.font: NSFont.boldSystemFont(ofSize: 15)])
    if list?.profile == name {
      "Profile: \(name)".draw(at: NSPoint(x: 152, y: 16))
    }
    if let point = dragPoint {
      NSColor.systemGreen.setFill()
      NSRect(x: point.x - 2, y: 3, width: 4, height: 46).fill()
    }
  }

  /// Whether the pointer itself is inside, as WeCom's mouseUp: reads it.
  func pointerInside(_ point: NSPoint) -> Bool {
    guard let window else { return false }
    let at = convert(window.convertPoint(fromScreen: point), from: nil)
    return bounds.contains(at)
  }

  override func mouseDown(with event: NSEvent) {
    pressedAvatar = avatar.contains(convert(event.locationInWindow, from: nil))
    dragPoint = nil
    pressed = true
    list?.downs.append(["row": name, "clickCount": event.clickCount, "postNs": UInt64((event.timestamp * 1e9).rounded())])
    list?.save()
  }

  override func mouseDragged(with event: NSEvent) {
    dragPoint = convert(event.locationInWindow, from: nil)
    needsDisplay = true
  }

  override func mouseUp(with event: NSEvent) {
    let pointer = NSEvent.mouseLocation
    let delay = (ProcessInfo.processInfo.systemUptime - event.timestamp) * 1000
    pressed = false
    let eventInside = bounds.contains(convert(event.locationInWindow, from: nil))
    let real = pointerInside(pointer)
    list?.ups.append([
      "row": name, "eventInside": eventInside, "pointerInside": real, "pointer": pointerTopLeft(pointer),
      "drag": dragPoint.map { [$0.x, $0.y] } ?? [],
      "release": [event.locationInWindow.x, event.locationInWindow.y],
      "postNs": UInt64((event.timestamp * 1e9).rounded()), "delayMs": delay,
    ])
    if dragPoint != nil {
      list?.save()
    } else if pressedAvatar {
      if let window, avatar.contains(convert(window.convertPoint(fromScreen: pointer), from: nil)) {
        list?.profile = name
        list?.rows.forEach { $0.needsDisplay = true }
      }
      list?.save()
    } else if real {
      list?.select(name)
    } else {
      list?.save()
    }
  }
}

final class List: NSView {
  var rows: [Row] = []
  var selected = names[0]
  var profile: String?
  var downs: [[String: Any]] = []
  var ups: [[String: Any]] = []
  var closeRequests = 0

  override var isFlipped: Bool { true }

  func select(_ name: String) {
    profile = nil
    selected = name
    rows.forEach { $0.needsDisplay = true }
    window?.title = "chatlist selected=\(name)"
    save()
  }

  func save() {
    guard let statePath, let window, let content = window.contentView else { return }
    var frames: [String: [Double]] = [:]
    for row in rows {
      // The window's top-left corner, title bar included.
      // The content view is the flipped list, so its y already grows
      // down; a bottom-up content view counts from its bottom edge.
      let inContent = row.convert(row.bounds, to: content)
      let titleBar = window.frame.height - content.frame.height
      let fromTop = content.isFlipped ? inContent.minY : content.frame.height - inContent.maxY
      let top = Double(fromTop + titleBar)
      frames[row.name] = [Double(inContent.minX), top, Double(inContent.width), Double(inContent.height)]
    }
    guard let button = window.standardWindowButton(.closeButton) else { return }
    let close = button.convert(button.bounds, to: nil)
    let state: [String: Any] = [
      "selected": selected, "profile": profile ?? "", "rows": frames, "downs": downs, "ups": ups,
      "close": [close.midX, window.frame.height - close.midY], "closeRequests": closeRequests,
    ]
    if let data = try? JSONSerialization.data(withJSONObject: state) {
      try? data.write(to: URL(fileURLWithPath: statePath), options: .atomic)
    }
  }
}

final class Delegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
  var window: NSWindow!
  let list = List()

  func applicationDidFinishLaunching(_ note: Notification) {
    // Charge one delay to each button event before AppKit dispatches it.
    // A run loop observer also stalls unrelated turns and can starve input.
    if let raw = ProcessInfo.processInfo.environment["CHATLIST_IDLE_CLICKS"],
       let idle = Int(raw), idle > 0 {
      NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp]) { [weak self] event in
        if (self?.list.ups.count ?? 0) >= idle { Thread.sleep(forTimeInterval: 0.040) }
        return event
      }
    }
    let height = rowHeight * CGFloat(names.count) + 20
    window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 320, height: height),
      styleMask: [.titled, .closable], backing: .buffered, defer: false)
    window.delegate = self
    window.title = "chatlist selected=\(list.selected)"
    list.frame = NSRect(x: 0, y: 0, width: 320, height: height)
    for (i, name) in names.enumerated() {
      let row = Row(name)
      row.list = list
      row.frame = NSRect(x: 10, y: 10 + rowHeight * CGFloat(i), width: 300, height: rowHeight)
      list.addSubview(row)
      list.rows.append(row)
    }
    window.contentView = list
    window.makeKeyAndOrderFront(nil)
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { self.list.save() }
    // The window may move; the frames are from its corner and stay true.
    NotificationCenter.default.addObserver(
      forName: NSWindow.didResizeNotification, object: window, queue: .main
    ) { _ in self.list.save() }
  }

  func windowShouldClose(_ sender: NSWindow) -> Bool {
    list.closeRequests += 1
    list.save()
    return false
  }

  func applicationShouldTerminateAfterLastWindowClosed(_ app: NSApplication) -> Bool { true }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
