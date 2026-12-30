// Read-only lookups for the end-to-end tests.
//
//   probe windows PID         on-screen windows of PID as JSON lines
//   probe axwindows PID       accessibility window IDs, including minimized windows, as JSON
//   probe allwindows PID      as windows, with windows not on screen too
//   probe hideloop PID S      hide PID whenever it shows, every 20 ms for S seconds
//   probe unhide PID          unhide PID without activating it; "shown" once it isn't hidden
//   probe displays            how many Agent Screen virtual displays are active
//   probe bounds ID           display ID's global bounds in points
//   probe closet              AeroSpace's closet display's global bounds, or nothing
//   probe touched           what the user first did with the mouse or keyboard from now on, once they do; 1 when it can't watch
//   probe topology            the online and active displays, the lid and the session as one JSON line; null for what macOS doesn't say
//   probe locked              1 while the screen is locked, else 0
//   probe pixel PNG X Y       the average color of a 5x5 square, "r g b" 0-255
//   probe span PNG Y R G B    first and last x in row Y within 40 of the color, or nothing
//   probe strip PNG ROWS      pixels in the top ROWS rows farther than 40 from the top-left one
//   probe cancelmenu X Y      close the menu at global point X Y through accessibility
//   probe front               the front app's name
//   probe frontpid            the front app's pid
//   probe focused PID         the window number of PID's focused window, as Accessibility names it, or 0
//   probe close PID ID        press the close button of PID's window ID through accessibility: "closed", "refused" or "no window"
//   probe openmenus PID       each title of PID's menu bar whose menu is open, "title x y w h" per line
//   probe openmenu PID TITLE DISPLAY S opens TITLE's menu in PID's menu bar once PID was in front for 0.3 s, within S seconds: "opened" once DISPLAY shows it, then "closed" when it goes, within S seconds more; exits 1 with why, also if it opens again within 300 ms
//   probe fronts SECONDS      the front app now and at each change for SECONDS, notified or polled every 10 ms, "epoch-ms pid name" per line
//   probe frontsources S [PID] the front app as AppKit notices, NSWorkspace, LaunchServices and WindowServer name it, polled every 5 ms for S seconds: "epoch-ms note|ns|ls|ws pid name" at each change of each; with PID, also "epoch-ms key window" as PID's focused window changes
//   probe above PID SECONDS   every 10 ms for SECONDS, whether PID's top window on the main screen is above the front app's there: "epoch-ms above|below|apart" at each change
//   probe main                the main display's size in points, "w h"
//   probe tap SECONDS OUT     record scroll events at the HID level, listen only
//   probe bounds ID           a display's frame in global points, "x y w h"
//   probe units               every online display's unit number, "id unit" per line
//   probe picture ID          the file display ID shows as its desktop picture, as macOS keeps it, or nothing
//   probe reconfigurations S  how many display reconfigurations begin within S seconds
//   probe differ PNG PNG      mean RGB difference of two images, 0-255, below the menu bar
//   probe video FILE          a video's duration in seconds and its frame size, "s w h"
//   probe source              the current keyboard input source's id
//   probe screens             each screen's frame and the part below its menu bar and beside its Dock, in global points from the top left, "x y w h vx vy vw vh" per line
//   probe opaque PNG X Y W H  the share of nearly opaque pixels in a rect of a capture, in image pixels from its top left, 0-1
import AVFoundation
import AppKit
import Carbon
import CoreGraphics
import Foundation
import IOKit
import ImageIO

// The window number of an accessibility window element (HIServices, private).
@_silgen_name("_AXUIElementGetWindow")
func _AXUIElementGetWindow(_ element: AXUIElement, _ window: UnsafeMutablePointer<CGWindowID>) -> AXError

// Top-level globals start in order, so this one comes before any use.
var reconfigurations = Set<Int>()
func reconfigurationBegun(_ slot: Int) { reconfigurations.insert(slot) }

let args = CommandLine.arguments
let tapStart = Date()
var tapOut: FileHandle?
switch args[1] {
case "popup":
  let display = CGDisplayBounds(CGDirectDisplayID(args[2])!)
  let anchor = CGPoint(x: display.minX + Double(args[3])!, y: display.minY + Double(args[4])!)
  // AppKit sends menuWillOpen before WindowServer maps the popup over its button.
  for _ in 0..<15 {
    guard let list = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String: Any]] else {
      fputs("Could not read the window list while looking for the popup.\n", stderr)
      exit(1)
    }
    for row in list where row[kCGWindowLayer as String] as? Int == 101 {
      guard let bounds = row[kCGWindowBounds as String] as? NSDictionary,
            let frame = CGRect(dictionaryRepresentation: bounds as CFDictionary),
            frame.contains(anchor) else { continue }
      print([frame.minX - display.minX, frame.minY - display.minY, frame.width, frame.height])
      exit(0)
    }
    usleep(50000)
  }
