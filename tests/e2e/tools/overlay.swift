// The Rust runner sends one localized line per transition. A phone
// instruction stays visible until the next phone instruction or result.
// hide/show bracket captures. The helper never takes focus, and takes clicks
// only on the card that asks to start (`ask`), whose answer it prints.
import AppKit

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)

/// Not one of Agent Screen's displays (vendor 0x5353, as
/// `mac::cg::is_agent_screen`) or AeroSpace's closet (vendor 0x4145,
/// model 1).
func real(_ screen: NSScreen) -> Bool {
  let key = NSDeviceDescriptionKey("NSScreenNumber")
  guard let number = screen.deviceDescription[key] as? NSNumber else { return true }
  let id = CGDirectDisplayID(number.uint32Value)
  let vendor = CGDisplayVendorNumber(id)
  return vendor != 0x5353 && !(vendor == 0x4145 && CGDisplayModelNumber(id) == 1)
}

/// A button of the card that asks to start. It takes the first click with
/// the user's app still in front, where a bezeled button would look disabled.
final class Pill: NSButton {
  var act: () -> Void = {}
  private var rest = NSColor.clear

  init(_ text: String, primary: Bool, act: @escaping () -> Void) {
    super.init(frame: .zero)
    self.act = act
    isBordered = false
    wantsLayer = true
    layer?.cornerCurve = .continuous
    layer?.cornerRadius = 16
    rest = primary ? .controlAccentColor : .quaternaryLabelColor
    font = .monospacedDigitSystemFont(ofSize: 13, weight: primary ? .semibold : .medium)
    contentTintColor = primary ? .white : .labelColor
    say(text)
    target = self
    action = #selector(clicked)
    paint(rest)
    addTrackingArea(NSTrackingArea(rect: .zero,
      options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self))
  }

  required init?(coder: NSCoder) { nil }

  func say(_ text: String) {
    attributedTitle = NSAttributedString(string: text, attributes: [
      .font: font as Any, .foregroundColor: contentTintColor as Any,
    ])
  }

  private func paint(_ color: NSColor) {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      layer?.backgroundColor = color.cgColor
    }
  }

  @objc private func clicked() { act() }
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func mouseEntered(with event: NSEvent) {
    paint(rest.blended(withFraction: 0.18, of: .labelColor) ?? rest)
  }
  override func mouseExited(with event: NSEvent) { paint(rest) }
}

/// One screen's copy of the sign.
final class Copy {
  let screen: NSScreen
  let panel = NSPanel(
    contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered,
    defer: false)
  let box = NSView()
  let icon = NSImageView()
  let title = NSTextField(labelWithString: "")
  let detail = NSTextField(wrappingLabelWithString: "")
  let label = NSTextField(labelWithString: "")
  let clock = NSTextField(labelWithString: "")
  let rail = NSView()
  var pills: [Pill] = []
  let leading: Bool

  init(_ screen: NSScreen) {
    self.screen = screen
    leading = NSEvent.mouseLocation.x > screen.visibleFrame.midX
    panel.level = .screenSaver
    panel.isOpaque = false
    panel.backgroundColor = .clear
    panel.hasShadow = true
    panel.ignoresMouseEvents = true
    panel.hidesOnDeactivate = false
    panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
    box.wantsLayer = true
    box.layer?.cornerCurve = .continuous
    box.layer?.borderWidth = 1 / screen.backingScaleFactor
    panel.contentView = box
    icon.wantsLayer = true
    icon.layer?.cornerCurve = .continuous
    icon.layer?.cornerRadius = 12
    icon.imageAlignment = .alignCenter
    title.textColor = .labelColor
    detail.textColor = .secondaryLabelColor
    label.textColor = .secondaryLabelColor
    label.font = .systemFont(ofSize: 13, weight: .medium)
    clock.alignment = .right
    clock.font = .monospacedDigitSystemFont(ofSize: 14, weight: .semibold)
    for view: NSView in [icon, title, detail, label, clock, rail] {
      box.addSubview(view)
    }
  }

