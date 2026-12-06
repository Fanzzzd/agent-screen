// Draw the built-in Agent Display wallpapers and their Settings thumbnails
// into apps/macos/assets/wallpapers. Run from the repository root:
//
//     swift apps/macos/scripts/wallpapers.swift
//
// Needs ffmpeg, for indexed PNGs with ordered dithering. The app embeds the
// files (`mac::app::BUILT_IN_PICTURES`) and names each copy by its content, so new
// artwork reaches displays that showed the old one.
import AppKit

let size = NSSize(width: 2560, height: 1600)
let bounds = NSRect(origin: .zero, size: size)
func color(_ hex: String, _ alpha: CGFloat = 1) -> NSColor {
    let n = Int(hex, radix: 16)!
    return NSColor(srgbRed: CGFloat((n >> 16) & 255)/255, green: CGFloat((n >> 8) & 255)/255, blue: CGFloat(n & 255)/255, alpha: alpha)
}
func gradient(_ colors: [NSColor], _ angle: CGFloat) {
    NSGradient(colors: colors)!.draw(in: bounds, angle: angle)
}
func stroke(_ path: NSBezierPath, _ ink: NSColor, _ width: CGFloat = 2) {
    ink.setStroke(); path.lineWidth = width; path.stroke()
}
func ellipse(_ rect: NSRect, _ ink: NSColor) {
    ink.setFill(); NSBezierPath(ovalIn: rect).fill()
}
for name in ["indigo", "paper", "mist", "amber", "sky"] {
    let image = NSImage(size: size)
    image.lockFocus()
    switch name {
    case "indigo":
        // Deep indigo with a restrained aurora along the top edge.
        gradient([color("0D142E"), color("1B2852"), color("263451")], 30)
        for i in 0..<7 {
            let p = NSBezierPath(); let y = CGFloat(1240 + i * 43)
            p.move(to: NSPoint(x: -100, y: y))
            p.curve(to: NSPoint(x: 2700, y: y + 140), controlPoint1: NSPoint(x: 800, y: y - 320), controlPoint2: NSPoint(x: 1600, y: y + 240))
            stroke(p, color("72B5E2", 0.055), 28)
        }
    case "paper":
        // Warm paper and a fine dot grid that fades toward the centre.
        gradient([color("F7F4EA"), color("EAE5D8")], 90)
        for y in stride(from: 90, through: 1510, by: 45) {
            for x in stride(from: 90, through: 2470, by: 45) {
                let dx = abs(Double(x) - 1280) / 1280
                let dy = abs(Double(y) - 800) / 800
                let alpha = CGFloat(0.035 + 0.12 * min(1, max(dx, dy)))
                ellipse(NSRect(x: x, y: y, width: 7, height: 7), color("8D8473", alpha))
            }
        }
    case "mist":
        // Cool glacial blue with contour lines gathered at two corners.
        gradient([color("A6D4DC"), color("C5E4E7"), color("D6EAEC")], 55)
        for i in 0..<12 {
            let p = NSBezierPath(); let inset = CGFloat(i * 35)
            p.move(to: NSPoint(x: -250, y: 240 + inset))
            p.curve(to: NSPoint(x: 580 - inset, y: -100), controlPoint1: NSPoint(x: 130 + inset, y: 220 + inset), controlPoint2: NSPoint(x: 230 + inset, y: -60 + inset))
            stroke(p, color("4D9AA9", 0.16), 3)
            let q = NSBezierPath()
            q.move(to: NSPoint(x: 2000 + inset, y: 1700))
            q.curve(to: NSPoint(x: 2700, y: 1100 - inset), controlPoint1: NSPoint(x: 2150, y: 1320 - inset), controlPoint2: NSPoint(x: 2460, y: 1340 - inset))
            stroke(q, color("4D9AA9", 0.13), 3)
        }
    case "amber":
        // Warm apricot circles sit at the edges of a cream field.
        gradient([color("F8E8D8"), color("F3D6C1")], 90)
        ellipse(NSRect(x: -500, y: 900, width: 1250, height: 1250), color("ECA982", 0.20))
        ellipse(NSRect(x: 1800, y: -470, width: 1250, height: 1250), color("E4A181", 0.18))
        ellipse(NSRect(x: 2100, y: -100, width: 800, height: 800), color("F8BD8D", 0.22))
    default:
        // Vivid violet-to-cyan sky, with broad translucent light bands.
        gradient([color("344A9C"), color("6356AD"), color("B67FB5"), color("F0B88F")], 90)
        for i in 0..<5 {
            let p = NSBezierPath(); let y = CGFloat(1320 + i * 75)
            p.move(to: NSPoint(x: -100, y: y))
            p.curve(to: NSPoint(x: 2700, y: y - 80), controlPoint1: NSPoint(x: 700, y: y - 160), controlPoint2: NSPoint(x: 1800, y: y + 150))
            stroke(p, color("FBE9DC", 0.06), 26)
        }
    }
    let dark = name == "indigo" || name == "sky"
    let ink = (dark ? NSColor.white : NSColor.black).withAlphaComponent(0.66)
    let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 40, weight: .medium), .foregroundColor: ink]
    ("Agent Screen" as NSString).draw(at: NSPoint(x: 105, y: 100), withAttributes: attrs)
    image.unlockFocus()
    let rep = NSBitmapImageRep(data: image.tiffRepresentation!)!
    let path = "apps/macos/assets/wallpapers/\(name).png"
    let raw = URL(fileURLWithPath: path + ".raw.png")
    try! rep.representation(using: .png, properties: [:])!.write(to: raw)
    func ffmpeg(_ arguments: [String]) {
        let encoder = Process(); encoder.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        encoder.arguments = ["ffmpeg", "-v", "error", "-y", "-i", raw.path] + arguments
        try! encoder.run(); encoder.waitUntilExit(); precondition(encoder.terminationStatus == 0)
    }
    ffmpeg(["-filter_complex", "[0:v]scale=1280:800:flags=area,scale=2560:1600:flags=neighbor,split[a][b];[a]palettegen=max_colors=256[p];[b][p]paletteuse=dither=bayer:bayer_scale=3", "-compression_level", "6", path])
    // Settings shows 160 x 100 thumbnails, about the pixels it draws, so it
    // never decodes the full pictures and the GPU barely scales them.
    ffmpeg(["-vf", "scale=160:100:flags=area", "-frames:v", "1", "apps/macos/assets/wallpapers/thumbs/\(name).png"])
    try! FileManager.default.removeItem(at: raw)
}