case "axwindows":
  let app = AXUIElementCreateApplication(pid_t(args[2])!)
  var value: CFTypeRef?
  guard AXUIElementCopyAttributeValue(app, "AXWindows" as CFString, &value) == .success,
    let windows = value as? [AXUIElement]
  else { exit(1) }
  var ids: [CGWindowID] = []
  for window in windows {
    var id: CGWindowID = 0
    guard _AXUIElementGetWindow(window, &id) == .success, id != 0 else { exit(1) }
    ids.append(id)
  }
  print(String(decoding: try JSONEncoder().encode(ids), as: UTF8.self))
case "windows":
  let pid = Int32(args[2])!
  let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String: Any]]
  for w in list where (w[kCGWindowOwnerPID as String] as? Int32) == pid {
    let b = w[kCGWindowBounds as String] as! [String: Double]
    print("{\"id\":\(w[kCGWindowNumber as String] as! Int),\"layer\":\(w[kCGWindowLayer as String] as! Int),\"x\":\(b["X"]!),\"y\":\(b["Y"]!),\"width\":\(b["Width"]!),\"height\":\(b["Height"]!)}")
  }
case "hideloop":
  // Hide PID every 20 ms for SECONDS whenever it shows, from before it
  // checks in, as an app the user hid: its windows never draw.
  let pid = pid_t(args[2])!
  let end = Date(timeIntervalSinceNow: Double(args[3])!)
  while Date() < end {
    if let app = NSRunningApplication(processIdentifier: pid), !app.isHidden { app.hide() }
    RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.02))
  }
case "unhide":
  // As the user showing a hidden app again from the Dock's menu, without
  // bringing it to the front.
  let pid = pid_t(args[2])!
  let app = NSRunningApplication(processIdentifier: pid)
  // An app just let go of being hidden may ignore the first unhide: ask
  // again until it shows, for up to 3 s.
  let end = Date(timeIntervalSinceNow: 3)
  var asked = Date.distantPast
  while Date() < end, app?.isHidden == true {
    if Date().timeIntervalSince(asked) > 0.25 {
      _ = app?.unhide()
      asked = Date()
    }
    RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.02))
  }
  print(app?.isHidden == false ? "shown" : "hidden")
case "allwindows":
  // As windows, with the windows not on screen too, as a hidden app's.
  let pid = Int32(args[2])!
  let list = CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as! [[String: Any]]
  for w in list where (w[kCGWindowOwnerPID as String] as? Int32) == pid {
    let b = w[kCGWindowBounds as String] as! [String: Double]
    print("{\"id\":\(w[kCGWindowNumber as String] as! Int),\"layer\":\(w[kCGWindowLayer as String] as! Int),\"x\":\(b["X"]!),\"y\":\(b["Y"]!),\"width\":\(b["Width"]!),\"height\":\(b["Height"]!)}")
  }
case "displays":
  var ids = [CGDirectDisplayID](repeating: 0, count: 32); var n: UInt32 = 0
  CGGetActiveDisplayList(32, &ids, &n)
  print(ids[0..<Int(n)].filter { CGDisplayVendorNumber($0) == 0x5353 }.count)
case "agentids":
  // The ids of the active Agent Screen displays, one per line.
  var ids = [CGDirectDisplayID](repeating: 0, count: 32); var n: UInt32 = 0
  CGGetActiveDisplayList(32, &ids, &n)
  for id in ids[0..<Int(n)] where CGDisplayVendorNumber(id) == 0x5353 { print(id) }
case "bounds":
  // The global bounds of display ID, in points: x y width height.
  let b = CGDisplayBounds(CGDirectDisplayID(UInt32(args[2])!))
  print("\(b.origin.x) \(b.origin.y) \(b.size.width) \(b.size.height)")
case "closet":
  // AeroSpace's closet display (vendor 0x4145, model 1), in global points:
  // x y width height, or nothing when it isn't online.
  var ids = [CGDirectDisplayID](repeating: 0, count: 64)
  var count: UInt32 = 0
  CGGetOnlineDisplayList(64, &ids, &count)
  for id in ids.prefix(Int(count)) where CGDisplayVendorNumber(id) == 0x4145 && CGDisplayModelNumber(id) == 1 {
    let b = CGDisplayBounds(id)
    print("\(b.origin.x) \(b.origin.y) \(b.size.width) \(b.size.height)")
    break
  }
