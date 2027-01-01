// A native window for hover: "Export" shows while the pointer is over the
// gray area and hides 0.4 s after it leaves, and the blue area has a native
// tooltip. The title says what happened:
// "hover shown=0|1 pressed=N tip=N".
import AppKit

final class Area: NSView, NSViewToolTipOwner {
  var over: ((Bool) -> Void)?, asked: (() -> Void)?
  override func updateTrackingAreas() {
    super.updateTrackingAreas()
    trackingAreas.filter { $0.owner === self }.forEach(removeTrackingArea)
    if over != nil {
      addTrackingArea(NSTrackingArea(
        rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self))
    }
  }
  override func mouseEntered(with event: NSEvent) { over?(true) }
  override func mouseExited(with event: NSEvent) { over?(false) }
  func view(_ view: NSView, stringForToolTip tag: NSView.ToolTipTag, point: NSPoint,
            userData: UnsafeMutableRawPointer?) -> String {
    asked?()
    return "Code 42"
  }
}

final class Delegate: NSObject, NSApplicationDelegate {
  var window: NSWindow!, hide: Timer?
  var pressed = 0, tips = 0
  let export = NSButton(title: "Export", target: nil, action: nil)

  func area(_ x: CGFloat, _ color: NSColor) -> Area {
    let area = Area(frame: NSRect(x: x, y: 100, width: 120, height: 80))
    area.wantsLayer = true
    area.layer?.backgroundColor = color.cgColor
    window.contentView!.addSubview(area)
    return area
  }

  func applicationDidFinishLaunching(_ note: Notification) {
    open()
  }

  func open() {
    window = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 480, height: 200),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
    let hot = area(20, .gray), tip = area(180, .systemBlue)
    hot.over = { inside in
      self.hide?.invalidate()
      if inside { self.export.isHidden = false } else {
        self.hide = .scheduledTimer(withTimeInterval: 0.4, repeats: false) { _ in
          self.export.isHidden = true
          self.show()
        }
      }
      self.show()
    }
    tip.asked = { self.tips += 1; self.show() }
    tip.addToolTip(tip.bounds, owner: tip, userData: nil)
    export.frame = NSRect(x: 20, y: 40, width: 120, height: 32)
    export.isHidden = true
    export.target = self
    export.action = #selector(press)
    window.contentView!.addSubview(export)
    let icon = NSButton(frame: NSRect(x: 340, y: 120, width: 40, height: 40))
    icon.image = NSImage(size: NSSize(width: 16, height: 16), flipped: false) { NSColor.black.setFill(); $0.fill(); return true }
    icon.title = ""
    icon.imagePosition = .imageOnly
    icon.toolTip = "Archive"
    window.contentView!.addSubview(icon)
    show()
    window.orderFrontRegardless()
  }

  @objc func press() { pressed += 1; show() }

  func show() {
    window.title = "hover shown=\(export.isHidden ? 0 : 1) pressed=\(pressed) tip=\(tips)"
  }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