  func surface(_ rect: NSRect, radius: CGFloat) {
    panel.setFrame(rect, display: false)
    box.layer?.cornerRadius = radius
    box.layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
    box.layer?.borderColor = NSColor.separatorColor.cgColor
    panel.invalidateShadow()
    for view in box.subviews { view.isHidden = false }
    pills.forEach { $0.removeFromSuperview() }
    pills = []
    panel.ignoresMouseEvents = true
  }

  /// The card that asks to start, sliding in at the top right as macOS's
  /// notifications do. `later` pairs each snooze button's text with its act.
  func ask(_ heading: String, _ what: String, _ needs: String,
           start: (String, () -> Void), later: [(String, () -> Void)]) {
    let f = screen.visibleFrame
    let w = min(380, f.width - 32)
    let h: CGFloat = 138
    let rect = NSRect(x: f.maxX - w - 16, y: f.maxY - h - 16, width: w, height: h)
    surface(rect, radius: 22)
    for view in [clock, rail] { view.isHidden = true }
    mark("cursorarrow.motionlines", color: .controlAccentColor, y: h - 60)
    title.frame = NSRect(x: 70, y: h - 39, width: w - 88, height: 22)
    title.font = .systemFont(ofSize: 15, weight: .semibold)
    title.alignment = .left
    title.stringValue = "\(heading) · \(what)"
    title.lineBreakMode = .byTruncatingTail
    label.alignment = .left
    label.frame = NSRect(x: 70, y: h - 60, width: w - 88, height: 19)
    label.stringValue = needs
    detail.isHidden = true
    let primary = Pill(start.0, primary: true, act: start.1)
    pills = later.map { Pill($0.0, primary: false, act: $0.1) } + [primary]
    let pitch = (w - 36 + 8) / CGFloat(pills.count)
    for (i, pill) in pills.enumerated() {
      pill.frame = NSRect(x: 18 + CGFloat(i) * pitch, y: 18, width: pitch - 8, height: 32)
      box.addSubview(pill)
    }
    panel.ignoresMouseEvents = false
    panel.alphaValue = 0
    panel.setFrameOrigin(NSPoint(x: rect.minX + 24, y: rect.minY))
    NSAnimationContext.runAnimationGroup { context in
      context.duration = 0.28
      context.timingFunction = CAMediaTimingFunction(name: .easeOut)
      panel.animator().alphaValue = 1
      panel.animator().setFrame(rect, display: true)
    }
  }

  func mark(_ symbol: String, color: NSColor, y: CGFloat) {
    icon.frame = NSRect(x: 18, y: y, width: 40, height: 40)
    icon.layer?.backgroundColor = color.withAlphaComponent(0.12).cgColor
    let image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
      ?? NSImage(systemSymbolName: "iphone", accessibilityDescription: nil)
    icon.image = image?.withSymbolConfiguration(.init(pointSize: 19, weight: .medium))
    icon.contentTintColor = color
  }

  func guide(_ stage: PhoneStage, title text: String, detail note: String,
             symbol: String, color: NSColor) {
    let f = screen.visibleFrame
    let w = min(374, f.width - 32)
    let x = leading ? f.minX + 16 : f.maxX - w - 16
    let height: CGFloat = 152
    surface(NSRect(x: x, y: f.maxY - 24 - height, width: w, height: height), radius: 20)
    mark(symbol, color: color, y: height - 60)
    label.alignment = .left
    label.frame = NSRect(x: 70, y: height - 40, width: w - 162, height: 21)
    label.stringValue = "\(stage.name)   \(stage.step) / \(stage.total)"
    clock.frame = NSRect(x: w - 88, y: height - 40, width: 68, height: 21)
    clock.textColor = .labelColor
    clock.stringValue = ""
    title.frame = NSRect(x: 69, y: height - 70, width: w - 84, height: 30)
    title.font = .systemFont(ofSize: 20, weight: .semibold)
    title.alignment = .left
    title.stringValue = text
    detail.frame = NSRect(x: 19, y: 30, width: w - 38, height: height - 106)
    detail.font = .systemFont(ofSize: 15, weight: .regular)
    detail.alignment = .left
    detail.maximumNumberOfLines = 2
    detail.lineBreakMode = .byWordWrapping
    detail.stringValue = note
    rail.frame = NSRect(x: 20, y: 18, width: w - 40, height: 4)
    rail.subviews.forEach { $0.removeFromSuperview() }
    let pitch = (rail.bounds.width + 5) / CGFloat(stage.total)
    for i in 0..<stage.total {
      let segment = NSView(frame: NSRect(x: CGFloat(i) * pitch, y: 0, width: pitch - 5, height: 4))
      segment.wantsLayer = true
      segment.layer?.cornerRadius = 2
      let tint = i < stage.step - 1 ? NSColor.systemGreen : i == stage.step - 1 ? color : .quaternaryLabelColor
      segment.layer?.backgroundColor = tint.cgColor
      rail.addSubview(segment)
    }
  }

