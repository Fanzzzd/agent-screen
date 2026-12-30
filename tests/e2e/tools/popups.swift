// An app that draws its own pop-ups, as a chat app's profile card and its
// "more" menu (#348): borderless windows of its own over the main window,
// which it shows only while it is the front app. It never activates
// itself.
//
// The main window has an "avatar". A press on it orders in the card, one
// panel the app keeps and reuses, beside it. The card has a "more" button,
// which opens a menu of three items in a window of its own. A press on
// anything else in the main window says `got=main`.
//
// The main window also has a "search" box, as a chat app's. A press on it
// takes the keys and orders in a results pop-up under it, which closes as
// the card does. Typed keys edit the query, and the results list it.
// Return chooses the first result (`got=result-<query>`), Escape closes
// the results.
//
//   POPUPS_CLOSE        when the card and the menu close by themselves:
//                       resign-active (default) once the app is not the
//                       front app, also when one opens while it is not;
//                       resign-key when the pop-up stops being key; never.
//   POPUPS_MENU_LEVEL   the menu's window level: 101 (default), 3 or 0.
//   POPUPS_CARD_LEVEL   the card's window level, 0 by default.
//   POPUPS_ANCHOR       where the menu opens: button (default), under
//                       "more"; cursor, at the real pointer.
//   POPUPS_LOG          a file that gets each open, close with its reason,
//                       press with its point, and main or key window change.
//   POPUPS_STATE        a file that gets the frames as JSON, relative to
//                       the main window's top-left corner, and the menu's
//                       in global points.
//
// SIGUSR1 closes the card and the menu (`closed=signal`), as when something
// other than the agent closes them. SIGUSR2 moves the card up by a row.
//
// The title says "popups card=0|1 menu=0|1 results=0|1 query=<query>
// got=<item or main> closed=<why>".
// It does not say whether the app is in front: a real click compares the
// element under it before and after the window comes forward, and for this
// window that element is the window, with its title.

import AppKit

let env = ProcessInfo.processInfo.environment
let closePolicy = env["POPUPS_CLOSE"] ?? "resign-active"
let menuLevel = Int(env["POPUPS_MENU_LEVEL"] ?? "101") ?? 101
let cardLevel = Int(env["POPUPS_CARD_LEVEL"] ?? "0") ?? 0
let anchor = env["POPUPS_ANCHOR"] ?? "button"

// Flipped content coordinates, from the content's top-left corner.
let avatarRect = NSRect(x: 20, y: 20, width: 80, height: 80)
let cardRect = NSRect(x: 120, y: 20, width: 240, height: 180)
// In the card, from its top-left corner.
let moreRect = NSRect(x: 170, y: 10, width: 60, height: 30)
let itemHeight: CGFloat = 30
let menuSize = NSSize(width: 180, height: 3 * itemHeight)
let searchRect = NSRect(x: 20, y: 230, width: 300, height: 30)
let resultsRect = NSRect(x: 20, y: 262, width: 300, height: 96)

func note(_ line: String) {
  guard let path = env["POPUPS_LOG"] else { return }
  let text = String(format: "%.3f ", Date().timeIntervalSince1970) + line + "\n"
  if let handle = FileHandle(forWritingAtPath: path) {
    handle.seekToEndOfFile(); handle.write(text.data(using: .utf8)!); handle.closeFile()
  } else {
    FileManager.default.createFile(atPath: path, contents: text.data(using: .utf8))
  }
}

func frontmost() -> Bool {
  NSWorkspace.shared.frontmostApplication?.processIdentifier == getpid()
}

final class Pressed: NSView {
  var onPress: (NSPoint) -> Void = { _ in }
  var onContext: (() -> Void)?
  var onRelease: (() -> Void)?
  var onKey: (NSEvent) -> Void = { _ in }
  var paint: (NSRect) -> Void = { _ in }
  override var isFlipped: Bool { true }
  override var acceptsFirstResponder: Bool { true }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func draw(_ dirty: NSRect) { paint(bounds) }
  override func mouseDown(with event: NSEvent) {
    onPress(convert(event.locationInWindow, from: nil))
  }
  override func mouseUp(with event: NSEvent) { onRelease?() }
  override func rightMouseDown(with event: NSEvent) {
    note("right down front=\(frontmost() ? 1 : 0)")
    if frontmost() && avatarRect.contains(convert(event.locationInWindow, from: nil)) {
      note("open context on down")
      onContext?()
    }
  }
  override func rightMouseUp(with event: NSEvent) {
    note("right up front=\(frontmost() ? 1 : 0)")
    if frontmost() && !avatarRect.contains(convert(event.locationInWindow, from: nil)) {
      note("open context on up")
      onContext?()
    }
  }
  override func keyDown(with event: NSEvent) { onKey(event) }
}

