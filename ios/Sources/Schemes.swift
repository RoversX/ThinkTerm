import SwiftUI

/// The colour schemes in the bundle's schemes.json (the web page's list,
/// straight from the desktop's), by name. Read once, on first use.
enum Schemes {
    static let followDesktop = "desktop"
    /// What a light interface gets when no scheme is picked, as on the
    /// desktop (`config::MACOS_LIGHT_COLOR_SCHEME`).
    static let lightDefault = "Apple System Colors (Light)"
    /// What a macOS host fills in when its configuration names no scheme
    /// (`config::MACOS_DEFAULT_COLOR_SCHEME`): no choice of its own.
    static let darkDefault = "Apple System Colors"

    /// Every scheme's name, in the file's order (alphabetical).
    static var names: [String] { table.names }

    /// One scheme as the core takes it: its JSON object, unchanged.
    static func json(named name: String) -> String? {
        table.byName[name]
    }

    /// The background of a scheme, for the picker's swatches.
    static func background(of name: String) -> Color? {
        table.backgrounds[name]?.color
    }

    /// Whether a scheme's ground is dark, for the picker's Dark and Light.
    static func isDark(_ name: String) -> Bool {
        (table.backgrounds[name]?.luminance ?? 0) < 0.2
    }

    /// A scheme's colours, parsed when first asked for; scrolling a
    /// thousand schemes keeps only the recent ones.
    static func palette(of name: String) -> SchemePalette? {
        if let kept = palettes.object(forKey: name as NSString) { return kept }
        guard let json = table.byName[name], let palette = SchemePalette(json: json) else { return nil }
        palettes.setObject(palette, forKey: name as NSString)
        return palette
    }

    private static let palettes: NSCache<NSString, SchemePalette> = {
        let cache = NSCache<NSString, SchemePalette>()
        cache.countLimit = 64
        return cache
    }()

    private struct Table {
        var names: [String] = []
        var byName: [String: String] = [:]
        var backgrounds: [String: SchemeColor] = [:]
    }

    private static let table: Table = {
        var t = Table()
        guard let url = Bundle.main.url(forResource: "schemes", withExtension: "json"),
              let data = try? Data(contentsOf: url),
              let list = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]] else { return t }
        for entry in list {
            guard let name = entry["name"] as? String,
                  let json = try? JSONSerialization.data(withJSONObject: entry),
                  let text = String(data: json, encoding: .utf8) else { continue }
            t.names.append(name)
            t.byName[name] = text
            if let hex = entry["background"] as? String, let ground = SchemeColor(hex: hex) {
                t.backgrounds[name] = ground
            }
        }
        return t
    }()
}

/// A colour of a scheme: its sRGB channels, 0 to 1.
struct SchemeColor: Equatable {
    var red: Double
    var green: Double
    var blue: Double

    init(red: Double, green: Double, blue: Double) {
        self.red = red
        self.green = green
        self.blue = blue
    }

    /// "#rrggbb" or "#rgb"; nil for anything else.
    init?(hex: String) {
        var s = hex.trimmingCharacters(in: .whitespaces)
        if s.hasPrefix("#") { s.removeFirst() }
        if s.count == 3 { s = s.map { "\($0)\($0)" }.joined() }
        guard s.count == 6, let v = UInt32(s, radix: 16) else { return nil }
        self.init(
            red: Double((v >> 16) & 0xff) / 255,
            green: Double((v >> 8) & 0xff) / 255,
            blue: Double(v & 0xff) / 255
        )
    }

    var color: Color { Color(.sRGB, red: red, green: green, blue: blue) }
    var cgColor: CGColor { CGColor(srgbRed: red, green: green, blue: blue, alpha: 1) }

    /// Its relative luminance, as WCAG has it.
    var luminance: Double {
        func linear(_ c: Double) -> Double { c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4) }
        return 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
    }
}

/// A scheme's background, text, cursor and 16 ANSI colours (normal, then
/// bright).
final class SchemePalette {
    let background: SchemeColor
    let foreground: SchemeColor
    let cursor: SchemeColor
    let ansi: [SchemeColor]

    init?(json: String) {
        guard let data = json.data(using: .utf8),
              let o = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let background = (o["background"] as? String).flatMap(SchemeColor.init(hex:)),
              let foreground = (o["foreground"] as? String).flatMap(SchemeColor.init(hex:)) else { return nil }
        func eight(_ key: String) -> [SchemeColor] {
            let list = o[key] as? [String] ?? []
            return (0..<8).map { i in i < list.count ? SchemeColor(hex: list[i]) ?? foreground : foreground }
        }
        self.background = background
        self.foreground = foreground
        cursor = (o["cursor_bg"] as? String).flatMap(SchemeColor.init(hex:)) ?? foreground
        ansi = eight("ansi") + eight("brights")
    }
}

extension Color {
    /// "#rrggbb" or "#rgb"; nil for anything else.
    init?(hex: String) {
        guard let color = SchemeColor(hex: hex) else { return nil }
        self = color.color
    }
}