  func count(_ number: Int, _ name: String, _ instruction: String) {
    let f = screen.visibleFrame
    let w = min(436, f.width - 32)
    surface(NSRect(x: f.midX - w / 2, y: f.midY - 102, width: w, height: 204), radius: 26)
    for view in [icon, clock, rail] { view.isHidden = true }
    label.alignment = .center
    label.frame = NSRect(x: 16, y: 162, width: w - 32, height: 22)
    label.stringValue = name
    title.frame = NSRect(x: 0, y: 61, width: w, height: 100)
    title.font = .monospacedDigitSystemFont(ofSize: 78, weight: .semibold)
    title.alignment = .center
    title.stringValue = String(number)
    detail.frame = NSRect(x: 20, y: 8, width: w - 40, height: 50)
    detail.font = .systemFont(ofSize: 17, weight: .medium)
    detail.alignment = .center
    detail.maximumNumberOfLines = 2
    detail.lineBreakMode = .byWordWrapping
    detail.stringValue = instruction
  }

  func badge(_ heading: String, _ text: String, symbol: String = "play.fill",
             color: NSColor = .systemBlue, foot: String? = nil) {
    let f = screen.visibleFrame
    let w = min(360, f.width - 32)
    let h: CGFloat = foot == nil ? 82 : 106
    surface(NSRect(x: f.maxX - w - 16, y: f.minY + 16, width: w, height: h), radius: 18)
    mark(symbol, color: color, y: h - 61)
    clock.isHidden = foot != nil
    clock.frame = NSRect(x: w - 121, y: h - 36, width: 103, height: 20)
    clock.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
    clock.stringValue = checks
    clock.textColor = .secondaryLabelColor
    rail.isHidden = true
    title.frame = NSRect(x: 70, y: h - 36, width: w - (foot == nil ? 194 : 88), height: 22)
    title.font = .systemFont(ofSize: 16, weight: .semibold)
    title.alignment = .left
    title.stringValue = heading
    detail.frame = NSRect(x: 70, y: h - 77, width: w - 88, height: 38)
    detail.font = .systemFont(ofSize: 13, weight: .regular)
    detail.alignment = .left
    detail.maximumNumberOfLines = 2
    detail.lineBreakMode = .byTruncatingTail
    detail.stringValue = text
    label.isHidden = foot == nil
    label.alignment = .left
    label.frame = NSRect(x: 70, y: 10, width: w - 88, height: 20)
    label.stringValue = foot ?? ""
  }
}

let shown = NSScreen.screens.filter(real)
let copies = (shown.isEmpty ? Array(NSScreen.screens.prefix(1)) : shown).map(Copy.init)

func displayID(_ screen: NSScreen) -> CGDirectDisplayID? {
  let key = NSDeviceDescriptionKey("NSScreenNumber")
  return (screen.deviceDescription[key] as? NSNumber).map { CGDirectDisplayID($0.uint32Value) }
}

