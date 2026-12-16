import SwiftUI
import UIKit

/// A scroll-view-backed image viewer. UIKit's zoom anchoring keeps the point
/// between the owner's fingers fixed while scaling, and the same scroll view
/// supplies panning once the image is larger than the viewport.
struct MarbleZoomableImageView: UIViewRepresentable {
    let image: UIImage
    var accessibilityLabel: String = "Zoomable attachment"

    func makeUIView(context: Context) -> MarbleImageZoomScrollView {
        let view = MarbleImageZoomScrollView()
        view.accessibilityLabel = accessibilityLabel
        view.setImage(image)
        return view
    }

    func updateUIView(_ uiView: MarbleImageZoomScrollView, context: Context) {
        uiView.accessibilityLabel = accessibilityLabel
        uiView.setImage(image)
    }
}

final class MarbleImageZoomScrollView: UIScrollView, UIScrollViewDelegate {
    private let imageView = UIImageView()
    private var imageIdentity: ObjectIdentifier?
    private var needsInitialFit = true

    override init(frame: CGRect) {
        super.init(frame: frame)
        delegate = self
        minimumZoomScale = 1
        maximumZoomScale = 5
        showsVerticalScrollIndicator = false
        showsHorizontalScrollIndicator = false
        bouncesZoom = true
        alwaysBounceVertical = false
        alwaysBounceHorizontal = false
        contentInsetAdjustmentBehavior = .never
        backgroundColor = .clear
        imageView.contentMode = .scaleAspectFit
        imageView.isUserInteractionEnabled = false
        addSubview(imageView)

        let doubleTap = UITapGestureRecognizer(target: self, action: #selector(handleDoubleTap(_:)))
        doubleTap.numberOfTapsRequired = 2
        addGestureRecognizer(doubleTap)
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
    }

    func setImage(_ image: UIImage) {
        let identity = ObjectIdentifier(image)
        guard identity != imageIdentity || imageView.image == nil else { return }
        imageIdentity = identity
        imageView.image = image
        imageView.frame = CGRect(origin: .zero, size: image.size)
        contentSize = image.size
        needsInitialFit = true
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        fitImageIfNeeded()
        centerImageInViewport()
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? {
        imageView
    }

    func scrollViewDidZoom(_ scrollView: UIScrollView) {
        centerImageInViewport()
    }

    private func fitImageIfNeeded() {
        guard let image = imageView.image, bounds.width > 0, bounds.height > 0, image.size.width > 0, image.size.height > 0 else { return }
        let widthScale = bounds.width / image.size.width
        let heightScale = bounds.height / image.size.height
        let fitScale = min(widthScale, heightScale)
        guard fitScale.isFinite, fitScale > 0 else { return }
        if abs(minimumZoomScale - fitScale) > 0.0001 {
            minimumZoomScale = fitScale
            maximumZoomScale = max(fitScale * 6, 1)
        }
        if needsInitialFit || zoomScale < fitScale {
            zoomScale = fitScale
            needsInitialFit = false
        } else {
            // Keep the same content under the same viewport point across a rotation.
            zoomScale = min(max(zoomScale, minimumZoomScale), maximumZoomScale)
        }
    }

    private func centerImageInViewport() {
        let contentWidth = contentSize.width * zoomScale
        let contentHeight = contentSize.height * zoomScale
        let horizontal = max((bounds.width - contentWidth) / 2, 0)
        let vertical = max((bounds.height - contentHeight) / 2, 0)
        let inset = UIEdgeInsets(top: vertical, left: horizontal, bottom: vertical, right: horizontal)
        if contentInset != inset { contentInset = inset }
    }

    @objc private func handleDoubleTap(_ recognizer: UITapGestureRecognizer) {
        let fit = minimumZoomScale
        if zoomScale > fit * 1.01 {
            setZoomScale(fit, animated: true)
            return
        }
        let target = min(maximumZoomScale, fit * 2.5)
        let point = recognizer.location(in: imageView)
        let width = bounds.width / target
        let height = bounds.height / target
        zoom(
            to: CGRect(
                x: point.x - width / 2,
                y: point.y - height / 2,
                width: width,
                height: height
            ),
            animated: true
        )
    }
}
