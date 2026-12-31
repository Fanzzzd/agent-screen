// A web page whose modal dialog comes up after an agent read the page:
// SIGUSR1 opens it, which makes the page behind it inert, and OK closes it.
// A line under the page says what it heard: "open=0|1 sent=N". The title stays,
// as a new one would tell of the change.
import AppKit
import WebKit

let page = """
  <body style="font: 16px sans-serif">
  <main id="main"><h1>Sign up</h1><button id="send">Send</button></main>
  <div id="ask" role="dialog" aria-modal="true" aria-label="Privacy" hidden
       style="position: fixed; inset: 0; background: #ccc; padding: 40px">
    <button id="ok">OK</button></div>
  <script>
    const el = (id) => document.getElementById(id);
    let sent = 0;
    const tell = () => webkit.messageHandlers.said.postMessage([el('ask').hidden ? 0 : 1, sent]);
    const ask = (open) => { el('ask').hidden = !open; el('main').inert = open; tell(); };
    el('send').onclick = () => { sent += 1; tell(); };
    el('ok').onclick = () => ask(false);
    tell();
  </script>
  """

final class Delegate: NSObject, NSApplicationDelegate, WKScriptMessageHandler {
  var window: NSWindow!, web: WKWebView!, signals: DispatchSourceSignal!
  let heard = NSTextField(labelWithString: "")

  func applicationDidFinishLaunching(_ note: Notification) {
    let frame = NSRect(x: 200, y: 200, width: 480, height: 300)
    window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
    let setup = WKWebViewConfiguration()
    setup.userContentController.add(self, name: "said")
    window.title = "LateDialog"
    web = WKWebView(frame: NSRect(x: 0, y: 40, width: 480, height: 260), configuration: setup)
    heard.frame = NSRect(x: 20, y: 10, width: 440, height: 20)
    window.contentView!.addSubview(web)
    window.contentView!.addSubview(heard)
    web.loadHTMLString(page, baseURL: nil)
    signal(SIGUSR1, SIG_IGN)
    signals = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .main)
    signals.setEventHandler { self.web.evaluateJavaScript("ask(true)") }
    signals.resume()
    window.orderFront(nil)
  }

  func userContentController(_ controller: WKUserContentController,
                             didReceive message: WKScriptMessage) {
    guard let said = message.body as? [Int] else { return }
    heard.stringValue = "open=\(said[0]) sent=\(said[1])"
  }
}

let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