/// The copy on your screen: the one under the front app's top window, else
/// the one under the pointer, else the first.
func yours() -> Copy {
  let at = { (point: CGPoint) in
    copies.first { c in displayID(c.screen).map { CGDisplayBounds($0).contains(point) } ?? false }
  }
  if let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
      kCGNullWindowID) as? [[String: Any]] ?? []
    for w in list where (w[kCGWindowOwnerPID as String] as? Int32) == pid
      && (w[kCGWindowLayer as String] as? Int) == 0 {
      if let b = w[kCGWindowBounds as String] as? [String: Double],
        let copy = at(CGPoint(x: (b["X"] ?? 0) + (b["Width"] ?? 0) / 2,
                              y: (b["Y"] ?? 0) + (b["Height"] ?? 0) / 2)) {
        return copy
      }
    }
  }
  return CGEvent(source: nil).flatMap { at($0.location) } ?? copies[0]
}

var home = yours()
/// The count shows on every copy; the badge only on `home`.
var wide = true

var name = ""
var checks = ""
var hidden = false
var finished = false
struct PhoneStage {
  let step: Int
  let total: Int
  let name: String
}

var phoneStage: PhoneStage?
var counting = 0

func phoneGuide(_ raw: Substring) {
  let fields = raw.split(separator: "\t").map(String.init)
  guard fields.count == 4 else { return }
  let args = fields[0].split(separator: " ")
  guard args.count == 5, let step = Int(args[1]), let total = Int(args[2]),
        let seconds = Int(args[3]), step > 0, step <= total, total <= 12 else { return }
  counting += 1
  let mine = counting
  wide = false
  let stage = PhoneStage(step: step, total: total, name: fields[1])
  phoneStage = stage
  home.guide(stage, title: fields[2], detail: fields[3], symbol: String(args[4]),
             color: seconds > 0 ? .systemOrange : .systemBlue)
  let deadline = ProcessInfo.processInfo.systemUptime + Double(seconds)
  func tick() {
    guard mine == counting else { return }
    let left = max(0, Int(ceil(deadline - ProcessInfo.processInfo.systemUptime)))
    home.clock.stringValue = String(format: "%d:%02d", left / 60, left % 60)
    if left > 0 { DispatchQueue.main.asyncAfter(deadline: .now() + 1, execute: tick) }
  }
  if seconds > 0 { tick() }
  if !hidden { show() }
}

func count(_ n: Int, _ instruction: String) {
  counting += 1
  let mine = counting
  wide = true
  func tick(_ left: Int) {
    guard mine == counting, left > 0 else { return }
    copies.forEach { $0.count(left, name, instruction) }
    if !hidden { show() }
    DispatchQueue.main.asyncAfter(deadline: .now() + 1) { tick(left - 1) }
  }
  tick(n)
}

func badge(_ text: String) {
  counting += 1
  wide = false
  home.badge(name, text)
  if !hidden { show() }
}

/// Seconds since the user last clicked, dragged, pressed a key or scrolled; 0
/// while they hold a mouse button. Pointer moves don't count: some utilities move it on a timer to keep the Mac awake.
func still() -> Double {
  let buttons = (0..<32).compactMap { CGMouseButton(rawValue: $0) }
  if buttons.contains(where: { CGEventSource.buttonState(.hidSystemState, button: $0) }) { return 0 }
  let acts: [CGEventType] = [
    .leftMouseDown, .rightMouseDown, .otherMouseDown, .leftMouseUp, .rightMouseUp, .otherMouseUp,
    .keyDown, .flagsChanged, .scrollWheel,
  ]
  return acts.map {
    CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: $0)
  }.min() ?? 0
}

func locked() -> Bool {
  let session = CGSessionCopyCurrentDictionary() as? [String: Any]
  return session?["CGSSessionScreenIsLocked"] as? Bool ?? false
}

/// Ask to start on the user's screen, then print "start": when they click
/// Start, or once the card was up and the unlocked Mac unused for 60 s. A
/// snooze button takes the card away and brings it back later.
func ask(_ words: [String]) {
  guard words.count == 6 else { return }
  counting += 1
  let mine = counting
  wide = false
  home = yours()
  let snooze = { (minutes: Double) in
    counting += 1
    let snoozed = counting
    copies.forEach { $0.panel.orderOut(nil) }
    DispatchQueue.main.asyncAfter(wallDeadline: .now() + minutes * 60) {
      if snoozed == counting { ask(words) }
    }
  }
  let start = {
    badge(words[2])
    print("start")
    fflush(stdout)
  }
  home.ask(words[0], words[1], words[2], start: (words[3], start),
           later: [(words[4], { snooze(10) }), (words[5], { snooze(60) })])
  show()
  var since = ProcessInfo.processInfo.systemUptime
  func tick() {
    guard mine == counting else { return }
    let now = ProcessInfo.processInfo.systemUptime
    if locked() { since = now }
    let left = Int(ceil(60 - min(now - since, still())))
    if left <= 0 { return start() }
    home.pills.last?.say("\(words[3]) (\(left))")
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.25, execute: tick)
  }
  tick()
}

