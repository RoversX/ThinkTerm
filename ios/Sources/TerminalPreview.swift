import CoreText
import SwiftUI
import UIKit

/// A face of the terminal's at a size, as the settings draw text in it: the
/// face with the symbols the terminal falls back to after it
/// (`TerminalFaces`), and its bold -- the face's own where the bundle has
/// one, else the regular drawn heavier, as the core makes one.
struct TerminalType {
    let regular: CTFont
    /// The face's own bold; nil where it ships none.
    let bold: CTFont?

    init(family: String, size: CGFloat) {
        let face = Self.face(of: family)
        regular = TerminalFaces.font(face, size: size)
        bold = Self.bolds[face].map { CTFontCreateWithFontDescriptor($0, size, nil) }
    }

    /// A family's face by its PostScript name, as `TerminalModel.terminalFace`
    /// picks it.
    static func face(of family: String) -> String {
        family == "Fira Code" ? "FiraCode-Regular" : "JetBrainsMono-Regular"
    }

    /// A run's attributes: in `color`, and bold if asked.
    func attributes(_ color: CGColor, bold heavy: Bool = false) -> [NSAttributedString.Key: Any] {
        var attributes: [NSAttributedString.Key: Any] = [
            NSAttributedString.Key(kCTForegroundColorAttributeName as String): color,
        ]
        if heavy, let bold {
            attributes[NSAttributedString.Key(kCTFontAttributeName as String)] = bold
        } else {
            attributes[NSAttributedString.Key(kCTFontAttributeName as String)] = regular
            if heavy {
                // Filled and stroked 4% of the size wide, half of it outside
                // the outline: about as much wider as the core's own bold
                // (FreeType's, an em/24).
                attributes[NSAttributedString.Key(kCTStrokeWidthAttributeName as String)] = -4.0
            }
        }
        return attributes
    }

    /// The bold files in the bundle, by their regular face: only JetBrains
    /// Mono ships one. Read from the file, not registered, so nothing else
    /// that names the face changes.
    private static let bolds: [String: CTFontDescriptor] = {
        var found: [String: CTFontDescriptor] = [:]
        for (regular, bold) in ["JetBrainsMono-Regular": "JetBrainsMono-Bold"] {
            guard let url = Bundle.main.url(forResource: bold, withExtension: "ttf"),
                  let descriptors = CTFontManagerCreateFontDescriptorsFromURL(url as CFURL) as? [CTFontDescriptor],
                  let descriptor = descriptors.first else { continue }
            found[regular] = descriptor
        }
        return found
    }()
}

/// A few lines of a terminal as the settings would show them: the scheme's
/// colours, the text lifted to the contrast floor as the terminal lifts it,
/// the face and the size, and the cursor's shape and blink. Text on a
/// ground, no terminal behind it, so every change redraws it at once.
/// Following the host, it shows the colours a host without a scheme of its
/// own gets (`Schemes.darkDefault`, or the light one on a light screen).
/// `largest` caps the size, where the preview is a glance (the scheme
/// picker's head).
struct TerminalPreview: View {
    @ObservedObject private var settings = AppSettings.shared
    var largest: Double?
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.displayScale) private var displayScale

    var body: some View {
        let name = settings.schemeName == Schemes.followDesktop
            ? (colorScheme == .dark ? Schemes.darkDefault : Schemes.lightDefault)
            : settings.schemeName
        if let palette = Schemes.palette(of: name) {
            // A terminal point is a point here: the core draws its text at the
            // screen's scale, and does not follow the system's text size.
            let size = CGFloat(min(settings.fontSize, largest ?? settings.fontSize))
            let sample = PreviewSample(palette: palette, floor: Self.floor(settings.contrast), family: settings.fontFamily, size: size)
            // Rounded as the system rounds: a little less than its cards from
            // iOS 26, as much as them before.
            let shape = RoundedRectangle(cornerRadius: Self.corner, style: .continuous)
            Canvas { context, canvas in
                sample.draw(in: context, height: canvas.height)
            }
            .frame(height: sample.height)
            .overlay(alignment: .topLeading) {
                PreviewCursor(
                    rect: sample.cursor(settings.cursorStyle, size: size),
                    color: palette.cursor.color,
                    blinks: settings.cursorBlink
                )
            }
            .clipped()
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .background(palette.background.color, in: shape)
            .overlay { shape.strokeBorder(Color(.separator), lineWidth: 1 / displayScale) }
            // Its lines say nothing to VoiceOver: they are a picture.
            .accessibilityHidden(true)
        }
    }

    private static var corner: CGFloat {
        if #available(iOS 26.0, *) { return 18 }
        return 10
    }

    /// The contrast the terminal keeps text at, from the setting.
    private static func floor(_ setting: String) -> Double {
        switch setting {
        case "3": return 3
        case "45": return 4.5
        case "7": return 7
        default: return 0
        }
    }
}

