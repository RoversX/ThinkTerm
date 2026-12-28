import SwiftUI
import UIKit
import QuartzCore

/// UIKit lays out the view. wgpu configures a separate Metal layer so that
/// its render thread never changes properties on a UIView's backing layer.
final class MetalLayerView: UIView {
    weak var model: TerminalModel?
    private let metalLayer = CAMetalLayer()
    private var pendingResize: DispatchWorkItem?
    private var keyboardResizeAfter: CFTimeInterval = 0
    private var terminalKeyboardDocked = false
    private var viewportBeforeKeyboard: (pixels: CGSize, windowSize: CGSize, scale: CGFloat)?
    private var requestedSize = CGSize.zero
    private var requestedScale: CGFloat = 0
    private var nextColumnResize: CFTimeInterval = 0
    private var flushColumnResize = false

    var resizingColumns = false {
        didSet {
            guard resizingColumns != oldValue else { return }
            // Use the bounds after layout, including the last movement on lift.
            pendingResize?.cancel()
            pendingResize = nil
            flushColumnResize = true
            setNeedsLayout()
        }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        clipsToBounds = true
        // Keep the last terminal frame at its native scale until the resized drawable arrives.
        metalLayer.contentsGravity = metalLayer.contentsAreFlipped() ? .bottomLeft : .topLeft
        layer.addSublayer(metalLayer)
        NotificationCenter.default.addObserver(
            self, selector: #selector(keyboardWillMove(_:)),
            name: UIResponder.keyboardWillChangeFrameNotification, object: nil
        )
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            report()
        } else {
            removeSurface()
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        report()
    }

    @objc private func keyboardWillMove(_ note: Notification) {
        guard let window, let screen = note.object as? UIScreen, screen === window.screen,
              let duration = note.userInfo?[UIResponder.keyboardAnimationDurationUserInfoKey] as? Double else { return }
        keyboardResizeAfter = CACurrentMediaTime() + duration
        if let end = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect,
           let model, model.layer === metalLayer {
            let docked = KeyboardCover.height(end, in: window) > 0
            let hiding = terminalKeyboardDocked && !docked
            terminalKeyboardDocked = docked && (terminalKeyboardDocked || model.inputView?.isFirstResponder == true)
            if hiding, let previous = viewportBeforeKeyboard {
                // UIKit may already have expanded the view. Compare against the
                // drawable that is on screen and paint ahead of the moving clip.
                let drawable = metalLayer.drawableSize
                if !model.panelOpen, previous.windowSize == window.bounds.size, previous.scale == screen.scale,
                   previous.pixels.width == requestedSize.width, previous.pixels.width == drawable.width,
                   previous.pixels.height > drawable.height {
                    model.surfaceReady(metalLayer, width: Int(previous.pixels.width), height: Int(previous.pixels.height), scale: Double(previous.scale))
                    scheduleResize()
                    return
                }
            }
        }
        if pendingResize != nil { scheduleResize() }
    }

    private func report() {
        guard let window else { return }
        let scale = window.screen.scale
        let size = CGSize(width: (bounds.width * scale).rounded(), height: (bounds.height * scale).rounded())
        let frame = size.width > 0 && size.height > 0 ? bounds : .zero
        if metalLayer.frame != frame || metalLayer.contentsScale != scale {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            metalLayer.frame = frame
            metalLayer.contentsScale = scale
            CATransaction.commit()
        }
        guard size.width > 0, size.height > 0 else {
            pendingResize?.cancel()
            pendingResize = nil
            requestedSize = .zero
            viewportBeforeKeyboard = nil
            return
        }

        if !flushColumnResize, size == requestedSize, scale == requestedScale {
            if pendingResize == nil, model?.shouldRetrySurface(metalLayer) == true { applySize() }
            return
        }
        let first = requestedSize == .zero
        requestedSize = size
        requestedScale = scale
        if first || flushColumnResize {
            flushColumnResize = false
            applySize()
        } else {
            scheduleResize()
        }
    }

    private func scheduleResize() {
        let now = CACurrentMediaTime()
        let delay: CFTimeInterval
        if resizingColumns {
            // One timer reads the latest requestedSize. Further moves don't
            // postpone it, even if the finger never stops moving.
            guard pendingResize == nil else { return }
            delay = nextColumnResize - now
            if delay <= 0 { applySize(); return }
        } else {
            pendingResize?.cancel()
            // UIKit can pause between its first safe-area update and the keyboard slide.
            delay = max(0.08, keyboardResizeAfter - now)
        }
        let work = DispatchWorkItem { [weak self] in
            guard let self, model?.layer === metalLayer else { return }
            applySize()
        }
        pendingResize = work
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    private func applySize() {
        pendingResize = nil
        guard let window, let model else { return }
        if resizingColumns { nextColumnResize = CACurrentMediaTime() + 0.05 }
        if !terminalKeyboardDocked, !model.panelOpen {
            viewportBeforeKeyboard = (requestedSize, window.bounds.size, requestedScale)
        }
        model.surfaceReady(metalLayer, width: Int(requestedSize.width), height: Int(requestedSize.height), scale: Double(requestedScale))
    }

    func removeSurface() {
        pendingResize?.cancel()
        pendingResize = nil
        flushColumnResize = false
        requestedSize = .zero
        keyboardResizeAfter = 0
        terminalKeyboardDocked = false
        viewportBeforeKeyboard = nil
        model?.surfaceGone(metalLayer)
    }
}

struct MetalView: UIViewRepresentable {
    @EnvironmentObject var model: TerminalModel
    let resizingColumns: Bool

    func makeUIView(context: Context) -> MetalLayerView {
        let view = MetalLayerView()
        view.model = model
        return view
    }

    func updateUIView(_ uiView: MetalLayerView, context: Context) {
        uiView.resizingColumns = resizingColumns
        let background = UIColor(model.background)
        if uiView.backgroundColor != background { uiView.backgroundColor = background }
    }

    static func dismantleUIView(_ uiView: MetalLayerView, coordinator: ()) {
        uiView.removeSurface()
    }
}
