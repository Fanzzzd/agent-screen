// A window with one text view, for input tests. Each change to the text,
// marked text included, is written to $FIELD_OUT as "text\tmarked".
// FIELD_CONTROLS=1 adds a password field and a view that takes keys but
// holds no text, as a game does, under the text view, and appends
// "\tpassword\tkeys\tdown\tpin" to the line: the key view's characters,
// with Shift's press and release as "[S]" and "[s]", the keycodes it has
// down, comma-separated, and what the PIN field holds. The PIN field
// reports itself as a password field to accessibility but turns no secure
// input on, as a page's password field in a window that isn't key; text
// that ends in "→" moves the focus to it 60 ms later, as a form that
// advances on its own. There, Tab in the text view moves to the
// password field 60 ms later, as Chrome's renderer moves its focus after
// the key, and the file $FIELD_OUT.focus, once it exists, makes the
// password field take the keyboard by itself, as a page's autofocus.
import AppKit

/// Takes the keyboard on a click and keeps the characters of its keys,
/// Shift's changes, and which keys are down.
final class Keys: NSView {
  var typed = ""
  var down = Set<UInt16>()
  override var acceptsFirstResponder: Bool { true }
  override func isAccessibilityElement() -> Bool { true }
  override func accessibilityRole() -> NSAccessibility.Role? { .group }
  override func isAccessibilityFocused() -> Bool { window?.firstResponder === self }
  override func setAccessibilityFocused(_ focused: Bool) {
    if focused { window?.makeFirstResponder(self) }
  }
  override func mouseDown(with event: NSEvent) { window?.makeFirstResponder(self) }
  override func keyDown(with event: NSEvent) {
    typed += event.characters ?? ""
    down.insert(event.keyCode)
  }
  override func keyUp(with event: NSEvent) { down.remove(event.keyCode) }
  override func flagsChanged(with event: NSEvent) {
    guard event.keyCode == 56 || event.keyCode == 60 else { return }
    typed += event.modifierFlags.contains(.shift) ? "[S]" : "[s]"
  }
  override func draw(_ dirtyRect: NSRect) {
    NSColor.systemTeal.setFill()
    bounds.fill()
  }
}

/// A password field to accessibility only.
final class Pin: NSTextField {
  override func accessibilitySubrole() -> NSAccessibility.Subrole? { .secureTextField }
}

/// A window that, once pinned, keeps its frame whatever asks to move it,
/// as an app that refuses Accessibility's moves does.
final class PinnedWindow: NSWindow {
  var pinned = false
  override func setFrame(_ frameRect: NSRect, display flag: Bool) {
    if !pinned { super.setFrame(frameRect, display: flag) }
  }
  override func setFrameOrigin(_ point: NSPoint) {
    if !pinned { super.setFrameOrigin(point) }
  }
}