/// The preview's lines, laid as the terminal lays a screen: each a cell
/// high from the top, whatever face a symbol in it comes from. A prompt
/// with its path and git branch (the branch mark the Nerd Font's, as a
/// prompt has it), a test run's lines in the scheme's green, red, yellow
/// and dim grey, and a prompt waiting; every colour against the ground
/// lifted to `floor`.
private struct PreviewSample {
    let lines: [CTLine]
    let ascent: CGFloat
    let lineHeight: CGFloat
    /// A cell's width: the face's advance.
    let cell: CGFloat
    /// Where the cursor stands on the last line: after its prompt.
    let cursorX: CGFloat

    var height: CGFloat { lineHeight * CGFloat(lines.count) }

    init(palette: SchemePalette, floor: Double, family: String, size: CGFloat) {
        let type = TerminalType(family: family, size: size)
        let ground = palette.background
        let text = palette.foreground.lifted(over: ground, to: floor).cgColor
        func ansi(_ index: Int) -> CGColor { palette.ansi[index].lifted(over: ground, to: floor).cgColor }
        let rows: [[(String, CGColor, Bool)]] = [
            [("~/app ", ansi(4), false), ("\u{E0A0} main", ansi(5), false), (" $ make test", text, false)],
            [("ok", ansi(2), true), ("   parser   ", text, false), ("(0.4s)", ansi(8), false)],
            [("FAIL", ansi(1), true), (" render   1 of 12", text, false)],
            [("warning:", ansi(3), true), (" 2 unused imports", text, false)],
            [("$ ", text, false)],
        ]
        lines = rows.map { runs in
            let line = NSMutableAttributedString()
            for (string, color, bold) in runs {
                line.append(NSAttributedString(string: string, attributes: type.attributes(color, bold: bold)))
            }
            return CTLineCreateWithAttributedString(line)
        }
        ascent = CTFontGetAscent(type.regular)
        lineHeight = ascent + CTFontGetDescent(type.regular) + CTFontGetLeading(type.regular)
        var glyph = CGGlyph()
        var character = UniChar(("M" as Unicode.Scalar).value)
        cell = CTFontGetGlyphsForCharacters(type.regular, &character, &glyph, 1)
            ? CTFontGetAdvancesForGlyphs(type.regular, .horizontal, &glyph, nil, 1)
            : size * 0.6
        cursorX = lines.last.map { CTLineGetOffsetForStringIndex($0, 2, nil) } ?? 0
    }

    /// The lines from the top, each on its row's baseline.
    func draw(in context: GraphicsContext, height: CGFloat) {
        context.withCGContext { cg in
            // CoreText counts up from the foot; the canvas counts down.
            cg.translateBy(x: 0, y: height)
            cg.scaleBy(x: 1, y: -1)
            cg.textMatrix = .identity
            for (row, line) in lines.enumerated() {
                cg.textPosition = CGPoint(x: 0, y: height - ascent - CGFloat(row) * lineHeight)
                CTLineDraw(line, cg)
            }
        }
    }

    /// The cursor's rectangle in `style`, from the top left: a cell, a bar
    /// down its left, or a line along its foot.
    func cursor(_ style: String, size: CGFloat) -> CGRect {
        let top = lineHeight * CGFloat(lines.count - 1)
        let thin = max(1, size * 0.09)
        switch style {
        case "bar": return CGRect(x: cursorX, y: top, width: thin, height: lineHeight)
        case "underline": return CGRect(x: cursorX, y: top + lineHeight - thin, width: cell, height: thin)
        default: return CGRect(x: cursorX, y: top, width: cell, height: lineHeight)
        }
    }
}

/// The preview's cursor, blinking as the terminal's does: a view of its
/// own, so a blink redraws it and nothing else.
private struct PreviewCursor: View {
    let rect: CGRect
    let color: Color
    let blinks: Bool
    @State private var lit = true

    var body: some View {
        color
            .frame(width: rect.width, height: rect.height)
            .offset(x: rect.minX, y: rect.minY)
            .opacity(lit ? 1 : 0)
            .task(id: blinks) {
                lit = true
                guard blinks else { return }
                while !Task.isCancelled {
                    try? await Task.sleep(for: .milliseconds(530))
                    if Task.isCancelled { return }
                    lit.toggle()
                }
            }
    }
}

/// A scheme in a row of the picker: "Aa" in its text colour on its ground,
/// in the terminal's face (`type`, at the chip's size: `SchemeChip.size`).
struct SchemeChip: View {
    let palette: SchemePalette
    let type: TerminalType
    @Environment(\.displayScale) private var displayScale

