// A main window with a sidebar of tabs that switch the page beside them
// when the mouse comes up on one, as WeCom's Messages, Calendar and Contacts
// do. Each tab takes a click the way one kind of AppKit code does:
//
//   event    a view that highlights on mouseDown and acts on mouseUp when
//            the event's own location is inside it.
//   pointer  WeCom 5.0.13's -[WEWTabButton mouseUp:]: it acts when
//            +[NSEvent mouseLocation], the pointer itself, is inside it.
//   table    WeCom 5.0.13's -[WEWSideBarTabTableView mouseDown:], for a tab
//            the user can drag to reorder: the cell's hitTest: hands a left
//            press to the table, which highlights the tab, runs
//            NSTableView's own tracking, and acts on the mouse up by the
//            event's location.
//   button   an NSButton.
//   hover    a view that acts on mouseUp only after a tracking area told
//            it the pointer came in.
//
// The title says "sidebar page=<tab>". SIDEBAR_STATE names a file the app
// rewrites on each change: the page, how often each tab acted, and each
// tab's frame from the window's top-left corner. SIDEBAR_LOG names a file
// every mouse event a tab saw is appended to, with what an app can read
// about it: where, the click count, the pressure, the window number, the
// pointer's own location, the buttons held, and whether the app is active.
import AppKit

let rowHeight: CGFloat = 56
let barWidth: CGFloat = 180
let tabs = ["event", "pointer", "table", "button", "hover"]

func note(_ line: String) {
  guard let path = ProcessInfo.processInfo.environment["SIDEBAR_LOG"] else { return }
  let text = String(format: "%.3f ", Date().timeIntervalSince1970) + line + "\n"
  if let handle = FileHandle(forWritingAtPath: path) {
    handle.seekToEndOfFile(); handle.write(text.data(using: .utf8)!); handle.closeFile()
  } else {
    FileManager.default.createFile(atPath: path, contents: text.data(using: .utf8))
  }
}

func name(_ type: NSEvent.EventType?) -> String {
  switch type {
  case .leftMouseDown: return "down"
  case .leftMouseUp: return "up"
  case .leftMouseDragged: return "drag"
  case .mouseMoved: return "move"
  case .mouseEntered: return "entered"
  case .mouseExited: return "exited"
  case .none: return "none"
  default: return "type\(type!.rawValue)"
  }
}

/// Where the pointer itself is, in `view`, as -[WEWTabButton mouseUp:]
/// reads it.
func pointer(in view: NSView) -> NSPoint {
  guard let window = view.window else { return NSPoint(x: -1, y: -1) }
  return view.convert(window.convertPoint(fromScreen: NSEvent.mouseLocation), from: nil)
}

/// One line for an event `tab` saw.
func record(_ tab: String, _ event: NSEvent, in view: NSView) {
  let at = view.convert(event.locationInWindow, from: nil)
  let real = pointer(in: view)
  let mouse = [.leftMouseDown, .leftMouseUp, .leftMouseDragged].contains(event.type)
  var line = "\(tab) \(name(event.type))"
  line += String(format: " window=(%.1f,%.1f) view=(%.1f,%.1f)", event.locationInWindow.x, event.locationInWindow.y, at.x, at.y)
  line += " inside=\(view.bounds.contains(at) ? 1 : 0)"
  if mouse {
    line += " clicks=\(event.clickCount)" + String(format: " pressure=%.2f", event.pressure)
    line += " number=\(event.eventNumber) subtype=\(event.subtype.rawValue)"
  }
  line += " wnum=\(event.windowNumber) own=\(view.window?.windowNumber ?? 0)"
  line += String(format: " flags=0x%x", event.modifierFlags.rawValue)
  line += String(format: " pointer=(%.1f,%.1f)", NSEvent.mouseLocation.x, NSEvent.mouseLocation.y)
  line += " pointerInside=\(view.bounds.contains(real) ? 1 : 0)"
  line += " buttons=\(NSEvent.pressedMouseButtons)"
  line += " hid=\(CGEventSource.buttonState(.hidSystemState, button: .left) ? 1 : 0)"
  line += " active=\(NSApp.isActive ? 1 : 0) key=\(view.window?.isKeyWindow == true ? 1 : 0)"
  line += " current=\(name(NSApp.currentEvent?.type))"
  note(line)
}

