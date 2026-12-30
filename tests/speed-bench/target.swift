// The window every engine is timed on. It writes one JSON line per event it
// receives and per change it draws, stamped with the wall clock, to
// ~/speed/events.jsonl. An engine's own claim about what it did is never used.
//
// The strip along the bottom paints the state as six 100-point cells, so a
// returned picture can be checked for being current:
//
//   cell  0        1        2       3         4            5
//         instant  late     slow    text len  scroll row   marker (magenta)
//
// A cell's gray level is 40 + 30 * (value % 8).
//
//   INSTANT  counts at once
//   LATE     writes a caption at once and counts 400 ms later (issue #16)
//   SLOW     counts 150 ms later, as a page or a list that loads
//   INERT    changes nothing
import AppKit

let log = FileHandle(forWritingAtPath: NSHomeDirectory() + "/speed/events.jsonl")!
func note(_ what: String, _ value: Any = 0) {
  let line: [String: Any] = ["t": Date().timeIntervalSince1970, "e": what, "v": value]
  let data = try! JSONSerialization.data(withJSONObject: line)
  log.write(data + Data([10]))
}

final class Board: NSView {
  var counts = [0, 0, 0]
  var caption = ""
  var textLength = 0
  var row = 0
  let names = ["INSTANT", "LATE", "SLOW", "INERT"]

  override var isFlipped: Bool { true }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  func button(_ i: Int) -> NSRect { NSRect(x: 40 + CGFloat(i) * 200, y: 30, width: 160, height: 60) }

  override func draw(_ dirty: NSRect) {
    NSColor.white.setFill()
    bounds.fill()
    for i in 0..<4 {
      NSColor(white: 0.85, alpha: 1).setFill()
      button(i).fill()
      names[i].draw(at: NSPoint(x: button(i).minX + 40, y: 50))
    }
    caption.draw(at: NSPoint(x: 240, y: 100))
    let cells = counts + [textLength, row]
    for (i, value) in cells.enumerated() {
      NSColor(deviceWhite: CGFloat(40 + 30 * (value % 8)) / 255, alpha: 1).setFill()
      NSRect(x: CGFloat(i) * 100, y: bounds.height - 60, width: 100, height: 60).fill()
    }
    NSColor(deviceRed: 1, green: 0, blue: 1, alpha: 1).setFill()
    NSRect(x: 500, y: bounds.height - 60, width: 100, height: 60).fill()
  }

  func count(_ i: Int) {
    counts[i] += 1
    needsDisplay = true
    displayIfNeeded()
    note("count\(i)", counts[i])
  }

  override func mouseDown(with event: NSEvent) {
    let p = convert(event.locationInWindow, from: nil)
    guard let i = (0..<4).first(where: { button($0).contains(p) }) else {
      return note("miss", [p.x, p.y])
    }
    note("down", i)
    switch i {
    case 0: count(0)
    case 1:
      caption = "saving \(counts[1] + 1)"
      needsDisplay = true
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { self.count(1) }
    case 2: DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { self.count(2) }
    default: break
    }
  }
}

final class Rows: NSView {
  override var isFlipped: Bool { true }
  override func draw(_ dirty: NSRect) {
    for i in Int(dirty.minY / 20)...Int(dirty.maxY / 20) {
      "Row \(i)".draw(at: NSPoint(x: 8, y: CGFloat(i) * 20))
    }
  }
}

final class App: NSObject, NSApplicationDelegate, NSTextFieldDelegate {
  var window: NSWindow!
  let board = Board(frame: NSRect(x: 0, y: 0, width: 840, height: 560))
  let field = NSTextField(frame: NSRect(x: 40, y: 140, width: 360, height: 28))
  let scroll = NSScrollView(frame: NSRect(x: 440, y: 140, width: 360, height: 300))

  func applicationDidFinishLaunching(_: Notification) {
    window = NSWindow(
      contentRect: NSRect(x: 100, y: 120, width: 840, height: 560),
      styleMask: [.titled, .closable], backing: .buffered, defer: false)
    window.title = "SpeedTarget"
    window.contentView = board
    field.delegate = self
    board.addSubview(field)
    scroll.hasVerticalScroller = true
    scroll.documentView = Rows(frame: NSRect(x: 0, y: 0, width: 340, height: 20000))
    scroll.contentView.postsBoundsChangedNotifications = true
    NotificationCenter.default.addObserver(
      self, selector: #selector(scrolled), name: NSView.boundsDidChangeNotification,
      object: scroll.contentView)
    board.addSubview(scroll)
    window.makeKeyAndOrderFront(nil)
    NSApp.activate(ignoringOtherApps: true)
    note("ready", NSStringFromRect(window.frame))
  }

  func controlTextDidChange(_: Notification) {
    board.textLength = field.stringValue.count
    board.needsDisplay = true
    note("text", field.stringValue)
  }

  @objc func scrolled() {
    board.row = Int(scroll.contentView.bounds.minY / 20)
    board.needsDisplay = true
    note("scroll", Double(scroll.contentView.bounds.minY))
  }
}

let app = NSApplication.shared
let delegate = App()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
