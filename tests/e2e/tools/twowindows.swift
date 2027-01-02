// A native app with two windows, "left" and "right". Each title counts its
// clicks and holds the text its view took: "left clicks=N text=TEXT".
import AppKit

final class Pad: NSView {
  var clicks = 0, text = ""
  override var acceptsFirstResponder: Bool { true }
  override func mouseDown(with event: NSEvent) { clicks += 1; show() }
  override func keyDown(with event: NSEvent) { text += event.characters ?? ""; show() }
  func show() {
    let name = window!.title.prefix { $0 != " " }
    window!.title = "\(name) clicks=\(clicks) text=\(text)"
  }
}

final class Delegate: NSObject, NSApplicationDelegate {
  var windows: [NSWindow] = []

  func applicationDidFinishLaunching(_ note: Notification) {
    for (index, name) in ["left", "right"].enumerated() {
      let window = NSWindow(
        contentRect: NSRect(x: 80 + 400 * index, y: 200, width: 360, height: 240),
        styleMask: [.titled], backing: .buffered, defer: false)
      let pad = Pad()
      window.title = name
      window.contentView = pad
      window.makeFirstResponder(pad)
      pad.show()
      window.orderFrontRegardless()
      windows.append(window)
    }
  }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
