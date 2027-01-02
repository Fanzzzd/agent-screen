// Real pointer input for the end-to-end tests, posted at the HID level so it
// travels the same path as the user's. Every command puts the cursor back.
//
//   hid hover X Y [PNG X,Y,W,H] glide there, stay 0.5 s, capture the region while there
//   hid click X Y [--stay]     left click; --stay defers cursor restoration
//   hid scroll X Y STEPS       a trackpad gesture: began, STEPS changes, ended
//   hid wheel X Y TICKS        mouse wheel ticks, no phases
//   hid replay LOG FROM TO X Y replay scroll events recorded by `probe tap`
//   hid key CODE [FLAGS [PID]] press and release a key, the pointer untouched; with PID, only while that app is in front
//   hid type TEXT MS           type ASCII TEXT with real key codes, MS between characters
//   hid source [ID]            print the keyboard input source, or select ID
//   hid sweep X Y MS          press the left button there and drag around it for MS, then release; in a VM it only counts as a drag
//   hid where                  print the pointer's location "x y"
//   hid warp X Y               put the pointer there
//
// HID_STAY=1 leaves the pointer where a command took it.
import AppKit
import Carbon
import CoreGraphics
import Foundation

let args = CommandLine.arguments
if !["where", "source", "type", "key", "sweep"].contains(args[1]) {
  var guest: Int32 = 0
  var length = MemoryLayout.size(ofValue: guest)
  if sysctlbyname("kern.hv_vmm_present", &guest, &length, nil, 0) != 0 || guest != 0 {
    fputs("VM mouse input requires the virtual hardware mouse.\n", stderr)
    exit(1)
  }
}
let saved = CGEvent(source: nil)!.location

func post(_ type: CGEventType, _ p: CGPoint) {
  CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: p, mouseButton: .left)!.post(tap: .cghidEventTap)
}

/// Glide in small steps, as a hand would, so each window on the way sees the pointer.
func glide(to p: CGPoint) {
  for i in 1...20 {
    let t = Double(i) / 20
    post(.mouseMoved, CGPoint(x: saved.x + (p.x - saved.x) * t, y: saved.y + (p.y - saved.y) * t))
    usleep(10_000)
  }
  usleep(250_000)
}

func scrollEvent(_ p: CGPoint, continuous: Bool, phase: Int64, momentum: Int64, lines: Int32, points: Double) {
  let e = CGEvent(scrollWheelEvent2Source: nil, units: continuous ? .pixel : .line, wheelCount: 1, wheel1: lines, wheel2: 0, wheel3: 0)!
  e.location = p
  e.setIntegerValueField(.scrollWheelEventIsContinuous, value: continuous ? 1 : 0)
  e.setIntegerValueField(.scrollWheelEventScrollPhase, value: phase)
  e.setIntegerValueField(.scrollWheelEventMomentumPhase, value: momentum)
  if continuous { e.setDoubleValueField(.scrollWheelEventPointDeltaAxis1, value: points) }
  e.post(tap: .cghidEventTap)
}

func field(_ line: Substring, _ key: String) -> String {
  for part in line.split(separator: " ") where part.hasPrefix(key + "=") { return String(part.dropFirst(key.count + 1)) }
  return "0"
}

// key <keycode> [flags]: flags, as CGEventFlags' raw value, ride on both
// events, as a chord pressed with its modifiers held. With a PID, a key
// macOS would give to any other app is not pressed.
if args[1] == "sweep" {
  let x = Double(args[2])!, y = Double(args[3])!
  let until = Date() + Double(args[4])! / 1000
  post(.leftMouseDown, CGPoint(x: x, y: y))
  var step = 0.0
  while Date() < until {
    step += 0.3
    post(.leftMouseDragged, CGPoint(x: x + 20 * cos(step), y: y + 20 * sin(step)))
    usleep(30_000)
  }
  post(.leftMouseUp, CGPoint(x: x, y: y))
  CGWarpMouseCursorPosition(saved)
  exit(0)
}

