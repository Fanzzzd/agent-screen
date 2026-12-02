// An app that signs in through ASWebAuthenticationSession, as the app in
// #356 did. Its window holds one view; a click on its left half, or
// WEB_SESSION_AUTO_MS after launch, starts a session for WEB_SESSION_URL,
// or a closed port of 127.0.0.1, with the callback scheme agentscreen-e2e.
// The session isn't ephemeral, so macOS asks first: "“WebSession” Wants to
// Use “127.0.0.1” to Sign In". The title says the session's state and the
// keys the view took: "WebSession idle keys=0", then "started", "done"
// once the page redirected to the callback, "cancelled" or "failed CODE".
// SIGUSR1 brings it to the front with its window key, as an app that
// activates itself for its sign-in; it never does otherwise. SIGTERM, or
// WEB_SESSION_SECONDS (default 60), cancels the session and quits.
import AppKit
import AuthenticationServices

final class Delegate: NSObject, NSApplicationDelegate, ASWebAuthenticationPresentationContextProviding {
  var window: NSWindow!
  var session: ASWebAuthenticationSession?
  var state = "idle"
  var keys = 0

  func show(_ state: String) {
    self.state = state
    window.title = "WebSession \(state) keys=\(keys)"
  }

  func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
    window
  }

  func applicationDidFinishLaunching(_ note: Notification) {
    window = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 640, height: 480),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
    show("idle")
    window.isReleasedWhenClosed = false
    window.contentView = Starter(frame: NSRect(x: 0, y: 0, width: 640, height: 480))
    window.makeFirstResponder(window.contentView)
    window.orderFrontRegardless()
    let env = ProcessInfo.processInfo.environment
    if let ms = Double(env["WEB_SESSION_AUTO_MS"] ?? "") {
      DispatchQueue.main.asyncAfter(deadline: .now() + ms / 1000) { self.start() }
    }
    let seconds = Double(env["WEB_SESSION_SECONDS"] ?? "") ?? 60
    DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { self.quit() }
  }

  func start() {
    guard session == nil else { return }
    let env = ProcessInfo.processInfo.environment
    let url = URL(string: env["WEB_SESSION_URL"] ?? "http://127.0.0.1:9/agentscreen-e2e-sign-in")!
    let session = ASWebAuthenticationSession(url: url, callbackURLScheme: "agentscreen-e2e") {
      [weak self] callback, error in
      // The reply comes on an XPC queue; AppKit only on the main thread.
      let code = (error as NSError?)?.code ?? 0
      DispatchQueue.main.async {
        self?.show(callback != nil ? "done"
          : code == ASWebAuthenticationSessionError.canceledLogin.rawValue
          ? "cancelled" : "failed \(code)")
        self?.session = nil
      }
    }
    session.presentationContextProvider = self
    session.prefersEphemeralWebBrowserSession = false
    self.session = session
    show(session.start() ? "started" : "failed start")
  }

  func quit() {
    session?.cancel()
    // The cancel reaches the system's prompt before the process goes.
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { exit(0) }
  }
}

final class Starter: NSView {
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override var acceptsFirstResponder: Bool { true }

  override func keyDown(with event: NSEvent) {
    guard let delegate = NSApp.delegate as? Delegate else { return }
    delegate.keys += 1
    delegate.show(delegate.state)
  }

  override func mouseDown(with event: NSEvent) {
    // The left half is the Sign In button; the right half only takes focus.
    if convert(event.locationInWindow, from: nil).x < bounds.midX {
      (NSApp.delegate as? Delegate)?.start()
    }
  }

  override func draw(_ dirtyRect: NSRect) {
    NSColor.systemIndigo.setFill()
    bounds.fill()
    NSColor.systemTeal.setFill()
    NSRect(x: bounds.midX, y: 0, width: bounds.width / 2, height: bounds.height).fill()
  }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = Delegate()
app.delegate = delegate
signal(SIGTERM, SIG_IGN)
let term = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
term.setEventHandler { delegate.quit() }
term.resume()
signal(SIGUSR1, SIG_IGN)
let front = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .main)
front.setEventHandler {
  NSApp.activate(ignoringOtherApps: true)
  delegate.window.makeKeyAndOrderFront(nil)
}
front.resume()

app.run()
