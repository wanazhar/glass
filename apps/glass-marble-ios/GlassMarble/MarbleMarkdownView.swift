import LinkPresentation
import SwiftUI
import UIKit

/// Native rendering of a reply's Markdown: quotes, lists, tables, code, and
/// links. Parsing lives in `MarbleMarkdown`; this view only draws its blocks,
/// so it can be swapped for the shared rich components when they land.
struct MarbleMarkdownView: View, Equatable {
    var text: String
    var font: Font = MarbleFont.body
    var color: Color = MarbleTheme.ink

    var body: some View {
        MarbleMarkdownBlocks(blocks: MarbleMarkdown.parse(text), font: font, color: color)
    }

    static func inline(_ value: String) -> AttributedString {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace,
            failurePolicy: .returnPartiallyParsedIfPossible
        )
        let readable = MarbleMath.inline(in: MarbleMarkdown.flankingFixed(value))
        var text = (try? AttributedString(markdown: readable, options: options)) ?? AttributedString(readable)
        for run in Array(text.runs) {
            if var intent = run.inlinePresentationIntent, intent.contains(.stronglyEmphasized) {
                intent.remove(.stronglyEmphasized)
                intent.insert(.emphasized)
                text[run.range].inlinePresentationIntent = intent
            }
        }
        return text
    }
}

private struct MarbleMarkdownBlocks: View {
    var blocks: [MarbleMarkdownBlock]
    var font: Font
    var color: Color

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                view(for: block)
            }
        }
        .lineSpacing(2)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private func view(for block: MarbleMarkdownBlock) -> some View {
        switch block {
        case .paragraph(let value):
            VStack(alignment: .leading, spacing: 8) {
                Text(MarbleMarkdownView.inline(value))
                    .font(font)
                    .foregroundStyle(color)
                    .fixedSize(horizontal: false, vertical: true)
                ForEach(Array(MarbleOutputPresentation.links(in: value).prefix(2).enumerated()), id: \.offset) { _, link in
                    MarbleLinkPreviewCard(link: link)
                }
            }
        case .heading(let level, let value):
            Text(MarbleMarkdownView.inline(value))
                .font(level == 1 ? MarbleFont.headline : MarbleFont.subheadlineSemibold)
                .foregroundStyle(color)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityAddTraits(.isHeader)
        case .quote(let inner):
            HStack(alignment: .top, spacing: 10) {
                RoundedRectangle(cornerRadius: 1.5)
                    .fill(Color(.tertiaryLabel))
                    .frame(width: 3)
                MarbleMarkdownBlocks(blocks: inner, font: font, color: .secondary)
            }
            .fixedSize(horizontal: false, vertical: true)
        case .list(_, let items):
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        if let checked = item.checked {
                            Image(systemName: checked ? "checkmark.square.fill" : "square")
                                .foregroundStyle(checked ? Color.accentColor : .secondary)
                        } else {
                            Text(item.marker)
                                .foregroundStyle(.secondary)
                                .monospacedDigit()
                        }
                        Text(MarbleMarkdownView.inline(item.text))
                            .foregroundStyle(color)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .font(font)
                    .padding(.leading, CGFloat(min(item.level, 3)) * 12)
                }
            }
        case .code(let language, let code):
            MarbleCodeBlock(code: code, language: language)
        case .math(let value):
            Text(value)
                .font(font)
                .multilineTextAlignment(.center)
                .padding(.vertical, 4)
                .frame(maxWidth: .infinity)
        case .table(let header, let alignments, let rows):
            MarbleTableBlock(header: header, alignments: alignments, rows: rows)
        case .rule:
            Divider()
        }
    }
}

