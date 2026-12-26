// A second monitor of the user's, for tests of what happens as one is
// attached (#785): a virtual display under a maker other than Agent
// Screen's, so every rule takes it for a User Display.
//
//   monitor WIDTH HEIGHT [LIFT]  attach it against the main display's right
//                                edge, LIFT points higher, and print its id;
//                                it goes when stdin closes
import AppKit

@objc protocol PrivateDisplay {
  @objc(initWithWidth:height:refreshRate:)
  func mode(_ width: UInt32, _ height: UInt32, _ rate: Double) -> AnyObject
  @objc(initWithDescriptor:) func display(_ descriptor: AnyObject) -> AnyObject?
  @objc(applySettings:) func apply(_ settings: AnyObject) -> Bool
}

func allocate(_ name: String) -> AnyObject {
  let type = NSClassFromString(name) as AnyObject
  return type.perform(NSSelectorFromString("alloc")).takeUnretainedValue()
}

func call(_ object: AnyObject) -> PrivateDisplay { unsafeBitCast(object, to: PrivateDisplay.self) }

let size = CommandLine.arguments.dropFirst().prefix(2).compactMap { UInt32($0) }
let lift = CommandLine.arguments.count > 3 ? Int32(CommandLine.arguments[3]) ?? 0 : 0
guard size.count == 2 else { exit(64) }
let descriptor = (NSClassFromString("CGVirtualDisplayDescriptor") as! NSObject.Type).init()
descriptor.setValue(DispatchQueue.main, forKey: "queue")
descriptor.setValue("Test Monitor", forKey: "name")
descriptor.setValue(size[0], forKey: "maxPixelsWide")
descriptor.setValue(size[1], forKey: "maxPixelsHigh")
descriptor.setValue(NSValue(size: NSSize(width: 600, height: 340)), forKey: "sizeInMillimeters")
descriptor.setValue(0x0785, forKey: "vendorID")
descriptor.setValue(0x0001, forKey: "productID")
descriptor.setValue(0x0785, forKey: "serialNum")
let settings = (NSClassFromString("CGVirtualDisplaySettings") as! NSObject.Type).init()
let mode = call(allocate("CGVirtualDisplayMode")).mode(size[0], size[1], 60)
settings.setValue([mode], forKey: "modes")
settings.setValue(0, forKey: "hiDPI")
guard let display = call(allocate("CGVirtualDisplay")).display(descriptor),
      call(display).apply(settings),
      let id = (display as? NSObject)?.value(forKey: "displayID") as? UInt32, id != 0
else { exit(1) }

let until = Date() + 5
while CGDisplayIsActive(id) == 0, Date() < until {
  RunLoop.main.run(until: Date() + 0.01)
}
let main = CGDisplayBounds(CGMainDisplayID())
var config: CGDisplayConfigRef?
CGBeginDisplayConfiguration(&config)
CGConfigureDisplayOrigin(config, id, Int32(main.maxX), Int32(main.minY) - lift)
CGCompleteDisplayConfiguration(config, .forSession)
print(id)
fflush(stdout)
DispatchQueue.global().async {
  _ = FileHandle.standardInput.readDataToEndOfFile()
  exit(0)
}
withExtendedLifetime(display) { RunLoop.main.run() }