/// A borderless pop-up that can be key and main, as an app's own card is.
final class Popup: NSPanel {
  override var canBecomeKey: Bool { true }
  override var canBecomeMain: Bool { true }
}

func label(_ text: String, at point: NSPoint, bold: Bool = false) {
  let font = bold ? NSFont.boldSystemFont(ofSize: 14) : NSFont.systemFont(ofSize: 14)
  text.draw(at: point, withAttributes: [.font: font, .foregroundColor: NSColor.black])
}

final class App: NSObject, NSApplicationDelegate {
  var window: NSWindow!
  var card: Popup!
  var menu: Popup?
  var cardOpen = false
  var results: Popup?
  var resultsFace: Pressed?
  var query = ""
  var got = "none"
  var why = "none"
  var signals: [DispatchSourceSignal] = []

  func applicationDidFinishLaunching(_ notification: Notification) {
    window = NSWindow(
      contentRect: NSRect(x: 200, y: 200, width: 520, height: 400),
      styleMask: [.titled, .closable], backing: .buffered, defer: false)
    let content = Pressed(frame: window.contentView!.bounds)
    content.paint = { bounds in
      NSColor.white.setFill(); bounds.fill()
      NSColor.systemBlue.setFill(); NSBezierPath(ovalIn: avatarRect).fill()
      label("avatar", at: NSPoint(x: avatarRect.minX + 16, y: avatarRect.maxY + 6))
      label("main", at: NSPoint(x: 20, y: bounds.height - 40))
      NSColor(white: 0.93, alpha: 1).setFill(); searchRect.fill()
      label("search " + self.query, at: NSPoint(x: searchRect.minX + 8, y: searchRect.minY + 6))
    }
    content.onKey = { [weak self] event in self?.typed(event) }
    content.onContext = { [weak self] in self?.openMenu(context: true) }
    content.onPress = { [weak self] at in
      guard let self else { return }
      if searchRect.contains(at) {
        note("press search x=\(Int(at.x)) y=\(Int(at.y))")
        self.window.makeFirstResponder(self.window.contentView)
        self.openResults()
      } else if avatarRect.contains(at) {
        note("press avatar x=\(Int(at.x)) y=\(Int(at.y))")
        self.openCard()
      } else {
        note("press main x=\(Int(at.x)) y=\(Int(at.y))")
        self.got = "main"
        self.closeAll(why: "outside")
      }
    }
    window.contentView = content

    // One card for the app's life, ordered in and out.
    card = Popup(
      contentRect: NSRect(origin: .zero, size: cardRect.size),
      styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    card.level = NSWindow.Level(rawValue: cardLevel)
    card.hasShadow = true
    card.hidesOnDeactivate = false
    card.isReleasedWhenClosed = false
    let face = Pressed(frame: NSRect(origin: .zero, size: cardRect.size))
    face.paint = { bounds in
      NSColor(calibratedRed: 1, green: 0.95, blue: 0.8, alpha: 1).setFill(); bounds.fill()
      label("card", at: NSPoint(x: 12, y: 14), bold: true)
      NSColor(white: 0.8, alpha: 1).setFill(); moreRect.fill()
      label("more", at: NSPoint(x: moreRect.minX + 10, y: moreRect.minY + 6))
    }
    face.onPress = { [weak self] at in
      guard let self else { return }
      if moreRect.contains(at) {
        note("press more x=\(Int(at.x)) y=\(Int(at.y))")
        self.openMenu()
      } else {
        note("press card x=\(Int(at.x)) y=\(Int(at.y))")
        self.got = "card"
        self.update()
      }
    }
    card.contentView = face

    let center = NotificationCenter.default
    center.addObserver(forName: NSApplication.didResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
      note("inactive")
      self?.lostFront()
    }
    center.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
      note("active")
      self?.update()
    }
    NSWorkspace.shared.notificationCenter.addObserver(
      forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
    ) { [weak self] _ in
      if !frontmost() { self?.lostFront() } else { self?.update() }
    }
    center.addObserver(forName: NSWindow.didBecomeMainNotification, object: nil, queue: .main) { [weak self] n in
      guard let self, let w = n.object as? NSWindow else { return }
      note("main window=\(w.windowNumber) \(self.name(w))")
    }
    center.addObserver(forName: NSWindow.didBecomeKeyNotification, object: nil, queue: .main) { [weak self] n in
      guard let self, let w = n.object as? NSWindow else { return }
      note("key window=\(w.windowNumber) \(self.name(w))")
    }
    center.addObserver(forName: NSWindow.didResignKeyNotification, object: nil, queue: .main) { [weak self] n in
      guard let self, closePolicy == "resign-key", let w = n.object as? NSWindow, w !== self.window else { return }
      // The menu takes key from the card: only the front pop-up counts.
      if w === self.card && self.menu != nil { return }
      self.closeAll(why: "resign-key")
    }
    center.addObserver(forName: NSWindow.didMoveNotification, object: window, queue: .main) { [weak self] _ in
      self?.update()
    }

    for number in [SIGUSR1, SIGUSR2] {
      signal(number, SIG_IGN)
      let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
      source.setEventHandler { [weak self] in
        if number == SIGUSR1 { self?.closeAll(why: "signal") } else { self?.moveCard() }
      }
      source.resume()
      signals.append(source)
    }

    update()
    window.orderFront(nil)
  }