case "touched":
  // Waits for the user's mouse or keyboard, says what they did and exits.
  // An event a process posted names it; a device's, or Universal Control's
  // from another Mac, names none. Exits with 1 when it can't watch.
  let watched: [CGEventType] = [
    .leftMouseDown, .rightMouseDown, .otherMouseDown, .mouseMoved, .leftMouseDragged,
    .scrollWheel, .keyDown, .flagsChanged,
  ]
  guard let tap = CGEvent.tapCreate(
    tap: .cghidEventTap, place: .headInsertEventTap, options: .listenOnly,
    eventsOfInterest: watched.reduce(0) { $0 | (1 << CGEventMask($1.rawValue)) },
    callback: { _, type, event, moved in
      guard event.getIntegerValueField(.eventSourceUnixProcessID) == 0 else {
        return Unmanaged.passUnretained(event)
      }
      // A finger resting on a trackpad still reports a point or two. Only
      // the device's own travel counts: a script moves the pointer too.
      let travel = moved!.assumingMemoryBound(to: CGPoint.self)
      travel.pointee.x += event.getDoubleValueField(.mouseEventDeltaX)
      travel.pointee.y += event.getDoubleValueField(.mouseEventDeltaY)
      if type != .mouseMoved || hypot(travel.pointee.x, travel.pointee.y) > 4 {
        print("event type \(type.rawValue) at \(Int(event.location.x)),\(Int(event.location.y))")
        exit(0)
      }
      return Unmanaged.passUnretained(event)
    }, userInfo: {
      let kept = UnsafeMutablePointer<CGPoint>.allocate(capacity: 1)
      kept.initialize(to: .zero)
      return UnsafeMutableRawPointer(kept)
    }())
  else { exit(1) }
  CFRunLoopAddSource(CFRunLoopGetMain(), CFMachPortCreateRunLoopSource(nil, tap, 0), .commonModes)
  DispatchQueue.global().async {
    _ = FileHandle.standardInput.readDataToEndOfFile()
    exit(0)
  }
  CFRunLoopRun()
case "topology":
  func ids(_ list: (UInt32, UnsafeMutablePointer<CGDirectDisplayID>, UnsafeMutablePointer<UInt32>) -> CGError) -> [CGDirectDisplayID]? {
    var ids = [CGDirectDisplayID](repeating: 0, count: 64); var n: UInt32 = 0
    guard list(64, &ids, &n) == .success, n < 64 else { return nil }
    return Array(ids.prefix(Int(n)))
  }
  let online = ids { CGGetOnlineDisplayList($0, $1, $2) }
  let active = ids { CGGetActiveDisplayList($0, $1, $2) }
  let power = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOPMrootDomain"))
  let lid = IORegistryEntryCreateCFProperty(power, "AppleClamshellState" as CFString, nil, 0)?.takeRetainedValue() as? Bool
  let session = CGSessionCopyCurrentDictionary() as? [String: Any]
  let facts: [String: Any] = [
    "online": online?.map { [
      "id": $0, "vendor": CGDisplayVendorNumber($0), "model": CGDisplayModelNumber($0), "asleep": CGDisplayIsAsleep($0) != 0,
    ] as [String: Any] } ?? NSNull(),
    "active": active ?? NSNull(),
    "lid_closed": lid ?? NSNull(),
    "locked": session?["CGSSessionScreenIsLocked"] as? Bool ?? false,
    "console": session?["kCGSSessionOnConsoleKey"] as? Bool ?? false,
  ]
  print(String(data: try! JSONSerialization.data(withJSONObject: facts), encoding: .utf8)!)
case "locked":
  let session = CGSessionCopyCurrentDictionary() as? [String: Any] ?? [:]
  print((session["CGSSessionScreenIsLocked"] as? Bool ?? false) ? 1 : 0)