protocol Acts: AnyObject {
  func act(_ tab: String)
}

/// A tab's look: its name, darker while pressed, blue while it is the page.
class Tab: NSView {
  let tab: String
  weak var acts: Acts?
  var pressed = false { didSet { needsDisplay = true } }
  var on = false { didSet { needsDisplay = true } }

  init(_ tab: String) {
    self.tab = tab
    super.init(frame: .zero)
  }
  required init?(coder: NSCoder) { fatalError() }

  override var isFlipped: Bool { true }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func draw(_ dirty: NSRect) {
    (pressed ? NSColor(white: 0.6, alpha: 1) : on ? NSColor.systemBlue : NSColor(white: 0.9, alpha: 1)).setFill()
    bounds.insetBy(dx: 4, dy: 4).fill()
    tab.draw(at: NSPoint(x: 16, y: 18), withAttributes: [.font: NSFont.boldSystemFont(ofSize: 15)])
  }

  func fire() {
    note("\(tab) act")
    acts?.act(tab)
  }
}

/// Acts when the mouse comes up inside it, by the event's location.
final class EventTab: Tab {
  override func mouseDown(with event: NSEvent) {
    record(tab, event, in: self)
    pressed = bounds.contains(convert(event.locationInWindow, from: nil))
  }
  override func mouseDragged(with event: NSEvent) { record(tab, event, in: self) }
  override func mouseUp(with event: NSEvent) {
    record(tab, event, in: self)
    let was = pressed
    pressed = false
    if was && bounds.contains(convert(event.locationInWindow, from: nil)) { fire() }
  }
}

/// WeCom 5.0.13's WEWTabButton. mouseDown: highlights when the event is
/// inside and Control isn't held. mouseUp: takes the highlight off and acts
/// when the pointer itself, +[NSEvent mouseLocation], is inside: the
/// event's location is never read.
class PointerTab: Tab {
  override func mouseDown(with event: NSEvent) {
    record(tab, event, in: self)
    if !event.modifierFlags.contains(.control), bounds.contains(convert(event.locationInWindow, from: nil)) {
      pressed = true
    }
  }
  override func mouseDragged(with event: NSEvent) { record(tab, event, in: self) }
  override func mouseUp(with event: NSEvent) {
    record(tab, event, in: self)
    pressed = false
    if bounds.contains(pointer(in: self)) { fire() }
  }
  /// -[WEWTabButton wew_performClickWithEvent:], the table's way in.
  func performClick(with event: NSEvent) {
    if !isHidden { fire() }
  }
}

/// Acts on mouseUp only while a tracking area says the pointer is in.
final class HoverTab: Tab {
  var hovered = false
  var area: NSTrackingArea?
  override func updateTrackingAreas() {
    super.updateTrackingAreas()
    if let area { removeTrackingArea(area) }
    let new = NSTrackingArea(rect: bounds, options: [.mouseEnteredAndExited, .activeAlways], owner: self, userInfo: nil)
    addTrackingArea(new)
    area = new
  }
  override func mouseEntered(with event: NSEvent) { record(tab, event, in: self); hovered = true }
  override func mouseExited(with event: NSEvent) { record(tab, event, in: self); hovered = false }
  override func mouseDown(with event: NSEvent) {
    record(tab, event, in: self)
    pressed = true
  }
  override func mouseDragged(with event: NSEvent) { record(tab, event, in: self) }
  override func mouseUp(with event: NSEvent) {
    record(tab, event, in: self)
    pressed = false
    if hovered { fire() }
  }
}