    static let width: CGFloat = 40
    static let size: CGFloat = 14

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 8, style: .continuous)
        let line = CTLineCreateWithAttributedString(
            NSAttributedString(string: "Aa", attributes: type.attributes(palette.foreground.cgColor, bold: true))
        )
        Canvas { context, canvas in
            context.withCGContext { cg in
                cg.translateBy(x: 0, y: canvas.height)
                cg.scaleBy(x: 1, y: -1)
                cg.textMatrix = .identity
                var ascent: CGFloat = 0
                var descent: CGFloat = 0
                let width = CGFloat(CTLineGetTypographicBounds(line, &ascent, &descent, nil))
                // Its letters' box in the middle of the chip.
                cg.textPosition = CGPoint(x: (canvas.width - width) / 2, y: (canvas.height - ascent + descent) / 2)
                CTLineDraw(line, cg)
            }
        }
        .frame(width: Self.width, height: 28)
        .background(palette.background.color, in: shape)
        .overlay { shape.strokeBorder(Color(.separator), lineWidth: 1 / displayScale) }
        .accessibilityHidden(true)
    }
}

/// A scheme's six colours, red to cyan, as dots under its name.
struct SchemeDots: View {
    let palette: SchemePalette

    var body: some View {
        HStack(spacing: 5) {
            ForEach(1..<7, id: \.self) { index in
                Circle().fill(palette.ansi[index].color).frame(width: 9, height: 9)
            }
        }
        .accessibilityHidden(true)
    }
}

// MARK: the contrast floor, as the core keeps it

extension SchemeColor {
    /// Lifted until it reads at `floor` against `ground`: the core's own
    /// walk (color-types' `LinearRgba::ensure_contrast_ratio`), so the
    /// preview shows what the terminal will. Its OkLab lightness moves away
    /// from the ground -- across it only when away cannot get there -- in
    /// eight halvings to the nearest colour that reads; if neither way gets
    /// there, as far as one does. Unchanged when it already reads, or is
    /// the ground itself.
    func lifted(over ground: SchemeColor, to floor: Double) -> SchemeColor {
        guard floor > 0, self != ground else { return self }
        let f = linear
        let b = ground.linear
        let fgLum = Self.luminance(f)
        let bgLum = Self.luminance(b)
        let now = Self.ratio(fgLum, bgLum)
        if now >= floor { return self }
        let lab = Self.oklab(f)
        func candidate(_ l: Double) -> [Double] {
            Self.fromOklab(l, lab[1], lab[2]).map { min(max($0, 0), 1) }
        }
        let away: Double = fgLum >= bgLum ? 1 : 0
        let awayColor = candidate(away)
        let awayRatio = Self.ratio(Self.luminance(awayColor), bgLum)
        let acrossColor = candidate(1 - away)
        let acrossRatio = Self.ratio(Self.luminance(acrossColor), bgLum)
        let end: Double? = awayRatio >= floor ? away : acrossRatio >= floor ? 1 - away : nil
        if let end {
            var lo = lab[0]
            var hi = end
            for _ in 0..<8 {
                let mid = (lo + hi) * 0.5
                if Self.ratio(Self.luminance(candidate(mid)), bgLum) >= floor { hi = mid } else { lo = mid }
            }
            return Self(linear: candidate(hi))
        }
        let (best, bestRatio) = awayRatio >= acrossRatio ? (awayColor, awayRatio) : (acrossColor, acrossRatio)
        return bestRatio > now ? Self(linear: best) : self
    }

    private var linear: [Double] { [red, green, blue].map(Self.linear) }

    private init(linear c: [Double]) {
        self.init(red: Self.gamma(c[0]), green: Self.gamma(c[1]), blue: Self.gamma(c[2]))
    }

    private static func linear(_ c: Double) -> Double { c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4) }

    private static func gamma(_ c: Double) -> Double {
        min(max(c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1 / 2.4) - 0.055, 0), 1)
    }

    private static func luminance(_ c: [Double]) -> Double { 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2] }

    private static func ratio(_ a: Double, _ b: Double) -> Double {
        let x = a + 0.05
        let y = b + 0.05
        return x > y ? x / y : y / x
    }

    private static func oklab(_ c: [Double]) -> [Double] {
        let l = cbrt(0.4122214708 * c[0] + 0.5363325363 * c[1] + 0.0514459929 * c[2])
        let m = cbrt(0.2119034982 * c[0] + 0.6806995451 * c[1] + 0.1073969566 * c[2])
        let s = cbrt(0.0883024619 * c[0] + 0.2817188376 * c[1] + 0.6299787005 * c[2])
        return [
            0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
            1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
            0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
        ]
    }

    private static func fromOklab(_ l: Double, _ a: Double, _ b: Double) -> [Double] {
        func cube(_ x: Double) -> Double { x * x * x }
        let l3 = cube(l + 0.3963377774 * a + 0.2158037573 * b)
        let m3 = cube(l - 0.1055613458 * a - 0.0638541728 * b)
        let s3 = cube(l - 0.0894841775 * a - 1.2914855480 * b)
        return [
            4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3,
            -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3,
            -0.0041960863 * l3 - 0.7034186147 * m3 + 1.7076147010 * s3,
        ]
    }
}