case "pixel":
  let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, nil)!
  let image = CGImageSourceCreateImageAtIndex(source, 0, nil)!
  let (x, y) = (Int(Double(args[3])!), Int(Double(args[4])!))
  let ctx = CGContext(data: nil, width: 5, height: 5, bitsPerComponent: 8, bytesPerRow: 20, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
  ctx.draw(image, in: CGRect(x: -x + 2, y: -(image.height - y) + 3, width: image.width, height: image.height))
  let px = ctx.data!.assumingMemoryBound(to: UInt8.self)
  var sum = [0, 0, 0]
  for i in 0..<25 { for c in 0..<3 { sum[c] += Int(px[i * 4 + c]) } }
  print(sum.map { $0 / 25 }.map(String.init).joined(separator: " "))
case "reconfigurations":
  // Display reconfigurations over SECONDS: one per configuration WindowServer
  // begins, whichever displays it touches.
  _ = NSApplication.shared
  CGDisplayRegisterReconfigurationCallback({ _, flags, _ in
    if flags.contains(.beginConfigurationFlag) {
      // Callbacks of one configuration arrive within a few milliseconds.
      reconfigurationBegun(Int(Date().timeIntervalSince1970 * 20))
    }
  }, nil)
  // Callbacks come only through the app's event loop.
  DispatchQueue.main.asyncAfter(deadline: .now() + Double(args[2])!) {
    print(reconfigurations.count)
    exit(0)
  }
  NSApplication.shared.run()
case "picture":
  // What NSWorkspace says display ID wears, read in this process: macOS
  // keeps the setting, not the app that set it.
  let id = UInt32(args[2])!
  let key = NSDeviceDescriptionKey("NSScreenNumber")
  if let screen = NSScreen.screens.first(where: { ($0.deviceDescription[key] as? NSNumber)?.uint32Value == id }),
     let url = NSWorkspace.shared.desktopImageURL(for: screen) {
    print(url.path)
  }
case "units":
  // Every online display, the closet included: "id unit" per line.
  var ids = [CGDirectDisplayID](repeating: 0, count: 32)
  var count: UInt32 = 0
  CGGetOnlineDisplayList(32, &ids, &count)
  for id in ids[0..<Int(count)] { print("\(id) \(CGDisplayUnitNumber(id))") }
case "source":
  let source = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
  print(Unmanaged<CFString>.fromOpaque(TISGetInputSourceProperty(source, kTISPropertyInputSourceID)).takeUnretainedValue())
case "video":
  // A video's duration and frame size, read synchronously from the file.
  let asset = AVURLAsset(url: URL(fileURLWithPath: args[2]))
  let duration = CMTimeGetSeconds(asset.duration)
  let size = asset.tracks(withMediaType: .video).first?.naturalSize ?? .zero
  print(String(format: "%.2f %d %d", duration, Int(size.width), Int(size.height)))
case "differ":
  // Mean RGB difference, 0 to 255, of two images scaled to 64 × 40,
  // leaving out the top 6%: a menu bar there differs between captures.
  func grid(_ path: String) -> [UInt8] {
    let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil)!
    let image = CGImageSourceCreateImageAtIndex(source, 0, nil)!
    let ctx = CGContext(data: nil, width: 64, height: 40, bitsPerComponent: 8, bytesPerRow: 256, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    ctx.interpolationQuality = .medium
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: 64, height: 40))
    // Rows run top down in memory.
    return Array(UnsafeBufferPointer(start: ctx.data!.assumingMemoryBound(to: UInt8.self), count: 64 * 40 * 4)[(64 * 3 * 4)...])
  }
  let (a, b) = (grid(args[2]), grid(args[3]))
  var total = 0, count = 0
  for i in 0..<a.count where i % 4 != 3 { total += abs(Int(a[i]) - Int(b[i])); count += 1 }
  print(total / count)
case "span":
  let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, nil)!
  let image = CGImageSourceCreateImageAtIndex(source, 0, nil)!
  let y = Int(Double(args[3])!)
  let want = args[4...6].map { Int($0)! }
  let ctx = CGContext(data: nil, width: image.width, height: 1, bitsPerComponent: 8, bytesPerRow: image.width * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
  ctx.draw(image, in: CGRect(x: 0, y: -(image.height - y - 1), width: image.width, height: image.height))
  let px = ctx.data!.assumingMemoryBound(to: UInt8.self)
  let hits = (0..<image.width).filter { x in (0..<3).allSatisfy { abs(Int(px[x * 4 + $0]) - want[$0]) <= 40 } }
  if let first = hits.first, let last = hits.last { print(first, last) }
case "strip":
  // Pixels of the top rows unlike the corner's color: the menu bar strip of
  // an agent screenshot is one flat color unless something leaks into it.
  let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, nil)!
  let image = CGImageSourceCreateImageAtIndex(source, 0, nil)!
  let rows = min(Int(args[3])!, image.height)
  let ctx = CGContext(data: nil, width: image.width, height: rows, bitsPerComponent: 8, bytesPerRow: image.width * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
  ctx.draw(image, in: CGRect(x: 0, y: -(image.height - rows), width: image.width, height: image.height))
  let px = ctx.data!.assumingMemoryBound(to: UInt8.self)
  let corner = (0..<3).map { Int(px[$0]) }
  var unlike = 0
  for i in 0..<(image.width * rows) where (0..<3).contains(where: { abs(Int(px[i * 4 + $0]) - corner[$0]) > 40 }) { unlike += 1 }
  print(unlike)
case "main":
  let b = CGDisplayBounds(CGMainDisplayID())
  print(Int(b.width), Int(b.height))
case "cancelmenu":
  // Close the menu at global point X Y through accessibility, as the user's
  // click elsewhere closes it, without touching the pointer or keyboard.
  var hit: AXUIElement?
  AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(args[2])!, Float(args[3])!, &hit)
  func role(_ e: AXUIElement) -> String {
    var v: CFTypeRef?
    AXUIElementCopyAttributeValue(e, "AXRole" as CFString, &v)
    return (v as? String) ?? ""
  }
  var menu = hit
  while let m = menu, role(m) != "AXMenu" {
    var parent: CFTypeRef?
    AXUIElementCopyAttributeValue(m, "AXParent" as CFString, &parent)
    menu = parent.map { $0 as! AXUIElement }
  }
  if let m = menu {
    print(AXUIElementPerformAction(m, "AXCancel" as CFString) == .success ? "closed" : "refused")
  } else {
    print("no menu")
  }