final class Delegate: NSObject, NSApplicationDelegate, NSTextViewDelegate {
  var window: NSWindow!
  var second: NSWindow?
  let text = NSTextView(frame: NSRect(x: 0, y: 0, width: 600, height: 300))
  let usr1 = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .main)
  let usr2 = DispatchSource.makeSignalSource(signal: SIGUSR2, queue: .main)
  let hup = DispatchSource.makeSignalSource(signal: SIGHUP, queue: .main)
  let controls = ProcessInfo.processInfo.environment["FIELD_CONTROLS"] == "1"
  let password = NSSecureTextField(frame: NSRect(x: 10, y: 56, width: 580, height: 24))
  let keys = Keys(frame: NSRect(x: 0, y: 20, width: 600, height: 28))
  let pin = Pin(frame: NSRect(x: 10, y: 0, width: 580, height: 18))

  /// Keeps App Nap from stretching the 60 ms moves: Field sits behind
  /// the user's front app, and a browser's focus change runs on no timer.
  var awake: NSObjectProtocol?

  func applicationDidFinishLaunching(_ note: Notification) {
    awake = ProcessInfo.processInfo.beginActivity(
      options: [.userInitiated, .latencyCritical], reason: "moves its focus on time for tests")
    window = PinnedWindow(contentRect: NSRect(x: 200, y: 200, width: 600, height: 300),
                          styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
    // FIELD_TITLE names the window, for a test that looks it up by title.
    window.title = ProcessInfo.processInfo.environment["FIELD_TITLE"] ?? "Field"
    if ProcessInfo.processInfo.environment["FIELD_AWAY"] == "minimize" {
      window.styleMask.insert(.miniaturizable)
    }
    // Tests name real Agent Displays. A missing or released stage must
    // never fall back to the user's primary display.
    let env = ProcessInfo.processInfo.environment
    func testScreen(_ key: String) -> NSScreen? {
      guard let value = env[key] else { return nil }
      guard let id = UInt32(value) else { exit(2) }
      // macOS drops a display from the list for a moment as others change.
      for _ in 0..<40 {
        if CGDisplayVendorNumber(id) == 0x5353,
           let screen = NSScreen.screens.first(where: {
             ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == id
           }) { return screen }
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
      }
      exit(2)
    }
    if let screen = testScreen("FIELD_DISPLAY") {
      window.setFrameOrigin(NSPoint(x: screen.frame.minX + 80, y: screen.frame.minY + 80))
    }
    _ = testScreen("FIELD_MOVE_DISPLAY")
    if let ms = Double(env["FIELD_LIFETIME_MS"] ?? "") {
      DispatchQueue.main.asyncAfter(deadline: .now() + min(ms, 120000) / 1000) { exit(0) }
    }
    // FIELD_MIN_SIZE="width,height" in points, for a test of an app that
    // holds to a minimum size.
    if let min = ProcessInfo.processInfo.environment["FIELD_MIN_SIZE"]?.split(separator: ","),
       min.count == 2, let w = Double(min[0]), let h = Double(min[1]) {
      window.minSize = NSSize(width: w, height: h)
    }
    // FIELD_SLOW_RESIZE_MS=ms holds the main thread that long after each
    // resize, as a Chromium browser laying out a heavy page does: an
    // Accessibility size write then times out with an error although the
    // window took the size (#167).
    // Only Field's own window: AppKit's small windows, such as the input
    // source indicator, resize all the time.
    if let ms = Double(env["FIELD_SLOW_RESIZE_MS"] ?? "") {
      var size = window.frame.size
      NotificationCenter.default.addObserver(
        forName: NSWindow.didResizeNotification, object: window, queue: .main
      ) { [unowned self] _ in
        guard self.window.frame.size != size else { return }
        size = self.window.frame.size
        Thread.sleep(forTimeInterval: min(ms, 5000) / 1000)
      }
    }
    // As an app that resizes its window past a small display does (#19,
    // #47): SIGUSR1 puts the window on the main screen once, now; after
    // SIGUSR2, each time it lands on another screen, 300 ms later.
    let destination = { testScreen("FIELD_MOVE_DISPLAY") ?? NSScreen.screens[0] }
    let main = { NSPoint(x: destination().frame.minX + 80, y: destination().frame.minY + 80) }
    var back = false
    NotificationCenter.default.addObserver(
      forName: NSWindow.didChangeScreenNotification, object: window, queue: .main
    ) { [unowned self] _ in
      guard back, self.window.screen != destination() else { return }
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { self.window.setFrameOrigin(main()) }
    }
    // FIELD_BOUNCE_MS=ms: that long after each display change the window
    // shrinks and moves to the main screen, as a browser that clamps its
    // windows onto it does (#785).
    if let ms = Double(env["FIELD_BOUNCE_MS"] ?? "") {
      let bounce = { [unowned self] in
        let area = NSScreen.screens[0].visibleFrame
        self.window.setFrame(
          NSRect(x: area.minX + 60, y: area.minY + 60, width: 420, height: 260), display: true)
      }
      NotificationCenter.default.addObserver(
        forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
      ) { _ in
        if ms > 0 {
          DispatchQueue.main.asyncAfter(deadline: .now() + min(ms, 5000) / 1000, execute: bounce)
        } else {
          bounce()
        }
      }
    }
    signal(SIGUSR1, SIG_IGN)
    signal(SIGUSR2, SIG_IGN)
    usr1.setEventHandler { [unowned self] in self.window.setFrameOrigin(main()) }
    usr2.setEventHandler { back = true }
    usr1.resume()
    usr2.resume()
    text.font = .systemFont(ofSize: 24)
    text.delegate = self
    if controls {
      let content = NSView(frame: NSRect(x: 0, y: 0, width: 600, height: 300))
      text.frame = NSRect(x: 0, y: 88, width: 600, height: 212)
      content.addSubview(text)
      content.addSubview(password)
      content.addSubview(keys)
      content.addSubview(pin)
      window.contentView = content
    } else {
      window.contentView = text
    }
    window.makeFirstResponder(text)
    // FIELD_AWAY=minimize or hide: the window starts put away, as a user
    // keeps a chat app (#221), and never shows on a screen. The app hides
    // before the window comes in; "minimize" then minimizes the window to
    // the Dock FIELD_AWAY_MS later (default 300) and shows the app again,
    // without activating it. From 1.5 s after that it writes "minimized
    // hidden" (1 or 0 each) to $FIELD_OUT.away, and the window's frame to
    // $FIELD_OUT.awayframe, every 100 ms. FIELD_SECOND=1 adds a second
    // window of 30 by 30 points at the status bar's level, outside every
    // display, where nobody sees it. FIELD_PIN=1 pins the window's frame
    // once it is minimized. "close" closes the window FIELD_AWAY_MS
    // later and shows the app again, as a user closes a chat app's window
    // and leaves the app running (#413); a reopen (a Dock click) shows the
    // window again without activating the app, and SIGHUP closes it again.
    // FIELD_HUP=key: SIGHUP shows the window and makes it Field's key
    // window instead, without activating Field, as a window of the user's
    // an app had before an agent's input (#466).
    let away = env["FIELD_AWAY"]
    if away == "minimize" || away == "hide" || away == "close" {
      NSApp.hide(nil)
    }
    // FIELD_FRONT shows the first window as other apps do: "regardless"
    // orders it front without making it key, as a sign-in app does
    // (#358); "activate" brings the app to the front first.
    switch env["FIELD_FRONT"] {
    case "regardless": window.orderFrontRegardless()
    case "activate":
      NSApp.activate(ignoringOtherApps: true)
      window.makeKeyAndOrderFront(nil)
    default: window.makeKeyAndOrderFront(nil)
    }
    if env["FIELD_SECOND"] == "1" {
      let second = NSWindow(contentRect: NSRect(x: -30000, y: -30000, width: 30, height: 30),
                            styleMask: [.borderless], backing: .buffered, defer: false)
      second.level = .statusBar
      second.isReleasedWhenClosed = false
      second.orderFrontRegardless()
      self.second = second
    }
    Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { _ in self.save() }
    let awayDelay = (Double(env["FIELD_AWAY_MS"] ?? "") ?? 300) / 1000
    if away == "minimize" {
      DispatchQueue.main.asyncAfter(deadline: .now() + awayDelay) { [unowned self] in
        self.window.miniaturize(nil)
        if env["FIELD_PIN"] == "1" { (self.window as? PinnedWindow)?.pinned = true }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { NSApp.unhideWithoutActivation() }
      }
    }
    if away == "close" {
      window.isReleasedWhenClosed = false
      DispatchQueue.main.asyncAfter(deadline: .now() + awayDelay) { [unowned self] in
        self.window.close()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { NSApp.unhideWithoutActivation() }
      }
      signal(SIGHUP, SIG_IGN)
      hup.setEventHandler { [unowned self] in
        if env["FIELD_HUP"] == "key" {
          self.window.makeKeyAndOrderFront(nil)
        } else {
          self.window.close()
        }
      }
      hup.resume()
    }
    // Outside "close", SIGHUP minimizes the window to the Dock, as the
    // user's click on its minimize button would, wherever it is: a Field
    // that launch_app started takes no environment (#453).
    if away != "close" {
      signal(SIGHUP, SIG_IGN)
      hup.setEventHandler { [unowned self] in
        if env["FIELD_HUP"] == "orderOut" {
          self.window.orderOut(nil)
          return
        }
        self.window.styleMask.insert(.miniaturizable)
        self.window.miniaturize(nil)
      }
      hup.resume()
    }
    if away == "minimize" || away == "hide" || away == "close", let out = env["FIELD_OUT"] {
      DispatchQueue.main.asyncAfter(deadline: .now() + awayDelay + 1.5) { [unowned self] in
        Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { [unowned self] _ in
          let state = "\(self.window.isMiniaturized ? 1 : 0) \(NSApp.isHidden ? 1 : 0)"
            + (away == "close" ? " \(self.window.isVisible ? 1 : 0)" : "")
          try? state.write(toFile: out + ".away", atomically: true, encoding: .utf8)
          let f = self.window.frame
          let frame = "\(Int(f.minX)) \(Int(f.minY)) \(Int(f.width)) \(Int(f.height))"
          try? frame.write(toFile: out + ".awayframe", atomically: true, encoding: .utf8)
        }.fire()
      }
    }
    // FIELD_NEW_WINDOW=activate: a File menu with New Window (Command-N)
    // that opens a window titled "Field new" and activates Field first, as
    // Finder's New Finder Window does.
    if env["FIELD_NEW_WINDOW"] == "activate" {
      let bar = NSMenu()
      let appItem = NSMenuItem()
      appItem.submenu = NSMenu(title: "Field")
      bar.addItem(appItem)
      let fileItem = NSMenuItem()
      let file = NSMenu(title: "File")
      let item = NSMenuItem(title: "New Window", action: #selector(newWindow(_:)), keyEquivalent: "n")
      item.target = self
      file.addItem(item)
      fileItem.submenu = file
      bar.addItem(fileItem)
      NSApp.mainMenu = bar
    }
    // FIELD_POPUP=ms: start with a small borderless window as well, as a
    // mail app's suggestions, and hide it after ms without closing it.
    if let ms = Double(ProcessInfo.processInfo.environment["FIELD_POPUP"] ?? "") {
      let popup = NSWindow(contentRect: NSRect(x: 220, y: 220, width: 380, height: 34),
                           styleMask: [.borderless], backing: .buffered, defer: false)
      popup.isReleasedWhenClosed = false
      popup.title = "Field popup"
      popup.orderFront(nil)
      DispatchQueue.main.asyncAfter(deadline: .now() + ms / 1000) { popup.orderOut(nil) }
    }
    // FIELD_REOPEN=ms: close the window after ms and open a new one, titled
    // "Field again", as a VM viewer does when its guest reboots (#46).
    if let ms = Double(ProcessInfo.processInfo.environment["FIELD_REOPEN"] ?? "") {
      DispatchQueue.main.asyncAfter(deadline: .now() + ms / 1000) { [unowned self] in
        let old: NSWindow = self.window
        old.isReleasedWhenClosed = false
        old.contentView = nil
        old.close()
        self.window = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 600, height: 300),
                               styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        self.window.title = "Field again"
        self.window.contentView = self.text
        self.window.makeKeyAndOrderFront(nil)
      }
    }
  }

  var opened: [NSWindow] = []

  @objc func newWindow(_ sender: Any?) {
    let window = NSWindow(contentRect: NSRect(x: 240, y: 240, width: 600, height: 300),
                          styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
    window.title = "Field new"
    window.isReleasedWhenClosed = false
    opened.append(window)
    NSApp.activate(ignoringOtherApps: true)
    window.makeKeyAndOrderFront(nil)
  }

  /// A Dock click or a reopen event on an app with no window open shows
  /// the closed one again, as a chat app does.
  func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
    if ProcessInfo.processInfo.environment["FIELD_AWAY"] == "close", !window.isVisible {
      window.orderFront(nil)
    }
    return false
  }

  func textDidChange(_ note: Notification) {
    guard controls, text.string.hasSuffix("→") else { return }
    let asked = Date()
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) {
      self.window.makeFirstResponder(self.pin)
      self.noteMove(since: asked)
    }
  }

  /// How long after it was asked for a delayed move ran, in ms, one line
  /// each in $FIELD_OUT.moves.
  func noteMove(since asked: Date) {
    guard let out = ProcessInfo.processInfo.environment["FIELD_OUT"] else { return }
    let line = "\(Int(Date().timeIntervalSince(asked) * 1000))\n"
    let path = out + ".moves"
    if let handle = FileHandle(forWritingAtPath: path) {
      handle.seekToEndOfFile()
      handle.write(line.data(using: .utf8)!)
      handle.closeFile()
    } else {
      try? line.write(toFile: path, atomically: true, encoding: .utf8)
    }
  }

  func textView(_ view: NSTextView, doCommandBy selector: Selector) -> Bool {
    guard controls, selector == #selector(NSResponder.insertTab(_:)) else { return false }
    let asked = Date()
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) {
      self.window.makeFirstResponder(self.password)
      self.noteMove(since: asked)
    }
    return true
  }

  func save() {
    guard let out = ProcessInfo.processInfo.environment["FIELD_OUT"] else { return }
    let marked = text.hasMarkedText() ? (text.string as NSString).substring(with: text.markedRange()) : ""
    let focus = out + ".focus"
    if controls, FileManager.default.fileExists(atPath: focus) {
      try? FileManager.default.removeItem(atPath: focus)
      window.makeFirstResponder(password)
    }
    let down = keys.down.sorted().map(String.init).joined(separator: ",")
    let extra = controls
      ? "\t\(password.stringValue)\t\(keys.typed)\t\(down)\t\(pin.stringValue)" : ""
    try? "\(text.string)\t\(marked)\(extra)".write(toFile: out, atomically: true, encoding: .utf8)
  }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