  func name(_ w: NSWindow) -> String {
    if w === window { return "main" }
    if w === card { return "card" }
    if w === menu { return "menu" }
    return "other"
  }

  /// A flipped rectangle of the main window's content, as a screen frame.
  func screenFrame(_ r: NSRect) -> NSRect {
    let content = window.contentRect(forFrameRect: window.frame)
    return NSRect(x: content.minX + r.minX, y: content.maxY - r.maxY, width: r.width, height: r.height)
  }

  func lostFront() {
    if closePolicy == "resign-active" { closeAll(why: "resign-active") } else { update() }
  }

  /// A pop-up opened while the app is not in front goes at once.
  func checkFront() {
    guard closePolicy == "resign-active" else { return }
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) { [weak self] in
      if !frontmost() { self?.closeAll(why: "resign-active") }
    }
  }

  func moveCard() {
    card.setFrameOrigin(NSPoint(x: card.frame.minX, y: card.frame.minY + 30))
    note("move card why=signal")
  }

  func openCard() {
    card.setFrame(screenFrame(cardRect), display: true)
    if closePolicy == "resign-key" { card.makeKeyAndOrderFront(nil) } else { card.orderFront(nil) }
    // A child of the main window, as an app's own card is: it stays over
    // the window when a click brings that forward.
    if card.parent == nil { window.addChildWindow(card, ordered: .above) }
    cardOpen = true
    note("open card window=\(card.windowNumber) front=\(frontmost() ? 1 : 0)")
    update()
    checkFront()
  }

  func openResults() {
    if results == nil {
      let panel = Popup(
        contentRect: screenFrame(resultsRect), styleMask: [.borderless, .nonactivatingPanel],
        backing: .buffered, defer: false)
      panel.hasShadow = true
      panel.hidesOnDeactivate = false
      panel.isReleasedWhenClosed = false
      let face = Pressed(frame: NSRect(origin: .zero, size: resultsRect.size))
      face.paint = { [weak self] bounds in
        NSColor(calibratedRed: 0.9, green: 1, blue: 0.9, alpha: 1).setFill(); bounds.fill()
        let query = self?.query ?? ""
        label(query.isEmpty ? "type to search" : "result-" + query, at: NSPoint(x: 12, y: 8), bold: true)
      }
      panel.contentView = face
      results = panel
      resultsFace = face
    }
    guard let panel = results else { return }
    panel.setFrame(screenFrame(resultsRect), display: true)
    panel.orderFront(nil)
    if panel.parent == nil { window.addChildWindow(panel, ordered: .above) }
    note("open results window=\(panel.windowNumber) front=\(frontmost() ? 1 : 0)")
    update()
    checkFront()
  }

  /// A key for the search box: it edits the query while the results are
  /// open, Return chooses the first result and Escape closes them.
  func typed(_ event: NSEvent) {
    note("key code=\(event.keyCode) chars=\(event.characters ?? "") front=\(frontmost() ? 1 : 0)")
    guard results?.isVisible == true else { return }
    if !event.modifierFlags.intersection([.command, .control, .option]).isEmpty { return }
    switch event.keyCode {
    case 36, 76:
      got = query.isEmpty ? "none" : "result-" + query
      closeResults(why: "chosen")
    case 53:
      closeResults(why: "escape")
    case 51:
      if !query.isEmpty { query.removeLast() }
    default:
      query += event.characters ?? ""
    }
    resultsFace?.needsDisplay = true
    window.contentView?.needsDisplay = true
    update()
  }

  func closeResults(why: String) {
    guard let panel = results, panel.isVisible else { return }
    self.why = why
    note("close results why=\(why)")
    window.removeChildWindow(panel)
    panel.orderOut(nil)
    update()
  }

  func openMenu(context: Bool = false) {
    closeMenu(why: "reopen")
    var frame: NSRect
    if context {
      // Cover the press point, including when the menu opens before up.
      let at = NSEvent.mouseLocation
      frame = NSRect(x: at.x - 10, y: at.y - menuSize.height + 10,
                     width: menuSize.width, height: menuSize.height)
    } else if anchor == "cursor" {
      let at = NSEvent.mouseLocation
      frame = NSRect(x: at.x, y: at.y - menuSize.height, width: menuSize.width, height: menuSize.height)
    } else {
      // Under "more": over the card's right part and the main window.
      frame = screenFrame(NSRect(
        x: cardRect.minX + moreRect.minX, y: cardRect.minY + moreRect.maxY,
        width: menuSize.width, height: menuSize.height))
    }
    let panel = Popup(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
    panel.level = context ? .popUpMenu : NSWindow.Level(rawValue: menuLevel)
    panel.hasShadow = true
    panel.hidesOnDeactivate = false
    panel.isReleasedWhenClosed = false
    let items = Pressed(frame: NSRect(origin: .zero, size: menuSize))
    items.paint = { bounds in
      NSColor(calibratedRed: 0.85, green: 0.92, blue: 1, alpha: 1).setFill(); bounds.fill()
      for i in 1...3 {
        label("item\(i)", at: NSPoint(x: 12, y: CGFloat(i - 1) * itemHeight + 6), bold: true)
      }
    }
    items.onPress = { [weak self] at in
      guard let self else { return }
      let item = min(3, Int(at.y / itemHeight) + 1)
      note("press item \(item) x=\(Int(at.x)) y=\(Int(at.y))")
      self.got = "item\(item)"
      if !context { self.closeMenu(why: "item") }
    }
    if context { items.onRelease = { [weak self] in self?.closeMenu(why: "item") } }
    panel.contentView = items
    if closePolicy == "resign-key" { panel.makeKeyAndOrderFront(nil) } else { panel.orderFront(nil) }
    menu = panel
    note("open menu window=\(panel.windowNumber) level=\(panel.level.rawValue) anchor=\(anchor) front=\(frontmost() ? 1 : 0)")
    update()
    checkFront()
  }

  func closeMenu(why: String) {
    guard let panel = menu else { return }
    menu = nil
    self.why = why
    note("close menu why=\(why)")
    panel.orderOut(nil)
    update()
  }

  func closeAll(why: String) {
    closeMenu(why: why)
    closeResults(why: why)
    if cardOpen {
      cardOpen = false
      self.why = why
      note("close card why=\(why)")
      window.removeChildWindow(card)
      card.orderOut(nil)
    }
    update()
  }

  func update() {
    window.title =
      "popups card=\(cardOpen ? 1 : 0) menu=\(menu == nil ? 0 : 1) results=\(results?.isVisible == true ? 1 : 0) query=\(query) got=\(got) closed=\(why)"
    guard let path = env["POPUPS_STATE"] else { return }
    let main = window.frame
    let top = main.maxY
    // From the main window's top-left corner, y down.
    func relative(_ f: NSRect) -> [Int] {
      [Int(f.minX - main.minX), Int(top - f.maxY), Int(f.width), Int(f.height)]
    }
    let primary = NSScreen.screens.first?.frame.height ?? 0
    var state: [String: Any] = [
      "avatar": relative(screenFrame(avatarRect)),
      "card": relative(screenFrame(cardRect)),
      "more": relative(screenFrame(NSRect(
        x: cardRect.minX + moreRect.minX, y: cardRect.minY + moreRect.minY,
        width: moreRect.width, height: moreRect.height))),
      "cardOpen": cardOpen,
      "cardWindow": card.windowNumber,
      "menuOpen": menu != nil,
      "search": relative(screenFrame(searchRect)),
      "resultsOpen": results?.isVisible == true,
      "query": query,
    ]
    if let results, results.isVisible { state["resultsWindow"] = results.windowNumber }
    if let menu {
      let f = menu.frame
      state["menu"] = relative(f)
      state["menuWindow"] = menu.windowNumber
      // Global points, top-left origin, as WindowServer lists it.
      state["menuGlobal"] = [Int(f.minX), Int(primary - f.maxY), Int(f.width), Int(f.height)]
    }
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