/// An NSButton. Its mouseDown: runs AppKit's tracking, which takes the
/// mouse up itself.
final class ButtonTab: NSButton {
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func mouseDown(with event: NSEvent) {
    record("button", event, in: self)
    super.mouseDown(with: event)
    if let now = NSApp.currentEvent { record("button", now, in: self) }
  }
}

/// WeCom 5.0.13's WEWSideBarTabHostCellView: for a tab the user can drag,
/// hitTest: answers nil for a hit on the tab while the app's current event
/// is a left mouse event without Control, so the table takes the press.
final class HostCell: NSTableCellView {
  let button: PointerTab
  var passMouseToTable = true

  init(button: PointerTab) {
    self.button = button
    super.init(frame: .zero)
    addSubview(button)
  }
  required init?(coder: NSCoder) { fatalError() }

  override func layout() {
    super.layout()
    button.frame = bounds
  }
  override func hitTest(_ point: NSPoint) -> NSView? {
    let hit = super.hitTest(point)
    guard passMouseToTable, let hit, hit.isDescendant(of: button) else { return hit }
    guard let now = NSApp.currentEvent else { return hit }
    let left = [.leftMouseDown, .leftMouseDragged, .leftMouseUp].contains(now.type)
    return left && !now.modifierFlags.contains(.control) ? nil : hit
  }
}

/// WeCom 5.0.13's WEWSideBarTabTableView. mouseDown: highlights the tab
/// under the press, runs NSTableView's mouseDown:, and acts at once when
/// the app's current event is then the mouse up. mouseUp: acts too, for an
/// up NSTableView left in the queue. Both act by the up's own location,
/// unless a drag began.
final class TabTable: NSTableView {
  weak var pressedButton: PointerTab?
  var dragBegan = false
  var buttonAtRow: (Int) -> PointerTab? = { _ in nil }

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override var acceptsFirstResponder: Bool { false }

  override func mouseDown(with event: NSEvent) {
    let at = convert(event.locationInWindow, from: nil)
    guard let button = buttonAtRow(row(at: at)),
      button.bounds.contains(button.convert(event.locationInWindow, from: nil)),
      !event.modifierFlags.contains(.control)
    else {
      note("table down outside a tab")
      return
    }
    record("table", event, in: button)
    dragBegan = false
    pressedButton = button
    button.pressed = true
    super.mouseDown(with: event)
    let now = NSApp.currentEvent
    note("table tracking-ended current=\(name(now?.type)) dragBegan=\(dragBegan ? 1 : 0)")
    if let now, now.type == .leftMouseUp { finishPress(now) }
  }

  override func mouseUp(with event: NSEvent) {
    super.mouseUp(with: event)
    note("table mouseUp: called")
    finishPress(event)
  }

  func markDragBegan() {
    dragBegan = true
    pressedButton?.pressed = false
    pressedButton = nil
    note("table drag-began")
  }

  func finishPress(_ event: NSEvent) {
    guard let button = pressedButton else { return }
    pressedButton = nil
    button.pressed = false
    record("table", event, in: button)
    if dragBegan || button.window == nil { return }
    if button.bounds.contains(button.convert(event.locationInWindow, from: nil)) {
      button.performClick(with: event)
    }
  }
}

final class Bar: NSView {
  override var isFlipped: Bool { true }
}

final class App: NSObject, NSApplicationDelegate, NSWindowDelegate, NSTableViewDataSource, NSTableViewDelegate, Acts {
  var window: NSWindow!
  var views: [String: NSView] = [:]
  var marks: [String: Tab] = [:]
  var page = "none"
  var counts: [String: Int] = [:]
  var label: NSTextField!
  var table: TabTable!
  var tableTab: PointerTab!
  var cell: HostCell!