/// Off the screen, then "hidden" on stdout once WindowServer stops listing
/// any copy, so a capture taken next can't show it.
func hide() {
  hidden = true
  copies.forEach { $0.panel.orderOut(nil) }
  let numbers = Set(copies.map { $0.panel.windowNumber })
  func check(_ tries: Int) {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID)
      as? [[String: Any]] ?? []
    let shown = list.contains { numbers.contains(($0[kCGWindowNumber as String] as? Int) ?? -1) }
    if shown && tries > 0 {
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.01) { check(tries - 1) }
      return
    }
    // One more frame for the compositor.
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) {
      print("hidden")
      fflush(stdout)
    }
  }
  check(100)
}

func show() {
  hidden = false
  for c in copies {
    if wide || c === home { c.panel.orderFrontRegardless() } else { c.panel.orderOut(nil) }
  }
}

func perform(_ raw: Substring) {
  let parts = raw.split(separator: " ", maxSplits: 2).map(String.init)
  let rest = { (from: Int) in parts.count > from ? parts[from] : "" }
  switch parts.first {
  case "count":
    let fields = rest(2).components(separatedBy: "\t")
    count(Int(rest(1)) ?? 3, fields.last ?? "")
  case "badge":
    let fields = raw.dropFirst(6).split(separator: "\t", maxSplits: 1).map(String.init)
    name = fields.first ?? ""
    badge(fields.count == 2 ? fields[1] : "")
  case "ask": ask(raw.dropFirst(4).components(separatedBy: "\t"))
  case "phone": phoneGuide(raw)
  case "checks":
    checks = "✓ \(rest(1))" + (rest(2) == "0" ? "" : "   ✕ \(rest(2))")
    if phoneStage == nil && !wide {
      home.clock.stringValue = checks
      home.clock.textColor = rest(2) == "0" ? .secondaryLabelColor : .systemRed
    }
  case "step":
    if phoneStage == nil { badge(String(raw.dropFirst(5))) }
  case "hide": hide()
  case "show": show()
  case "done":
    let words = rest(2).components(separatedBy: "\t")
    guard words.count == 4 else { return }
    finished = true
    let kind = rest(1)
    let color: NSColor = kind == "pass" ? .systemGreen : kind == "fail" ? .systemRed : .systemGray
    let symbol = kind == "pass" ? "checkmark" : kind == "fail" ? "exclamationmark.triangle" : "forward.end"
    counting += 1
    wide = false
    if let stage = phoneStage {
      home.guide(stage, title: words[0], detail: words[3], symbol: symbol, color: color)
    } else {
      home = yours()
      home.badge(words[0], words[1], symbol: symbol, color: color, foot: words[2])
    }
    if !hidden { show() }
    DispatchQueue.main.asyncAfter(deadline: .now() + (kind == "fail" ? 6 : 3)) { exit(0) }
  default: break
  }
}

// Lines can arrive split across reads: only whole ones run.
var pending = Data()
FileHandle.standardInput.readabilityHandler = { input in
  let data = input.availableData
  if data.isEmpty { input.readabilityHandler = nil }
  DispatchQueue.main.async {
    if data.isEmpty {
      if !finished { exit(0) }
      return
    }
    pending.append(data)
    while let end = pending.firstIndex(of: 10) {
      let raw = String(decoding: pending[..<end], as: UTF8.self)
      pending.removeSubrange(...end)
      perform(raw[...])
    }
  }
}
DispatchQueue.main.async {
  print("ready " + (Locale.preferredLanguages.first ?? ""))
  fflush(stdout)
}
app.run()
