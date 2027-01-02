// A native app with two documents, "first" and "second", at one place. Each
// title counts its clicks: "first clicks=N". SIGUSR1 opens a sheet on "first",
// then closes it; SIGUSR2 shows a dialog that stands alone over both, then
// hides it. A title tells what the sheet or dialog took: "first clicks=N
// sheet=N", "dialog clicks=N". SIGINFO takes "second" out of the windows the
// app lists to Accessibility, then puts it back. SIGWINCH keeps "second" on top
// of all windows and menus, then no longer. Both documents resize and
// close.
import AppKit

final class Siblings: NSApplication {
  var unlisted: NSWindow?
  override func accessibilityWindows() -> [Any]? {
    super.accessibilityWindows()?.filter { ($0 as? NSWindow) !== unlisted || unlisted == nil }
  }
}

final class Pad: NSView {
  var clicks = 0
  var changed: () -> Void = {}
  override func mouseDown(with event: NSEvent) { clicks += 1; changed() }
}

final class Delegate: NSObject, NSApplicationDelegate {
  var documents: [NSWindow] = []
  var signals: [DispatchSourceSignal] = []
  let sheetPad = Pad(), dialogPad = Pad()
  lazy var sheet = window("sheet", sheetPad, NSSize(width: 300, height: 160))
  lazy var dialog = window("dialog", dialogPad, NSSize(width: 300, height: 160))

  func window(_ name: String, _ pad: Pad, _ size: NSSize) -> NSWindow {
    let window = NSWindow(
      contentRect: NSRect(origin: NSPoint(x: 200, y: 200), size: size),
      styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.title = name
    window.contentView = pad
    return window
  }

  func applicationDidFinishLaunching(_ note: Notification) {
    for name in ["first", "second"] {
      let pad = Pad()
      let window = window(name, pad, NSSize(width: 480, height: 320))
      window.styleMask.formUnion([.resizable, .closable])
      pad.changed = { self.show() }
      window.orderFrontRegardless()
      documents.append(window)
    }
    sheetPad.changed = { self.show() }
    dialogPad.changed = { self.show() }
    dialog.setAccessibilitySubrole(.dialog)
    show()
    on(SIGUSR1) {
      let first = self.documents[0]
      if let sheet = first.attachedSheet { first.endSheet(sheet) } else { first.beginSheet(self.sheet) }
    }
    on(SIGINFO) { app.unlisted = app.unlisted == nil ? self.documents[1] : nil }
    on(SIGWINCH) {
      let second = self.documents[1]
      let aboveMenus = NSWindow.Level(rawValue: NSWindow.Level.popUpMenu.rawValue + 99)
      second.level = second.level == .normal ? aboveMenus : .normal
    }
    on(SIGUSR2) {
      if self.dialog.isVisible { return self.dialog.orderOut(nil) }
      let under = self.documents[0].frame
      self.dialog.setFrameOrigin(NSPoint(x: under.midX - 150, y: under.midY - 90))
      self.dialog.orderFrontRegardless()
    }
  }

  func show() {
    let clicks = documents.map { ($0.contentView as! Pad).clicks }
    documents[0].title = "first clicks=\(clicks[0]) sheet=\(sheetPad.clicks)"
    documents[1].title = "second clicks=\(clicks[1])"
    dialog.title = "dialog clicks=\(dialogPad.clicks)"
  }

  func on(_ number: Int32, _ act: @escaping () -> Void) {
    signal(number, SIG_IGN)
    let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
    source.setEventHandler(handler: act)
    source.resume()
    signals.append(source)
  }
}

let app = Siblings.shared as! Siblings
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