case "front":
  print(NSWorkspace.shared.frontmostApplication?.localizedName ?? "")
case "frontpid":
  print(NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0)
case "close":
  // Only the window named: a test closes the one it opened in an app the
  // user also works in, and never theirs.
  var windows: CFTypeRef?
  let app = AXUIElementCreateApplication(pid_t(args[2])!)
  let wanted = CGWindowID(args[3])!
  AXUIElementCopyAttributeValue(app, "AXWindows" as CFString, &windows)
  var said = "no window"
  for window in (windows as? [AXUIElement]) ?? [] {
    var number: CGWindowID = 0
    guard _AXUIElementGetWindow(window, &number) == .success, number == wanted else { continue }
    var button: CFTypeRef?
    said = "refused"
    if AXUIElementCopyAttributeValue(window, "AXCloseButton" as CFString, &button) == .success,
      let button, AXUIElementPerformAction(button as! AXUIElement, "AXPress" as CFString) == .success
    {
      said = "closed"
    }
  }
  print(said)
case "focused":
  var focused: CFTypeRef?
  var number: CGWindowID = 0
  let app = AXUIElementCreateApplication(pid_t(args[2])!)
  AXUIElementSetMessagingTimeout(app, 0.5)
  if AXUIElementCopyAttributeValue(app, "AXFocusedWindow" as CFString, &focused) == .success,
    let window = focused
  {
    _ = _AXUIElementGetWindow(window as! AXUIElement, &number)
  }
  print(number)
case "mainwindow":
  // The app's main window, as Accessibility names it, 0 for none.
  var main: CFTypeRef?
  var number: CGWindowID = 0
  let app = AXUIElementCreateApplication(pid_t(args[2])!)
  AXUIElementSetMessagingTimeout(app, 0.5)
  if AXUIElementCopyAttributeValue(app, "AXMainWindow" as CFString, &main) == .success,
    let window = main
  {
    _ = _AXUIElementGetWindow(window as! AXUIElement, &number)
  }
  print(number)
case "openmenus":
  func value(_ e: AXUIElement, _ name: String) -> CFTypeRef? {
    var v: CFTypeRef?
    AXUIElementCopyAttributeValue(e, name as CFString, &v)
    return v
  }
  let app = AXUIElementCreateApplication(pid_t(args[2])!)
  if let bar = value(app, "AXMenuBar") {
    for title in (value(bar as! AXUIElement, "AXChildren") as? [AXUIElement]) ?? [] {
      for menu in (value(title, "AXChildren") as? [AXUIElement]) ?? [] {
        var origin = CGPoint.zero, size = CGSize.zero
        if let p = value(menu, "AXPosition") { AXValueGetValue(p as! AXValue, .cgPoint, &origin) }
        if let s = value(menu, "AXSize") { AXValueGetValue(s as! AXValue, .cgSize, &size) }
        if size.width > 0 && size.height > 0 {
          print((value(title, "AXTitle") as? String) ?? "", origin.x, origin.y, size.width, size.height)
        }
      }
    }
  }
