import AppKit

// AppKit draws the bezel only when the view belongs to a window.
NSApplication.shared.setActivationPolicy(.prohibited)
let scale = 4
let frame = NSRect(x: 0, y: 0, width: 160, height: 48)
let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
let root = NSView(frame: frame)
root.appearance = NSAppearance(named: .aqua)
window.contentView = root

for size in [NSControl.ControlSize.small, .regular, .large] {
    let button = NSButton(title: "Continue", target: nil, action: nil)
    button.bezelStyle = .push
    button.controlSize = size
    button.font = .systemFont(ofSize: NSFont.systemFontSize(for: size))
    button.sizeToFit()
    button.setFrameOrigin(NSPoint(x: 8, y: 8))
    root.addSubview(button)
    defer { button.removeFromSuperview() }
    let bitmap = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: Int(frame.width) * scale,
        pixelsHigh: Int(frame.height) * scale, bitsPerSample: 8, samplesPerPixel: 4,
        hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
    )!
    bitmap.size = frame.size
    root.cacheDisplay(in: frame, to: bitmap)
    let left = Int(button.frame.minX) * scale
    let top = Int(frame.height - button.frame.maxY) * scale
    let half = Int(button.frame.height) * scale / 2
    let alpha = bitmap.colorAt(x: left + half, y: top + half)!.alphaComponent
    precondition(alpha > 0, "Empty AppKit bezel")
    let edge = (0..<half).first {
        bitmap.colorAt(x: left + $0, y: top + $0)!.alphaComponent >= alpha / 2
    }!
    let inset = (button.frame.width - button.attributedTitle.size().width) / 2
    print(button.frame.height, button.font!.pointSize, inset, Double(edge) / Double(scale))
}
