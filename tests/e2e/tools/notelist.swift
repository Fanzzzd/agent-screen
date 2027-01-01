// A table whose rows can be reordered, and a second window of the same app
// that takes a dropped row, for listdrag. The table window's title says the
// rows from top to bottom (order), the selected one (sel), how many times
// Undo ran (undo) and what the second window got (box). SIGUSR1 reverses
// the rows and leaves the title as it was. NOTELIST_DISPLAY
// names the Agent Display to open on. Agent Screen centers a new window, so
// both windows take their places again 1 and 2 s after they show.
import AppKit

let rowHeight: CGFloat = 40

final class Box: NSView {
  var got: ((String) -> Void)?
  override init(frame: NSRect) {
    super.init(frame: frame)
    registerForDraggedTypes([.string])
  }
  required init?(coder: NSCoder) { fatalError() }
  override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { .move }
  override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
    got?(sender.draggingPasteboard.string(forType: .string) ?? "?")
    return true
  }
  override func draw(_ dirtyRect: NSRect) {
    NSColor.systemTeal.setFill()
    bounds.fill()
  }
}

final class Delegate: NSObject, NSApplicationDelegate, NSTableViewDataSource, NSTableViewDelegate {
  var rows = ["A", "B", "C", "D"], before: [String]?, undone = 0, box = "-"
  var window: NSWindow!, second: NSWindow!
  let table = NSTableView()
  let reversed = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .main)
  // App Nap would delay the timers of an app in the back.
  let awake = ProcessInfo.processInfo.beginActivity(
    options: [.userInitiated, .latencyCritical], reason: "listdrag fixture")

  func applicationDidFinishLaunching(_ note: Notification) {
    // Never fall back to the user's screen.
    guard let id = UInt32(ProcessInfo.processInfo.environment["NOTELIST_DISPLAY"] ?? ""),
          CGDisplayVendorNumber(id) == 0x5353,
          let screen = NSScreen.screens.first(where: {
            ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == id
          }) else { exit(2) }
    let edit = NSMenu(title: "Edit"), bar = NSMenu()
    edit.addItem(withTitle: "Undo", action: #selector(undoMove), keyEquivalent: "z").target = self
    for menu in [NSMenu(), edit] {
      let item = NSMenuItem()
      item.submenu = menu
      bar.addItem(item)
    }
    NSApp.mainMenu = bar

    let frame = NSRect(x: 0, y: 0, width: 320, height: rowHeight * 5)
    table.addTableColumn(NSTableColumn(identifier: .init("name")))
    table.headerView = nil
    table.style = .plain
    table.rowHeight = rowHeight
    table.intercellSpacing = .zero
    table.dataSource = self
    table.delegate = self
    table.registerForDraggedTypes([.string])
    let scroll = NSScrollView(frame: frame)
    scroll.documentView = table
    window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.contentView = scroll
    second = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
    second.title = "Box"
    let view = Box(frame: frame)
    view.got = { [self] in box = $0; show() }
    second.contentView = view
    show()
    signal(SIGUSR1, SIG_IGN)
    reversed.setEventHandler { [self] in
      rows.reverse()
      table.reloadData()
    }
    reversed.resume()
    let place = { [self] in
      let y = screen.frame.maxY - 420
      window.setFrameOrigin(NSPoint(x: screen.frame.minX + 100, y: y))
      second.setFrameOrigin(NSPoint(x: screen.frame.minX + 600, y: y))
    }
    place()
    second.orderFront(nil)
    window.orderFront(nil)
    for delay in [1.0, 2.0] {
      DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: place)
    }
    DispatchQueue.main.asyncAfter(deadline: .now() + 90) { exit(0) }
  }

  func show() {
    let row = table.selectedRow
    let selected = rows.indices.contains(row) ? rows[row] : "-"
    window.title = "NoteList order=\(rows.joined()) sel=\(selected) undo=\(undone) box=\(box)"
  }

  @objc func undoMove() {
    undone += 1
    if let before { rows = before }
    before = nil
    table.reloadData()
    show()
  }

  func numberOfRows(in tableView: NSTableView) -> Int { rows.count }
  func tableView(_ tableView: NSTableView, objectValueFor column: NSTableColumn?, row: Int) -> Any? {
    rows[row]
  }
  func tableViewSelectionDidChange(_ notification: Notification) { show() }
  func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
    rows[row] as NSString
  }
  func tableView(_ tableView: NSTableView, validateDrop info: NSDraggingInfo, proposedRow row: Int,
                 proposedDropOperation operation: NSTableView.DropOperation) -> NSDragOperation {
    operation == .above ? .move : []
  }
  func tableView(_ tableView: NSTableView, acceptDrop info: NSDraggingInfo, row: Int,
                 dropOperation: NSTableView.DropOperation) -> Bool {
    guard let name = info.draggingPasteboard.string(forType: .string),
          let from = rows.firstIndex(of: name) else { return false }
    before = rows
    rows.remove(at: from)
    rows.insert(name, at: row > from ? row - 1 : row)
    tableView.reloadData()
    show()
    return true
  }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