case "openmenu":
  let app = AXUIElementCreateApplication(pid_t(args[2])!)
  let display = CGDisplayBounds(CGDirectDisplayID(args[4])!)
  let until = Date().addingTimeInterval(Double(args[5])!)
  func read(_ e: AXUIElement, _ name: String) -> CFTypeRef? {
    var v: CFTypeRef?
    AXUIElementCopyAttributeValue(e, name as CFString, &v)
    return v
  }
  // The open menu's frame. A closed one has no size.
  func shown(_ title: AXUIElement) -> CGRect? {
    guard let menu = (read(title, "AXChildren") as? [AXUIElement])?.first,
      let p = read(menu, "AXPosition"), let s = read(menu, "AXSize")
    else { return nil }
    var origin = CGPoint.zero, size = CGSize.zero
    AXValueGetValue(p as! AXValue, .cgPoint, &origin)
    AXValueGetValue(s as! AXValue, .cgSize, &size)
    return size.width > 10 && size.height > 10 ? CGRect(origin: origin, size: size) : nil
  }
  func title() -> AXUIElement? {
    guard let bar = read(app, "AXMenuBar") else { return nil }
    let titles = (read(bar as! AXUIElement, "AXChildren") as? [AXUIElement]) ?? []
    return titles.first { read($0, "AXTitle") as? String == args[3] }
  }
  // The menu stays open until something closes it, and stays closed after.
  func watchClose() -> Never {
    let watched = Date()
    // A title that isn't there is a menu bar the app rebuilds right now.
    while title().map({ shown($0) != nil }) ?? true {
      if Date().timeIntervalSince(watched) > Double(args[5])! {
        print("the menu stayed open")
        exit(1)
      }
      usleep(2000)
    }
    let closed = Date()
    while Date().timeIntervalSince(closed) < 0.3 {
      if title().flatMap(shown) != nil {
        print("the menu closed and opened again")
        exit(1)
      }
      usleep(2000)
    }
    print("closed")
    exit(0)
  }
  // An app that swaps its menus as it comes to the front has done so by then.
  var front: Date?
  while Date() < until {
    guard read(app, "AXFrontmost") as? Bool == true, let target = title() else {
      front = nil
      usleep(2000)
      continue
    }
    let since = front ?? Date()
    front = since
    guard Date().timeIntervalSince(since) > 0.3 else {
      usleep(2000)
      continue
    }
    if let frame = shown(target) {
      print("already open at", frame)
      exit(1)
    }
    // The press may answer only once the menu closes, so a timeout counts
    // as sent and the frame decides.
    AXUIElementSetMessagingTimeout(target, 0.05)
    let pressed = AXUIElementPerformAction(target, "AXPress" as CFString)
    guard pressed == .success || pressed == .cannotComplete else {
      print("AXPress failed", pressed.rawValue)
      exit(1)
    }
    let asked = Date()
    while Date().timeIntervalSince(asked) < 1 {
      if let frame = title().flatMap(shown) {
        guard display.contains(frame) else {
          print("opened off the display at", frame)
          exit(1)
        }
        print("opened")
        fflush(stdout)
        watchClose()
      }
      usleep(5000)
    }
    print("the menu never opened")
    exit(1)
  }
  print("never in front")
  exit(1)
case "fronts":
  // Each activation as it is notified, and the front app polled every
  // 10 ms, so a change the notifications miss still shows.
  var last: pid_t? = nil
  let say = { (app: NSRunningApplication?) in
    let pid = app?.processIdentifier ?? 0
    if pid == last { return }
    last = pid
    print(Int(Date().timeIntervalSince1970 * 1000), pid, app?.localizedName ?? "")
    fflush(stdout)
  }
  say(NSWorkspace.shared.frontmostApplication)
  NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { note in
    say(note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)
  }
  Timer.scheduledTimer(withTimeInterval: 0.01, repeats: true) { _ in say(NSWorkspace.shared.frontmostApplication) }
  RunLoop.main.run(until: Date(timeIntervalSinceNow: Double(args[2])!))