if args[1] == "key" {
  let code = CGKeyCode(Int(args[2])!)
  let flags = args.count > 3 && args[3] != "0" ? CGEventFlags(rawValue: UInt64(args[3])!) : nil
  if args.count > 4 {
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
    guard front == pid_t(args[4])! else {
      fputs("app \(front) is in front, not \(args[4]): no key pressed\n", stderr)
      exit(1)
    }
  }
  for down in [true, false] {
    let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)!
    if let flags { event.flags = flags }
    event.post(tap: .cghidEventTap)
    if down { usleep(30_000) }
  }
  // A chord's modifiers stay set in the HID state until each modifier
  // key is released; left set, macOS reads them as held, the user's own
  // keys included. Shift, Control, Option, Command.
  if flags != nil {
    for modifier: CGKeyCode in [56, 59, 58, 55] {
      let clear = CGEvent(keyboardEventSource: nil, virtualKey: modifier, keyDown: false)!
      clear.type = .flagsChanged
      clear.flags = []
      clear.post(tap: .cghidEventTap)
      usleep(10_000)
    }
  }
  exit(0)
}

if args[1] == "type" {
  // US ANSI key codes, so the keys travel like real ones: the Viewer forwards codes.
  let plain = Array("asdfhgzxcv\u{0}bqweryt123465=97-80]ou[ip\u{0}lj'k;\\,/nm.")
  let shifted = Array("ASDFHGZXCV\u{0}BQWERYT!@#$^%+(&_*)}OU{IP\u{0}LJ\"K:|<?NM>")
  let pause = useconds_t((Int(args.count > 3 ? args[3] : "60") ?? 60) * 1000)
  func press(_ code: CGKeyCode, _ flags: CGEventFlags) {
    let shift = flags.contains(.maskShift)
    if shift { CGEvent(keyboardEventSource: nil, virtualKey: 56, keyDown: true)!.post(tap: .cghidEventTap); usleep(8_000) }
    defer { if shift { CGEvent(keyboardEventSource: nil, virtualKey: 56, keyDown: false)!.post(tap: .cghidEventTap) } }
    for down in [true, false] {
      let e = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)!
      e.flags = flags
      e.post(tap: .cghidEventTap)
      usleep(8_000)
    }
  }
  for ch in args[2] {
    if ch == " " { press(49, []) }
    else if ch == "\n" { press(36, []) }
    else if let i = plain.firstIndex(of: ch) { press(CGKeyCode(i), []) }
    else if let i = shifted.firstIndex(of: ch) { press(CGKeyCode(i), .maskShift) }
    usleep(pause)
  }
  exit(0)
}
if args[1] == "source" {
  // Print the keyboard input source, or select the one given.
  if args.count > 2 {
    let list = TISCreateInputSourceList([kTISPropertyInputSourceID: args[2]] as CFDictionary, false).takeRetainedValue() as! [TISInputSource]
    guard let source = list.first else { print("no input source \(args[2])"); exit(1) }
    TISSelectInputSource(source)
  } else {
    let source = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
    print(Unmanaged<CFString>.fromOpaque(TISGetInputSourceProperty(source, kTISPropertyInputSourceID)).takeUnretainedValue())
  }
  exit(0)
}
if args[1] == "where" {
  print(Int(saved.x), Int(saved.y))
  exit(0)
}
if args[1] == "warp" {
  let to = CGPoint(x: Double(args[2])!, y: Double(args[3])!)
  post(.mouseMoved, to)
  CGWarpMouseCursorPosition(to)
  exit(0)
}

