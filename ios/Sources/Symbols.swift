import CoreText
import SwiftUI
import UIKit

/// The app's own face for symbols: ThinkTerm Symbols, cut from Noto Sans
/// Symbols 2 by ci/make-symbols-font.py. It is the terminal's last face,
/// and in the chat the face of just the characters the phone's own fonts
/// cannot draw. The arrows agents draw in their status lines, such as
/// U+23F5, are among them on a stock Android; an iPhone gets the same
/// guard. The face is never put ahead of the system's, which would change
/// how every line of text is laid out.
enum PhoneGlyphs {
    static let face = "ThinkTermSymbols-Regular"

    /// Made known to CoreText, once. False when the app was built without
    /// the face: the text is then left as it is.
    static let registered: Bool = {
        guard let url = Bundle.main.url(forResource: face, withExtension: "ttf") else { return false }
        // False too when it is already registered, which is as good.
        CTFontManagerRegisterFontsForURL(url as CFURL, .process, nil)
        return UIFont(name: face, size: 12) != nil
    }()

    private static let lock = NSLock()
    private static var known: [UInt32: Bool] = [:]
    private static let system = CTFontCreateUIFontForLanguage(.system, 17, nil)

    /// Arrows, Miscellaneous Technical, Geometric Shapes, Miscellaneous
    /// Symbols and Dingbats: what the face holds, less the emoji.
    private static func inFace(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.value {
        case 0x2190...0x21FF, 0x2300...0x23FF, 0x25A0...0x27BF: true
        default: false
        }
    }

    /// Whether none of the system's fonts has `scalar`: CoreText's pick
    /// for it is the last-resort face, which draws a box. Asked once each,
    /// and only of the blocks the face holds.
    static func lacks(_ scalar: Unicode.Scalar) -> Bool {
        guard inFace(scalar), let system else { return false }
        lock.lock()
        defer { lock.unlock() }
        if let answer = known[scalar.value] { return answer }
        let text = String(scalar)
        let units = Array(text.utf16)
        let font = CTFontCreateForString(system, text as CFString, CFRange(location: 0, length: units.count))
        var glyphs = [CGGlyph](repeating: 0, count: units.count)
        let answer = (CTFontCopyPostScriptName(font) as String).contains("LastResort")
            || !CTFontGetGlyphsForCharacters(font, units, &glyphs, units.count)
        known[scalar.value] = answer
        return answer
    }

    /// The runs of `text` the phone cannot draw. None when the face is not
    /// in the app.
    static func runs(in text: String) -> [Range<String.Index>] {
        let scalars = text.unicodeScalars
        var runs: [Range<String.Index>] = []
        var at = scalars.startIndex
        while at < scalars.endIndex {
            guard lacks(scalars[at]) else {
                scalars.formIndex(after: &at)
                continue
            }
            var end = scalars.index(after: at)
            while end < scalars.endIndex, lacks(scalars[end]) { scalars.formIndex(after: &end) }
            runs.append(at..<end)
            at = end
        }
        return runs.isEmpty || !registered ? [] : runs
    }

    /// The face at `size` points, fixed as `.system(size:)` is.
    static func font(size: CGFloat) -> Font { .custom(face, fixedSize: size) }

    /// The face at `style`'s size, growing with the reader's text size as
    /// the style does.
    static func font(_ style: Font.TextStyle) -> Font {
        let large = UITraitCollection(preferredContentSizeCategory: .large)
        return .custom(face, size: UIFont.preferredFont(forTextStyle: style.uiKit, compatibleWith: large).pointSize, relativeTo: style)
    }

    static func uiFont(size: CGFloat) -> UIFont? { UIFont(name: face, size: size) }
}

private extension Font.TextStyle {
    var uiKit: UIFont.TextStyle {
        switch self {
        case .largeTitle: .largeTitle
        case .title: .title1
        case .title2: .title2
        case .title3: .title3
        case .headline: .headline
        case .subheadline: .subheadline
        case .callout: .callout
        case .footnote: .footnote
        case .caption: .caption1
        case .caption2: .caption2
        default: .body
        }
    }
}

extension AttributedString {
    /// `runs` of `text`, the string this was made of, set in `font`.
    mutating func setFont(_ font: @autoclosure () -> Font, on runs: [Range<String.Index>], of text: String) {
        guard !runs.isEmpty else { return }
        let font = font()
        let scalars = text.unicodeScalars
        for run in runs {
            // By offset: an index of `text` is not one of this string's.
            let lower = unicodeScalars.index(startIndex, offsetBy: scalars.distance(from: scalars.startIndex, to: run.lowerBound))
            let upper = unicodeScalars.index(lower, offsetBy: scalars.distance(from: run.lowerBound, to: run.upperBound))
            self[lower..<upper].font = font
        }
    }
}

extension NSMutableAttributedString {
    /// `runs` of `text`, the string this was made of, set in the app's
    /// symbols face at `size`.
    func setSymbolsFont(size: CGFloat, on runs: [Range<String.Index>], of text: String) {
        guard !runs.isEmpty, let font = PhoneGlyphs.uiFont(size: size) else { return }
        for run in runs { addAttribute(.font, value: font, range: NSRange(run, in: text)) }
    }
}

extension Text {
    /// What an agent or a person wrote, the characters the phone cannot
    /// draw set in the app's symbols face at `size`: the size of the
    /// text's own font. Just `Text(text)` when there are none, as there
    /// nearly always are.
    init(filling text: String, size: CGFloat) {
        self.init(filling: text, font: PhoneGlyphs.font(size: size))
    }

    /// As `init(filling:size:)`, for text in `style`.
    init(filling text: String, style: Font.TextStyle) {
        self.init(filling: text, font: PhoneGlyphs.font(style))
    }

    private init(filling text: String, font: @autoclosure () -> Font) {
        let runs = PhoneGlyphs.runs(in: text)
        guard !runs.isEmpty else {
            self.init(verbatim: text)
            return
        }
        var out = AttributedString(text)
        out.setFont(font(), on: runs, of: text)
        self.init(out)
    }
}
