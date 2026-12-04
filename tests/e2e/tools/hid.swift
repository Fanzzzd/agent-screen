// Real pointer input for the end-to-end tests, posted at the HID level so it
// travels the same path as the user's. Every command puts the cursor back.
//
//   hid hover X Y [PNG X,Y,W,H] glide there, stay 0.5 s, capture the region while there
//   hid click X Y [--stay]     left click; --stay defers cursor restoration
//   hid scroll X Y STEPS       a trackpad gesture: began, STEPS changes, ended
//   hid wheel X Y TICKS        mouse wheel ticks, no phases
//   hid replay LOG FROM TO X Y replay scroll events recorded by `probe tap`
//   hid key CODE [FLAGS]       press and release a key, the pointer untouched
//   hid type TEXT MS           type ASCII TEXT with real key codes, MS between characters
//   hid source [ID]            print the keyboard input source, or select ID
//   hid where                  print the pointer's location "x y"
//   hid warp X Y               put the pointer there
//   hid at                     print the pointer's location "x y", with fractions
//   hid press | release        left button down or up where the pointer is
//   hid nudge DX DY N MS [drag] [from X Y]
//                              N moves of DX,DY each, MS apart, as a mouse sends
//                              them: at the cursor's own place with the delta in
//                              the event. With `from`, at absolute places from
//                              X,Y on instead, as a remote control posts them.
//                              `drag` holds the left button meanwhile.
//
// HID_STAY=1 leaves the pointer where a command took it.
import Carbon
import CoreGraphics
import Foundation

let args = CommandLine.arguments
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
// events, as a chord pressed with its modifiers held.
if args[1] == "key" {
  let code = CGKeyCode(Int(args[2])!)
  let flags = args.count > 3 ? CGEventFlags(rawValue: UInt64(args[3])!) : nil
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
if args[1] == "at" {
  print(saved.x, saved.y)
  exit(0)
}
if args[1] == "press" || args[1] == "release" {
  let here = CGEvent(source: nil)!.location
  post(args[1] == "press" ? .leftMouseDown : .leftMouseUp, here)
  usleep(30_000)
  exit(0)
}
if args[1] == "nudge" {
  let dx = Double(args[2])!, dy = Double(args[3])!
  let steps = Int(args[4])!, pause = useconds_t(Int(args[5])! * 1000)
  let drag = args.contains("drag")
  var from: CGPoint? = nil
  if let i = args.firstIndex(of: "from"), args.count > i + 2 {
    from = CGPoint(x: Double(args[i + 1])!, y: Double(args[i + 2])!)
  }
  for i in 1...steps {
    let at = from.map { CGPoint(x: $0.x + dx * Double(i), y: $0.y + dy * Double(i)) } ?? CGEvent(source: nil)!.location
    let e = CGEvent(mouseEventSource: nil, mouseType: drag ? .leftMouseDragged : .mouseMoved, mouseCursorPosition: at, mouseButton: .left)!
    e.setIntegerValueField(.mouseEventDeltaX, value: Int64(dx.rounded()))
    e.setIntegerValueField(.mouseEventDeltaY, value: Int64(dy.rounded()))
    e.setDoubleValueField(.mouseEventDeltaX, value: dx)
    e.setDoubleValueField(.mouseEventDeltaY, value: dy)
    e.post(tap: .cghidEventTap)
    usleep(pause)
  }
  usleep(100_000)
  exit(0)
}
if args[1] == "warp" {
  let to = CGPoint(x: Double(args[2])!, y: Double(args[3])!)
  post(.mouseMoved, to)
  CGWarpMouseCursorPosition(to)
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