// Local Mac only. Each step starts from WindowServer's live location. The
// independent expected path stays in Viewer points throughout the gesture.
if args[1] == "portal" || args[1] == "viewer" {
  struct Miss: Error, CustomStringConvertible { let description: String }
  let id = CGDirectDisplayID(args[2])!
  let display = CGDisplayBounds(id)
  let image = CGRect(x: Double(args[3])!, y: Double(args[4])!, width: Double(args[5])!, height: Double(args[6])!)
  let goal = CGPoint(x: Double(args[7])!, y: Double(args[8])!)
  let drag = args[9] == "drag"
  let pid = Int(args[10]) ?? 0
  func live() -> CGPoint { CGEvent(source: nil)!.location }
  func onDisplay(_ p: CGPoint) -> CGPoint {
    CGPoint(x: display.minX + (p.x - image.minX) * display.width / image.width,
            y: display.minY + (p.y - image.minY) * display.height / image.height)
  }
  var checks = 0
  var maxError = 0.0
  func verify(_ point: CGPoint, phase: String, tolerance: Double = 2.5) throws {
    let start = ProcessInfo.processInfo.systemUptime
    let deadline = args[1] == "viewer" ? 0.5 : 0.12
    while true {
      let seen = live()
      let error = hypot(seen.x - point.x, seen.y - point.y)
      let elapsed = ProcessInfo.processInfo.systemUptime - start
      if error <= tolerance {
        if elapsed > 0.12 { print("\(phase) step \(checks) waited \(Int(elapsed * 1000)) ms") }
        maxError = max(error, maxError)
        checks += 1
        return
      }
      if elapsed > deadline {
        throw Miss(description: "\(phase) step \(checks) expected \(point), got \(seen)")
      }
      usleep(2000)
    }
  }
  func relative(_ dx: Double, _ dy: Double, held: Bool, from: CGPoint? = nil) throws {
    let p = from ?? live()
    guard display.contains(live()) else { throw Miss(description: "lost display before step \(checks)") }
    // Quartz v2 event with a relative IOHID pointer and accelerated child.
    let kind: CGEventType = held ? .leftMouseDragged : .mouseMoved
    var data = Data([0, 0, 0, 2, 0, 1, 0x40, 0x37])
    withUnsafeBytes(of: kind.rawValue.bigEndian) { data.append(contentsOf: $0) }
    data.append(contentsOf: [0, 92, 0x10, 0x6d])
    data.append(Data(count: 24))
    func word(_ n: Int32) {
      withUnsafeBytes(of: n.littleEndian) { data.append(contentsOf: $0) }
    }
    word(2)
    for child: Int32 in [0, 1] {
      word(32); word(17); word(16 | (child << 16)); word(child)
      word(Int32(dx * 65536)); word(Int32(dy * 65536)); word(0); word(held ? 1 : 0)
    }
    guard let e = CGEvent(withDataAllocator: nil, data: data as CFData) else {
      throw Miss(description: "macOS cannot decode the relative pointer fixture")
    }
    e.timestamp = DispatchTime.now().uptimeNanoseconds
    e.location = CGPoint(x: p.x + dx, y: p.y + dy)
    e.setDoubleValueField(.mouseEventDeltaX, value: dx.rounded())
    e.setDoubleValueField(.mouseEventDeltaY, value: dy.rounded())
    e.post(tap: .cghidEventTap)
    usleep(16000)
  }
  func checkWindowEdges(_ window: CGWindowID) throws {
    var reached = Set<Int>()
    var grab: [String] = []
    func sample() throws {
      guard let row = (CGWindowListCopyWindowInfo(.optionIncludingWindow, window) as? [[String: Any]])?.first,
            let bounds = row[kCGWindowBounds as String] as? NSDictionary,
            let frame = CGRect(dictionaryRepresentation: bounds as CFDictionary) else {
        throw Miss(description: "lost dragged window")
      }
      let distances = [frame.minX - display.minX, frame.minY - display.minY,
                       display.maxX - frame.maxX, display.maxY - frame.maxY]
      for (side, distance) in distances.enumerated() {
        if distance < 0 {
          throw Miss(description: "window escaped at side \(side): \(frame), grab \(grab.suffix(40))")
        }
        if distance <= (side == 1 ? 55.0 : 2.0) { reached.insert(side) }
      }
      let p = live()
      let offset = "\(Int((frame.minX - p.x).rounded())),\(Int((frame.minY - p.y).rounded()))"
      if grab.last?.hasPrefix(offset) != true { grab.append("\(offset)@\(Int(distances[0]))") }
    }
    // A window held a few points from an edge sticks to it.
    func linger(_ x: Double) throws {
      for _ in 1...14 {
        try relative(x * image.width / display.width, 0, held: true)
        usleep(60000)
        try sample()
      }
    }
    for (x, y) in [(-1.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)] {
      for _ in 1...24 {
        try relative(x * image.width / 20, y * image.height / 20, held: true)
        try sample()
      }
      usleep(90000)
      try sample()
      if x < 0 && y < 0 {
        try linger(1)
        try linger(-1)
        try linger(1)
        for _ in 1...4 { try relative(-image.width / display.width, 0, held: true) }
        usleep(60000)
      }
    }
    print("grab \(grab)")
    if reached.count != 4 { throw Miss(description: "did not reach every edge: \(reached)") }
  }
  // A mouse moves the hardware pointer by unscaled points, so each click after
  // a sweep corrects it. The next packet reports that correction as travel.
  func clickBetweenSweeps(from start: CGPoint) throws {
    var point = start
    var hardware = live()
    func send(_ type: CGEventType, delta: Double = 0, stamp: UInt64? = nil) {
      let e = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: hardware, mouseButton: .left)!
      e.timestamp = stamp ?? DispatchTime.now().uptimeNanoseconds
      e.setDoubleValueField(.mouseEventDeltaX, value: delta.rounded())
      e.post(tap: .cghidEventTap)
      usleep(16000)
    }
    for sweep in 0..<8 {
      let goal = image.minX + image.width * (sweep % 2 == 0 ? 0.7 : 0.3)
      let step = (goal - point.x) / 12
      for _ in 1...12 {
        try relative(step, 0, held: false, from: hardware)
        hardware.x += step
        point.x += step
        try verify(onDisplay(point), phase: "sweep \(sweep)")
      }
      let old = hardware
      let pressed = DispatchTime.now().uptimeNanoseconds
      send(.leftMouseDown, stamp: pressed)
      usleep(40000)
      try verify(onDisplay(point), phase: "press \(sweep)")
      hardware = live()
      let correction = hardware.x - old.x
      if abs(correction) < 40 { throw Miss(description: "click \(sweep) made no correction to test: \(correction)") }
      // Stamped before the correction, or repeated after a drag reported it.
      let early = sweep % 4 < 2
      if !early { send(.leftMouseDragged, delta: correction) }
      send(.leftMouseUp, stamp: early ? pressed + 1 : nil)
      hardware.x += 1
      point.x += 1
      send(.mouseMoved, delta: hardware.x - old.x, stamp: early ? pressed + 2 : nil)
      try verify(onDisplay(point), phase: "\(early ? "early" : "repeated") correction \(Int(correction)) after click \(sweep)")
      hardware = live()
    }
    try relative(0, image.minY - 4 - point.y, held: false)
    try verify(CGPoint(x: point.x, y: image.minY - 4), phase: "exit")
    print("clicks between sweeps: \(checks) cursor checks, max error \(maxError) pt")
  }
  func runPortal() throws {
    if args[1] == "viewer" {
      guard image.contains(goal), !display.contains(saved) else {throw Miss(description:"unsafe Viewer press")}
      defer { post(.mouseMoved, saved) }
      let approach = CGPoint(x: goal.x + (goal.x < image.midX ? 12 : -12), y: goal.y)
      post(.mouseMoved, approach)
      usleep(90000)
      try verify(onDisplay(approach), phase: "Viewer entry")
      let dx = (goal.x - approach.x) / 4
      for step in 1...4 {
        try relative(dx, 0, held: false)
        let point = CGPoint(x: approach.x + Double(step) * dx, y: goal.y)
        try verify(onDisplay(point), phase: "Viewer approach", tolerance: 1)
      }
      guard display.contains(live()) else { throw Miss(description:"expected the Agent Display") }
      do {
        post(.leftMouseDown, live())
        defer { post(.leftMouseUp, live()) }
        usleep(60000)
        if args[9] == "edges" {
          try checkWindowEdges(CGWindowID(args[10])!)
        } else if let dx = Double(args[9]), let dy = Double(args[10]), dx != 0 || dy != 0 {
          for _ in 1...24 { try relative(dx / 24, dy / 24, held: true) }
        }
      }
      usleep(240000)
      let released = live()
      if display.contains(released) {
        let dy = (released.y - display.minY) * image.height / display.height
        try relative(0, -dy - 4, held: false)
        let x = image.minX + (released.x - display.minX) * image.width / display.width
        try verify(CGPoint(x: x, y: image.minY - 4), phase: "Viewer exit")
      }
      return
    }
    var point = CGPoint(x: image.minX + 8, y: goal.y)
    post(.mouseMoved, point)
    usleep(90000)
    try verify(onDisplay(point), phase: "entry")
    func move(_ end: CGPoint, steps: Int, held: Bool = false) throws {
      let start = point
      for i in 1...steps {
        let t = Double(i) / Double(steps)
        let f = t * t * (3 - 2 * t)
        let next = CGPoint(x: start.x + (end.x - start.x) * f, y: start.y + (end.y - start.y) * f)
        try relative(next.x - point.x, next.y - point.y, held: held)
        point = next
        try verify(onDisplay(next), phase: held ? "drag" : "move")
      }
    }
    // Quartz rounds every quarter-point delta to zero. A reader ignoring the
    // accelerated child misses the full four-point movement.
    for _ in 0..<16 {
      try relative(0.25, 0, held: false)
      point.x += 0.25
      try verify(onDisplay(point), phase: "subpixel")
    }
    if args[9] == "sweeps" { return try clickBetweenSweeps(from: point) }
    try move(goal, steps: 24)
    let p = live()
    var hit: AXUIElement?
    var owner: pid_t = 0
    guard AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(p.x), Float(p.y), &hit) == .success,
          let hit, AXUIElementGetPid(hit, &owner) == .success, owner == pid else {
      throw Miss(description: "refusing to press outside the test chat list at \(p)")
    }
    do {
      post(.leftMouseDown, p)
      // Replay a release still carrying the corresponding Viewer coordinates.
      defer { post(.leftMouseUp, args[9] == "close" ? goal : live()) }
      usleep(60000)
      let anchor = live()
      try relative(0.75, 0.25, held: true)
      point = CGPoint(x: goal.x + 0.75, y: goal.y + 0.25)
      try verify(anchor, phase: "click slop", tolerance: 0.25)
      if drag {
        try move(CGPoint(x: goal.x + 32, y: goal.y + 6), steps: 6, held: true)
        try move(CGPoint(x: goal.x - 12, y: goal.y - 4), steps: 7, held: true)
      }
    }
    usleep(180000)
    if !drag { point = goal }
    try verify(onDisplay(point), phase: "release")
    try move(CGPoint(x: point.x, y: image.minY + image.height * 0.08), steps: 15)
    let exit = CGPoint(x: point.x, y: image.minY - 4)
    try relative(0, exit.y - point.y, held: false)
    try verify(exit, phase: "exit")
    print("relative replay: \(checks) cursor checks, max error \(maxError) pt")
  }
  do { try runPortal() } catch {
    fputs("portal: \(error)\n", stderr)
    exit(1)
  }
  exit(0)
}