case "frontsources":
  // The front app as four sources name it, each at its own changes:
  // "note" AppKit's activation notices, "ns" NSWorkspace polled, "ls"
  // LaunchServices asked directly (as `lsappinfo front`), "ws"
  // WindowServer's front process. Polled every 5 ms.
  typealias FrontFn = @convention(c) (Int32) -> Unmanaged<CFTypeRef>?
  typealias InfoFn = @convention(c) (Int32, CFTypeRef, CFString) -> Unmanaged<CFTypeRef>?
  typealias PSNFn = @convention(c) (UnsafeMutablePointer<UInt32>) -> Int32
  typealias PIDFn = @convention(c) (UnsafePointer<UInt32>, UnsafeMutablePointer<pid_t>) -> Int32
  let ls = dlopen("/System/Library/Frameworks/CoreServices.framework/CoreServices", RTLD_LAZY)
  let sky = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY)
  let lsFront = dlsym(ls, "_LSCopyFrontApplication").map { unsafeBitCast($0, to: FrontFn.self) }
  let lsInfo = dlsym(ls, "_LSCopyApplicationInformationItem").map { unsafeBitCast($0, to: InfoFn.self) }
  let pidKey = dlsym(ls, "_kLSPIDKey").map { $0.assumingMemoryBound(to: CFString.self).pointee }
  let wsFront = dlsym(sky, "_SLPSGetFrontProcess").map { unsafeBitCast($0, to: PSNFn.self) }
  let psnPid = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "GetProcessPID").map { unsafeBitCast($0, to: PIDFn.self) }
  // With a PID, also "key": the window number of its focused window, as
  // Accessibility names it, in place of the name.
  let watched = args.count > 3 ? AXUIElementCreateApplication(pid_t(args[3])!) : nil
  if let watched { AXUIElementSetMessagingTimeout(watched, 0.1) }
  var lastKey: CGWindowID? = nil
  let keyWindow = { (number: CGWindowID) in
    if number == lastKey { return }
    lastKey = number
    print(Int(Date().timeIntervalSince1970 * 1000), "key", number)
    fflush(stdout)
  }
  var lastBy: [String: pid_t] = [:]
  let note = { (source: String, pid: pid_t) in
    if lastBy[source] == pid { return }
    lastBy[source] = pid
    let name = NSRunningApplication(processIdentifier: pid)?.localizedName ?? ""
    print(Int(Date().timeIntervalSince1970 * 1000), source, pid, name)
    fflush(stdout)
  }
  let sample = {
    note("ns", NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0)
    if let lsFront, let lsInfo, let pidKey, let asn = lsFront(-2)?.takeRetainedValue(),
       let n = lsInfo(-2, asn, pidKey)?.takeRetainedValue() as? NSNumber {
      note("ls", n.int32Value)
    }
    if let wsFront, let psnPid {
      var psn: [UInt32] = [0, 0]
      var pid: pid_t = 0
      if wsFront(&psn) == 0, psnPid(psn, &pid) == 0 { note("ws", pid) }
    }
    if let watched {
      var focused: CFTypeRef?
      var number: CGWindowID = 0
      if AXUIElementCopyAttributeValue(watched, "AXFocusedWindow" as CFString, &focused) == .success,
        let window = focused
      {
        _ = _AXUIElementGetWindow(window as! AXUIElement, &number)
      }
      keyWindow(number)
    }
  }
  sample()
  NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { n in
    note("note", (n.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.processIdentifier ?? 0)
  }
  Timer.scheduledTimer(withTimeInterval: 0.005, repeats: true) { _ in sample() }
  RunLoop.main.run(until: Date(timeIntervalSinceNow: Double(args[2])!))
case "above":
  // Window order on the main screen, front to back: PID's topmost normal
  // window against the front app's, while another app is in front.
  let pid = pid_t(args[2])!
  let end = Date(timeIntervalSinceNow: Double(args[3])!)
  let main = CGDisplayBounds(CGMainDisplayID())
  var last = ""
  while Date() < end {
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    var mine: Int? = nil, theirs: Int? = nil
    for (i, w) in list.enumerated() {
      guard (w[kCGWindowLayer as String] as? Int) == 0,
            let owner = w[kCGWindowOwnerPID as String] as? pid_t,
            let b = w[kCGWindowBounds as String] as? [String: CGFloat],
            main.contains(CGPoint(x: (b["X"] ?? 0) + (b["Width"] ?? 0) / 2, y: (b["Y"] ?? 0) + (b["Height"] ?? 0) / 2))
      else { continue }
      if owner == pid && mine == nil { mine = i }
      if owner == front && front != pid && theirs == nil { theirs = i }
    }
    var now = "apart"
    if let m = mine, let t = theirs { now = m < t ? "above" : "below" }
    if now != last {
      last = now
      print(Int(Date().timeIntervalSince1970 * 1000), now)
      fflush(stdout)
    }
    RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.01))
  }
case "activate":
  // Bring a process forward, as the user clicking it would.
  let pid = pid_t(args[2])!
  NSRunningApplication(processIdentifier: pid)?.activate()
case "tap":
  FileManager.default.createFile(atPath: args[3], contents: nil)
  tapOut = FileHandle(forWritingAtPath: args[3])
  let mask = CGEventMask(1 << CGEventType.scrollWheel.rawValue) | CGEventMask(1 << CGEventType.leftMouseDown.rawValue)
  let tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .tailAppendEventTap, options: .listenOnly, eventsOfInterest: mask, callback: { _, type, e, _ in
    let line = String(format: "%.3f type=%d at=(%.0f,%.0f) cont=%lld phase=%lld mom=%lld d1=%lld pd1=%.2f\n",
      Date().timeIntervalSince(tapStart), type.rawValue, e.location.x, e.location.y,
      e.getIntegerValueField(.scrollWheelEventIsContinuous), e.getIntegerValueField(.scrollWheelEventScrollPhase),
      e.getIntegerValueField(.scrollWheelEventMomentumPhase), e.getIntegerValueField(.scrollWheelEventDeltaAxis1),
      e.getDoubleValueField(.scrollWheelEventPointDeltaAxis1))
    tapOut?.write(line.data(using: .utf8)!)
    return Unmanaged.passUnretained(e)
  }, userInfo: nil)!
  CFRunLoopAddSource(CFRunLoopGetCurrent(), CFMachPortCreateRunLoopSource(nil, tap, 0), .commonModes)
  CGEvent.tapEnable(tap: tap, enable: true)
  CFRunLoopRunInMode(.defaultMode, Double(args[2])!, false)