private struct MarbleCodeBlock: View {
    var code: String
    var language: String
    @State private var copied = false
    @State private var overflows = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(language.isEmpty ? "code" : language)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if overflows {
                    Image(systemName: "arrow.left.and.right")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Scrolls horizontally")
                }
                Button {
                    UIPasteboard.general.string = code
                    copied = true
                    Task {
                        try? await Task.sleep(for: .seconds(1.5))
                        copied = false
                    }
                } label: {
                    Image(systemName: copied ? "checkmark" : "doc.on.doc")
                        .font(.footnote)
                        .frame(width: 44, height: 44)
                        .contentShape(Capsule())
                }
                .buttonStyle(.borderless)
                .accessibilityLabel(copied ? "Copied" : "Copy code")
            }
            .padding(.leading, 12)
            Divider()
            ScrollView(.horizontal) {
                Text(highlightedCode)
                    .font(.system(.footnote, design: .monospaced))
                    .fixedSize(horizontal: true, vertical: true)
                    .textSelection(.enabled)
                    .padding(12)
            }
            .defaultScrollAnchor(.leading)
            .onScrollGeometryChange(for: Bool.self) { geometry in
                geometry.contentSize.width > geometry.containerSize.width + 1
            } action: { _, value in
                overflows = value
            }
            .accessibilityIdentifier("chat.code")
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(MarbleTheme.card, in: MarbleTheme.panel)
        .clipShape(MarbleTheme.panel)
    }

    private var highlightedCode: AttributedString {
        var result = AttributedString()
        for token in MarbleCodeHighlight.tokens(in: code) {
            var part = AttributedString(token.text)
            switch token.kind {
            case .plain: part.foregroundColor = MarbleTheme.ink
            case .keyword: part.foregroundColor = MarbleTheme.tint
            case .string: part.foregroundColor = MarbleTheme.marble(hue: 146, brightness: 0.48)
            case .comment: part.foregroundColor = MarbleTheme.muted
            case .number: part.foregroundColor = MarbleTheme.marble(hue: 28, brightness: 0.52)
            }
            result += part
        }
        return result
    }
}

private struct MarbleLinkPreviewCard: View {
    @Environment(\.openURL) private var openURL
    @State private var metadata: LPLinkMetadata?
    @State private var image: UIImage?
    let link: MarbleDetectedLink

    private var url: URL? { URL(string: link.url) }

    var body: some View {
        Button {
            if let url { openURL(url) }
        } label: {
            HStack(spacing: 10) {
                if let image {
                    Image(uiImage: image)
                        .resizable()
                        .scaledToFill()
                        .frame(width: 52, height: 52)
                        .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                } else {
                    Image(systemName: "link")
                        .font(.title3)
                        .foregroundStyle(MarbleTheme.tint)
                        .frame(width: 52, height: 52)
                        .background(MarbleTheme.wash, in: RoundedRectangle(cornerRadius: 9))
                }
                VStack(alignment: .leading, spacing: 3) {
                    Text(metadata?.title ?? link.title ?? url?.host ?? link.url)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(MarbleTheme.ink)
                        .lineLimit(2)
                    Text(url?.host ?? link.url)
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.muted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
                Image(systemName: "arrow.up.right")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(MarbleTheme.muted)
            }
            .padding(9)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MarbleTheme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .contentShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Open link preview for \(link.title ?? url?.host ?? link.url)")
        .task(id: link.url) { await loadMetadata() }
    }

    private func loadMetadata() async {
        guard let url else { return }
        do {
            let provider = LPMetadataProvider()
            let result = try await provider.startFetchingMetadata(for: url)
            guard !Task.isCancelled else { return }
            metadata = result
            if let provider = result.imageProvider {
                image = await withCheckedContinuation { continuation in
                    _ = provider.loadObject(ofClass: UIImage.self) { object, _ in
                        continuation.resume(returning: object as? UIImage)
                    }
                }
            }
        } catch {
            metadata = nil
        }
    }
}

struct MarbleCappedOutput: View {
    @State private var expanded = false
    let text: String

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ScrollView {
                MarbleMarkdownView(text: expanded ? text : MarbleOutputPresentation.preview(text))
                    .equatable()
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: expanded ? 520 : 260)
            Button(expanded ? "Show less" : "Show more") { expanded.toggle() }
                .font(.footnote.weight(.medium))
                .foregroundStyle(MarbleTheme.tint)
                .buttonStyle(.plain)
        }
    }
}

private struct MarbleTableBlock: View {
    var header: [String]
    var alignments: [MarbleMarkdownAlignment]
    var rows: [[String]]

    var body: some View {
        ScrollView(.horizontal) {
            Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 8) {
                GridRow {
                    ForEach(Array(header.enumerated()), id: \.offset) { column, cell in
                        Text(MarbleMarkdownView.inline(cell))
                            .font(.subheadline.weight(.semibold))
                            .gridColumnAlignment(alignment(column))
                    }
                }
                Divider()
                ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                    GridRow {
                        ForEach(Array(row.enumerated()), id: \.offset) { _, cell in
                            Text(MarbleMarkdownView.inline(cell))
                                .font(.subheadline)
                        }
                    }
                }
            }
            .padding(12)
        }
        .background(MarbleTheme.card, in: MarbleTheme.panel)
    }

    private func alignment(_ column: Int) -> HorizontalAlignment {
        switch alignments.indices.contains(column) ? alignments[column] : .leading {
        case .leading: .leading
        case .center: .center
        case .trailing: .trailing
        }
    }
}