let p = CGPoint(x: Double(args[args[1] == "replay" ? 5 : 2])!, y: Double(args[args[1] == "replay" ? 6 : 3])!)
glide(to: p)
switch args[1] {
case "hover":
  usleep(500_000)
  if args.count > 5 {
    let capture = Process()
    capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    capture.arguments = ["-x", "-R", args[5], args[4]]
    try! capture.run(); capture.waitUntilExit()
  }
case "click":
  post(.leftMouseDown, p); usleep(40_000); post(.leftMouseUp, p); usleep(200_000)
case "scroll":
  let steps = Int(args[4])!
  scrollEvent(p, continuous: true, phase: 128, momentum: 0, lines: 0, points: 0)
  for i in 0..<steps {
    scrollEvent(p, continuous: true, phase: i == 0 ? 1 : 2, momentum: 0, lines: -3, points: -30)
    usleep(16_000)
  }
  scrollEvent(p, continuous: true, phase: 4, momentum: 0, lines: 0, points: 0)
  usleep(400_000)
case "wheel":
  for _ in 0..<Int(args[4])! {
    scrollEvent(p, continuous: false, phase: 0, momentum: 0, lines: -3, points: 0)
    usleep(60_000)
  }
  usleep(400_000)
case "replay":
  let from = Double(args[3])!, to = Double(args[4])!
  var last: Double? = nil
  for line in try! String(contentsOfFile: args[2], encoding: .utf8).split(separator: "\n") where line.contains("type=22") {
    let t = Double(line.split(separator: " ")[0])!
    if t < from || t > to { continue }
    if let l = last { usleep(useconds_t(max(0, t - l) * 1_000_000)) }
    last = t
    scrollEvent(p, continuous: field(line, "cont") == "1", phase: Int64(field(line, "phase"))!,
                momentum: Int64(field(line, "mom"))!, lines: Int32(field(line, "d1"))!, points: Double(field(line, "pd1"))!)
  }
  usleep(400_000)
default:
  print("unknown command \(args[1])"); exit(2)
}
if ProcessInfo.processInfo.environment["HID_STAY"] != "1" && !args.contains("--stay") {
  post(.mouseMoved, saved)
  CGWarpMouseCursorPosition(saved)
}
