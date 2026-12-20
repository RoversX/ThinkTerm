import CoreText
import SwiftUI
import UIKit

/// The system's segmented control, its segments all as wide while every
/// one's name fits at that width and otherwise each as wide as its name
/// needs, so none is cut short: SwiftUI's segmented picker only has the
/// first. A segment shows a word, or a picture with its words for
/// VoiceOver.
struct Segments: UIViewRepresentable {
    let faces: [Face]
    let selected: Int
    let onSelect: (Int) -> Void

    /// What a segment shows.
    enum Face: Equatable {
        case text(String)
        /// A picture in the control's ink; `key` tells one from another.
        case image(UIImage, key: String)

        static func == (a: Face, b: Face) -> Bool {
            switch (a, b) {
            case let (.text(x), .text(y)): return x == y
            case let (.image(_, x), .image(_, y)): return x == y
            default: return false
            }
        }
    }

    init(_ faces: [Face], selected: Int, onSelect: @escaping (Int) -> Void) {
        self.faces = faces
        self.selected = selected
        self.onSelect = onSelect
    }

    init(titles: [String], selected: Int, onSelect: @escaping (Int) -> Void) {
        self.init(titles.map(Face.text), selected: selected, onSelect: onSelect)
    }

    func makeUIView(context: Context) -> FittingSegmentedControl {
        let control = FittingSegmentedControl()
        control.addTarget(context.coordinator, action: #selector(Coordinator.changed(_:)), for: .valueChanged)
        return control
    }

    func updateUIView(_ control: FittingSegmentedControl, context: Context) {
        context.coordinator.onSelect = onSelect
        control.show(faces)
        if control.selectedSegmentIndex != selected { control.selectedSegmentIndex = selected }
    }

    /// The width it is offered, at its own height.
    func sizeThatFits(_ proposal: ProposedViewSize, uiView control: FittingSegmentedControl, context: Context) -> CGSize? {
        let height = control.intrinsicContentSize.height
        guard let width = proposal.width, width.isFinite else { return CGSize(width: control.equalWidth, height: height) }
        return CGSize(width: width, height: height)
    }

    func makeCoordinator() -> Coordinator { Coordinator(onSelect: onSelect) }

    final class Coordinator: NSObject {
        var onSelect: (Int) -> Void

        init(onSelect: @escaping (Int) -> Void) {
            self.onSelect = onSelect
        }

        @objc func changed(_ control: UISegmentedControl) {
            onSelect(control.selectedSegmentIndex)
        }
    }

    /// A word in a face of its own (a terminal font's name in that font),
    /// as a segment's picture. Made once each.
    static func word(_ text: String, family: String) -> Face {
        let key = family + "\n" + text
        if let made = words[key] { return .image(made, key: key) }
        let type = TerminalType(family: family, size: 13)
        let line = CTLineCreateWithAttributedString(
            NSAttributedString(string: text, attributes: type.attributes(UIColor.black.cgColor))
        )
        var ascent: CGFloat = 0
        var descent: CGFloat = 0
        let width = ceil(CGFloat(CTLineGetTypographicBounds(line, &ascent, &descent, nil)))
        let height = ceil(ascent + descent)
        let image = UIGraphicsImageRenderer(size: CGSize(width: width, height: height)).image { context in
            let cg = context.cgContext
            // CoreText counts up from the foot; the image counts down.
            cg.translateBy(x: 0, y: height)
            cg.scaleBy(x: 1, y: -1)
            cg.textMatrix = .identity
            cg.textPosition = CGPoint(x: 0, y: descent)
            CTLineDraw(line, cg)
        }.withRenderingMode(.alwaysTemplate)
        image.accessibilityLabel = text
        words[key] = image
        return .image(image, key: key)
    }

    private static var words: [String: UIImage] = [:]

    /// A cursor's shape in a faint cell, as a segment's picture: a block
    /// fills it, a bar runs down its left, an underline along its foot.
    /// `label` is what VoiceOver says.
    static func cursor(_ style: String, label: String) -> Face {
        let key = style + "\n" + label
        if let made = cursors[key] { return .image(made, key: key) }
        let cell = CGRect(x: 0, y: 0, width: 12, height: 18)
        let thin: CGFloat = 2
        let image = UIGraphicsImageRenderer(size: cell.size).image { context in
            let cg = context.cgContext
            let rounded = UIBezierPath(roundedRect: cell, cornerRadius: 1.5).cgPath
            cg.setFillColor(UIColor.black.withAlphaComponent(0.3).cgColor)
            cg.addPath(rounded)
            cg.fillPath()
            cg.setFillColor(UIColor.black.cgColor)
            switch style {
            case "bar":
                cg.fill(CGRect(x: 0, y: 0, width: thin, height: cell.height))
            case "underline":
                cg.fill(CGRect(x: 0, y: cell.height - thin, width: cell.width, height: thin))
            default:
                cg.addPath(rounded)
                cg.fillPath()
            }
        }.withRenderingMode(.alwaysTemplate)
        image.accessibilityLabel = label
        cursors[key] = image
        return .image(image, key: key)
    }

    private static var cursors: [String: UIImage] = [:]
}

/// The control behind `Segments`: it measures what its segments need at
/// one width whenever they are at one width, and takes widths by their
/// content while that is more than it has.
final class FittingSegmentedControl: UISegmentedControl {
    private var faces: [Segments.Face] = []
    /// What the segments need all as wide as the widest.
    private(set) var equalWidth: CGFloat = 0

    func show(_ new: [Segments.Face]) {
        guard new != faces else { return }
        faces = new
        removeAllSegments()
        for (index, face) in new.enumerated() {
            switch face {
            case .text(let title): insertSegment(withTitle: title, at: index, animated: false)
            case .image(let image, _): insertSegment(with: image, at: index, animated: false)
            }
        }
        apportionsSegmentWidthsByContent = false
        equalWidth = intrinsicContentSize.width
        setNeedsLayout()
    }

    override func layoutSubviews() {
        if !apportionsSegmentWidthsByContent { equalWidth = intrinsicContentSize.width }
        // Once it has a width: a change lays it out again, once.
        if bounds.width > 0 {
            let byContent = equalWidth > bounds.width
            if apportionsSegmentWidthsByContent != byContent { apportionsSegmentWidthsByContent = byContent }
        }
        super.layoutSubviews()
    }
}
