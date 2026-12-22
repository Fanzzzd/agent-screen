// A window whose app opens a file Open panel on a signal: SIGUSR1 shows it
// as a sheet of the window, SIGUSR2 on its own over the window, holding the
// whole app until it closes. Opens on the display PANEL_DISPLAY names, and
// quits rather than show a panel on a screen of the user's.
import AppKit

func isAgentDisplay(_ screen: NSScreen?) -> Bool {
  let key = NSDeviceDescriptionKey("NSScreenNumber")
  guard let id = (screen?.deviceDescription[key] as? NSNumber)?.uint32Value else { return false }
  return CGDisplayVendorNumber(id) == 0x5353
}

final class Delegate: NSObject, NSApplicationDelegate {
  var window: NSWindow!
  var signals: [DispatchSourceSignal] = []

  func applicationDidFinishLaunching(_ n: Notification) {
    let id = UInt32(ProcessInfo.processInfo.environment["PANEL_DISPLAY"] ?? "")
    let key = NSDeviceDescriptionKey("NSScreenNumber")
    guard let screen = NSScreen.screens.first(where: {
      ($0.deviceDescription[key] as? NSNumber)?.uint32Value == id
    }), isAgentDisplay(screen) else { exit(2) }
    window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 600),
                      styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
    window.title = "Panel Host"
    window.setFrameOrigin(NSPoint(x: screen.frame.minX + 80, y: screen.frame.minY + 60))
    window.makeKeyAndOrderFront(nil)
    on(SIGUSR1) { self.panel(sheet: true) }
    on(SIGUSR2) { self.panel(sheet: false) }
  }

  func on(_ number: Int32, _ act: @escaping () -> Void) {
    signal(number, SIG_IGN)
    let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
    source.setEventHandler(handler: act)
    source.resume()
    signals.append(source)
  }

  func panel(sheet: Bool) {
    guard isAgentDisplay(window.screen) else { exit(2) }
    let panel = NSOpenPanel()
    if sheet {
      panel.beginSheetModal(for: window) { _ in }
      return
    }
    // AppKit places a panel of its own accord as it shows.
    let place = {
      let frame = self.window.frame
      panel.setFrameOrigin(NSPoint(x: frame.midX - panel.frame.width / 2,
                                   y: frame.midY - panel.frame.height / 2))
    }
    place()
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.2, execute: place)
    DispatchQueue.main.async { _ = panel.runModal() }
  }

  func applicationShouldTerminateAfterLastWindowClosed(_ s: NSApplication) -> Bool { true }
}
let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