case "imagesize":
  guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, nil),
        let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
    exit(1)
  }
  print("\(image.width) \(image.height)")
case "screens":
  let top = NSScreen.screens.first?.frame.maxY ?? 0
  for screen in NSScreen.screens {
    let (f, v) = (screen.frame, screen.visibleFrame)
    print("\(f.minX) \(top - f.maxY) \(f.width) \(f.height) \(v.minX) \(top - v.maxY) \(v.width) \(v.height)")
  }
case "opaque":
  // The share of a capture's pixels in a rect, in image pixels from its
  // top-left corner, that are nearly opaque: a window capture is clear
  // where the window drew nothing.
  guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, nil),
        let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
    exit(1)
  }
  let (x, y, w, h) = (Int(Double(args[3])!), Int(Double(args[4])!), Int(Double(args[5])!), Int(Double(args[6])!))
  guard w > 0, h > 0, let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else {
    exit(1)
  }
  ctx.interpolationQuality = .none
  ctx.draw(image, in: CGRect(x: -x, y: -(image.height - y - h), width: image.width, height: image.height))
  let px = ctx.data!.assumingMemoryBound(to: UInt8.self)
  var opaque = 0
  for i in 0..<(w * h) where px[i * 4 + 3] > 240 { opaque += 1 }
  print(Double(opaque) / Double(w * h))
case "imagediff":
  func cells(_ path: String) -> [UInt8] {
    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
          let ctx = CGContext(data: nil, width: 160, height: 100, bitsPerComponent: 8, bytesPerRow: 640, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else {
      exit(1)
    }
    ctx.interpolationQuality = .medium
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: 160, height: 100))
    return Array(UnsafeBufferPointer(start: ctx.data!.assumingMemoryBound(to: UInt8.self), count: 160 * 100 * 4))
  }
  let (a, b) = (cells(args[2]), cells(args[3]))
  var changed = 0
  for px in 0..<(160 * 100) {
    let dr = abs(Int(a[px * 4]) - Int(b[px * 4]))
    let dg = abs(Int(a[px * 4 + 1]) - Int(b[px * 4 + 1]))
    let db = abs(Int(a[px * 4 + 2]) - Int(b[px * 4 + 2]))
    if max(dr, max(dg, db)) > 20 { changed += 1 }
  }
  print(changed)
case "pixeldiff":
  func full(_ path: String) -> (Int, Int, [UInt8]) {
    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
          let ctx = CGContext(data: nil, width: image.width, height: image.height, bitsPerComponent: 8, bytesPerRow: image.width * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else {
      exit(1)
    }
    ctx.interpolationQuality = .none
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
    let bytes = Array(UnsafeBufferPointer(start: ctx.data!.assumingMemoryBound(to: UInt8.self), count: image.width * image.height * 4))
    return (image.width, image.height, bytes)
  }
  let (wa, ha, pa) = full(args[2])
  let (wb, hb, pb) = full(args[3])
  guard wa == wb && ha == hb && wa > 0 && ha > 0 else { exit(1) }
  var changedPixels = 0
  for px in 0..<(wa * ha) {
    let dr = abs(Int(pa[px * 4]) - Int(pb[px * 4]))
    let dg = abs(Int(pa[px * 4 + 1]) - Int(pb[px * 4 + 1]))
    let db = abs(Int(pa[px * 4 + 2]) - Int(pb[px * 4 + 2]))
    if max(dr, max(dg, db)) > 20 { changedPixels += 1 }
  }
  func luma(_ p: [UInt8], _ px: Int) -> Int {
    (54 * Int(p[px * 4]) + 183 * Int(p[px * 4 + 1]) + 19 * Int(p[px * 4 + 2])) >> 8
  }
  let top = Int(Double(ha) * (40.0 / 1000.0))
  var settleSamples = 0
  if ha > top {
    for gy in 0..<100 {
      let y = top + (ha - top - 1) * gy / 99
      for gx in 0..<160 {
        let x = (wa - 1) * gx / 159
        let idx = y * wa + x
        if abs(luma(pa, idx) - luma(pb, idx)) > 24 { settleSamples += 1 }
      }
    }
  }
  print("\(changedPixels) \(settleSamples)")
default:
  print("unknown command \(args[1])"); exit(2)
}
