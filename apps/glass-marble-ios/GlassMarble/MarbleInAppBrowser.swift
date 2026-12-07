import SwiftUI
import UIKit
import WebKit

struct MarbleInAppBrowserModifier: ViewModifier {
    @State private var destination: BrowserDestination?

    func body(content: Content) -> some View {
        content
            .environment(\.openURL, OpenURLAction { url in
                guard ["http", "https"].contains(url.scheme?.lowercased() ?? "") else {
                    return .systemAction
                }
                destination = BrowserDestination(url: url)
                return .handled
            })
            .sheet(item: $destination) { destination in
                MarbleInAppBrowserSheet(url: destination.url)
            }
    }
}

extension View {
    func marbleInAppBrowser() -> some View {
        modifier(MarbleInAppBrowserModifier())
    }
}

private struct BrowserDestination: Identifiable {
    let id = UUID()
    let url: URL
}

private struct MarbleInAppBrowserSheet: View {
    @Environment(\.dismiss) private var dismiss
    @StateObject private var model: MarbleBrowserModel

    init(url: URL) {
        _model = StateObject(wrappedValue: MarbleBrowserModel(url: url))
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                MarbleBrowserWebView(webView: model.webView)
                Divider()
                HStack(spacing: 28) {
                    Button { model.webView.goBack() } label: {
                        Image(systemName: "chevron.backward")
                    }
                    .disabled(!model.webView.canGoBack)
                    Button { model.webView.goForward() } label: {
                        Image(systemName: "chevron.forward")
                    }
                    .disabled(!model.webView.canGoForward)
                    Spacer()
                    ShareLink(item: model.webView.url ?? model.initialURL) {
                        Image(systemName: "square.and.arrow.up")
                    }
                    Button {
                        UIApplication.shared.open(model.webView.url ?? model.initialURL)
                    } label: {
                        Image(systemName: "safari")
                    }
                    .accessibilityLabel("Open in Safari")
                }
                .font(.body.weight(.medium))
                .foregroundStyle(MarbleTheme.tint)
                .padding(.horizontal, 24)
                .padding(.vertical, 13)
            }
            .background(MarbleTheme.paper)
            .navigationTitle(model.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
    }
}

@MainActor
private final class MarbleBrowserModel: NSObject, ObservableObject {
    @Published private(set) var title = "Browser"
    let initialURL: URL
    let webView: WKWebView

    init(url: URL) {
        initialURL = url
        webView = WKWebView(frame: .zero)
        super.init()
        webView.navigationDelegate = self
        webView.load(URLRequest(url: url))
    }
}

extension MarbleBrowserModel: WKNavigationDelegate {
    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        title = webView.title?.isEmpty == false ? webView.title! : webView.url?.host ?? "Browser"
    }
}

private struct MarbleBrowserWebView: UIViewRepresentable {
    let webView: WKWebView

    func makeUIView(context: Context) -> WKWebView { webView }
    func updateUIView(_ uiView: WKWebView, context: Context) {}
}