  func applicationDidFinishLaunching(_ notification: Notification) {
    let height = CGFloat(tabs.count) * rowHeight
    window = NSWindow(
      contentRect: NSRect(x: 200, y: 200, width: 640, height: height),
      styleMask: [.titled, .closable], backing: .buffered, defer: false)
    window.delegate = self
    let content = window.contentView!
    let bar = Bar(frame: NSRect(x: 0, y: 0, width: barWidth, height: height))
    content.addSubview(bar)
    label = NSTextField(labelWithString: "page: none")
    label.font = NSFont.systemFont(ofSize: 28)
    label.frame = NSRect(x: barWidth + 40, y: height / 2 - 20, width: 400, height: 40)
    content.addSubview(label)

    for (i, tab) in tabs.enumerated() {
      let frame = NSRect(x: 0, y: CGFloat(i) * rowHeight, width: barWidth, height: rowHeight)
      let view: NSView
      switch tab {
      case "event":
        let t = EventTab(tab); t.acts = self; marks[tab] = t; view = t
      case "pointer":
        let t = PointerTab(tab); t.acts = self; marks[tab] = t; view = t
      case "hover":
        let t = HoverTab(tab); t.acts = self; marks[tab] = t; view = t
      case "button":
        let b = ButtonTab(title: "button", target: self, action: #selector(pressedButton))
        b.bezelStyle = .regularSquare
        view = b
      default:
        tableTab = PointerTab(tab)
        tableTab.acts = self
        marks[tab] = tableTab
        cell = HostCell(button: tableTab)
        table = TabTable(frame: frame)
        table.headerView = nil
        table.rowHeight = rowHeight
        table.intercellSpacing = .zero
        table.selectionHighlightStyle = .none
        table.backgroundColor = .clear
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("tab"))
        column.width = barWidth
        table.addTableColumn(column)
        table.buttonAtRow = { [weak self] row in row == 0 ? self?.tableTab : nil }
        table.dataSource = self
        table.delegate = self
        // Tabs can be dragged to reorder, as WeCom's.
        table.registerForDraggedTypes([.string])
        table.setDraggingSourceOperationMask(.move, forLocal: true)
        view = table
      }
      view.frame = frame
      bar.addSubview(view)
      views[tab] = view
    }
    update()
    window.makeKeyAndOrderFront(nil)
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { self.update() }
  }

  @objc func pressedButton() {
    note("button act")
    act("button")
  }

  func act(_ tab: String) {
    page = tab
    counts[tab, default: 0] += 1
    for (name, mark) in marks { mark.on = name == tab }
    update()
  }

  func windowDidMove(_ notification: Notification) { update() }
  func applicationDidBecomeActive(_ notification: Notification) { note("app active"); update() }
  func applicationDidResignActive(_ notification: Notification) { note("app inactive"); update() }

  func numberOfRows(in tableView: NSTableView) -> Int { 1 }
  func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? { cell }
  func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat { rowHeight }
  func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool { false }
  func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
    let item = NSPasteboardItem()
    item.setString("table", forType: .string)
    return item
  }
  func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forRowIndexes rowIndexes: IndexSet) {
    table.markDragBegan()
  }
  func tableView(_ tableView: NSTableView, validateDrop info: NSDraggingInfo, proposedRow row: Int, proposedDropOperation dropOperation: NSTableView.DropOperation) -> NSDragOperation { .move }
  func tableView(_ tableView: NSTableView, acceptDrop info: NSDraggingInfo, row: Int, dropOperation: NSTableView.DropOperation) -> Bool { true }

  func update() {
    window.title = "sidebar page=\(page)"
    label.stringValue = "page: \(page)"
    guard let path = ProcessInfo.processInfo.environment["SIDEBAR_STATE"] else { return }
    var rows: [String: [CGFloat]] = [:]
    for (tab, view) in views {
      let r = view.convert(view.bounds, to: nil)
      rows[tab] = [r.minX, window.frame.height - r.maxY, r.width, r.height]
    }
    let state: [String: Any] = [
      "page": page,
      "counts": counts,
      "rows": rows,
      "size": [window.frame.width, window.frame.height],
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
