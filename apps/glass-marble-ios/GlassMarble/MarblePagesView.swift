import Charts
import SwiftUI
import UIKit

/// Owner-facing list of host Pages. Pages are durable documents, not chat
/// attachments, so the list keeps loading and error states explicit.
struct MarblePagesView: View {
    @EnvironmentObject private var store: MarbleStore
    @State private var pages: [MarblePage] = []
    @State private var loading = false
    @State private var loaded = false
    @State private var errorMessage: String?
    @State private var kindFilter = "all"

    private var filtered: [MarblePage] {
        let sorted = pages.sorted { ($0.updatedAt, $0.createdAt, $0.id) > ($1.updatedAt, $1.createdAt, $1.id) }
        guard kindFilter != "all" else { return sorted }
        return sorted.filter { $0.kind == kindFilter }
    }

    private var kinds: [String] {
        ["all"] + Array(Set(pages.map(\.kind))).sorted()
    }

    var body: some View {
        List {
            if pages.count > 1 || kindFilter != "all" {
                Picker("Kind", selection: $kindFilter) {
                    ForEach(kinds, id: \.self) { kind in
                        Text(kind == "all" ? "All" : kind.capitalized).tag(kind)
                    }
                }
                .pickerStyle(.menu)
                .marbleRowBackground()
            }
            if let errorMessage {
                Section {
                    Text(errorMessage)
                        .foregroundStyle(.secondary)
                    Button("Retry") { Task { await load() } }
                }
                .marbleRowBackground()
            } else if loading && pages.isEmpty {
                Section {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading pages…")
                            .foregroundStyle(.secondary)
                    }
                }
                .marbleRowBackground()
            } else if loaded && filtered.isEmpty {
                Section {
                    Text(kindFilter == "all" ? "No pages yet." : "No \(kindFilter) pages.")
                        .foregroundStyle(.secondary)
                } footer: {
                    Text("Pages Marble writes in chat appear here.")
                }
                .marbleRowBackground()
            } else {
                Section {
                    ForEach(filtered) { page in
                        NavigationLink {
                            MarblePageDetailView(summary: page)
                        } label: {
                            MarblePageRow(page: page)
                        }
                    }
                }
                .marbleRowBackground()
            }
        }
        .marbleFormBackground()
        .navigationTitle("Pages")
        .navigationBarTitleDisplayMode(.inline)
        .refreshable { await load() }
        .task { await load() }
    }

    private func load() async {
        guard let api = store.api else {
            errorMessage = "Connect to the host to see Pages."
            loaded = true
            return
        }
        loading = true
        errorMessage = nil
        defer { loading = false; loaded = true }
        do {
            pages = try await api.pages()
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "Pages could not be loaded."
        }
    }
}

private struct MarblePageRow: View {
    @EnvironmentObject private var store: MarbleStore
    let page: MarblePage

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline) {
                Text(page.title)
                    .font(MarbleFont.body)
                    .lineLimit(2)
                Spacer(minLength: 8)
                if page.isShared {
                    Image(systemName: "link")
                        .font(.caption)
                        .foregroundStyle(MarbleTheme.tint)
                        .accessibilityLabel("Shared")
                }
            }
            HStack(spacing: 6) {
                Text(page.kind.capitalized)
                Text("·")
                Text(ownerName)
                if page.updatedAt > 0 {
                    Text("·")
                    Text(Date(timeIntervalSince1970: TimeInterval(page.updatedAt) / 1000), style: .relative)
                }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            .lineLimit(1)
        }
        .padding(.vertical, 2)
    }

    private var ownerName: String {
        store.prism.marbles.first { $0.id == page.marbleId }?.name ?? (page.marbleId == "marble" ? "Marble" : page.marbleId.capitalized)
    }
}

/// One complete Page with native Markdown, tables, files and images.
struct MarblePageDetailView: View {
    @EnvironmentObject private var store: MarbleStore
    let summary: MarblePage
    @State private var page: MarblePage
    @State private var loading = false
    @State private var errorMessage: String?
    @State private var actionInFlight = false
    @State private var confirmingDelete = false
    @Environment(\.dismiss) private var dismiss

    init(summary: MarblePage) {
        self.summary = summary
        _page = State(initialValue: summary)
    }


    private var shareURL: URL? {
        guard page.isShared,
              let token = page.shareToken,
              !token.isEmpty,
              let base = store.endpoint?.baseURL,
              let escaped = token.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed)
        else { return nil }
        guard var components = URLComponents(url: base, resolvingAgainstBaseURL: false) else { return nil }
        components.path = "/api/pages/shared/\(escaped)"
        return components.url
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(page.title)
                        .font(.title3.weight(.semibold))
                        .fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: 7) {
                        Text(page.kind.capitalized)
                        Text("·")
                        Text(page.visibility == "shared" || page.isShared ? "Shared" : "Private")
                        if page.updatedAt > 0 {
                            Text("·")
                            Text(Date(timeIntervalSince1970: TimeInterval(page.updatedAt) / 1000), style: .date)
                        }
                    }
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    if let shareURL {
                        ShareLink(item: shareURL) {
                            Label("Copy or share public link", systemImage: "square.and.arrow.up")
                                .font(.footnote)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                if loading && page.blocks.isEmpty {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading page…").foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                } else if let errorMessage, page.blocks.isEmpty {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(errorMessage).foregroundStyle(.secondary)
                        Button("Retry") { Task { await load() } }
                    }
                } else if page.blocks.isEmpty {
                    Text("This page has no content yet.")
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(page.blocks) { block in
                        MarblePageBlockView(block: block)
                    }
                }
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 18)
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .marbleFormBackground()
        .navigationTitle("Page")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Menu {
                    Button(page.isShared ? "Stop sharing" : "Share page", systemImage: page.isShared ? "link.badge.minus" : "link") {
                        Task { await toggleShare() }
                    }
                    .disabled(actionInFlight)
                    Button("Delete page", systemImage: "trash", role: .destructive) {
                        confirmingDelete = true
                    }
                    .disabled(actionInFlight)
                } label: {
                    if actionInFlight { ProgressView().controlSize(.small) } else { Image(systemName: "ellipsis.circle") }
                }
                .accessibilityLabel("Page actions")
            }
        }
        .confirmationDialog("Delete this page?", isPresented: $confirmingDelete, titleVisibility: .visible) {
            Button("Delete page", role: .destructive) { Task { await deletePage() } }
            Button("Cancel", role: .cancel) {}
        }
        .task(id: summary.id) { await load() }
    }

    private func load() async {
        guard let api = store.api else {
            errorMessage = "Connect to the host to open this page."
            return
        }
        loading = true
        errorMessage = nil
        defer { loading = false }
        do {
            page = try await api.page(id: summary.id)
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The page could not be loaded."
        }
    }

    private func toggleShare() async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            page = page.isShared
                ? try await api.unsharePage(id: page.id, revision: page.revision)
                : try await api.sharePage(id: page.id, revision: page.revision)
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "Sharing could not be changed."
        }
    }

    private func deletePage() async {
        guard let api = store.api else { return }
        actionInFlight = true
        defer { actionInFlight = false }
        do {
            try await api.deletePage(id: page.id)
            dismiss()
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error) ?? "The page could not be deleted."
        }
    }
}

private struct MarblePageBlockView: View {
    let block: MarblePageBlock

    var body: some View {
        switch block.type {
        case "markdown", "text":
            MarbleMarkdownView(text: string("text") ?? string("markdown") ?? "")
                .textSelection(.enabled)
        case "image":
            MarblePageImageBlock(data: block.data)
        case "table":
            MarblePageTableBlock(data: block.data)
        case "chart":
            MarblePageChartBlock(data: block.data)
        case "metric":
            MarblePageMetricBlock(data: block.data)
        case "file":
            MarblePageFileBlock(data: block.data)
        default:
            if let text = string("text") {
                MarbleMarkdownView(text: text).textSelection(.enabled)
            } else {
                Text(block.data.summary)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
        }
    }

    private func string(_ key: String) -> String? {
        block.data.value(key)?.stringValue
    }
}

private struct MarblePageImageBlock: View {
    @EnvironmentObject private var store: MarbleStore
    let data: MarbleJSON
    @State private var image: UIImage?
    @State private var failed = false

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            if let image {
                Image(uiImage: image)
                    .resizable()
                    .scaledToFit()
                    .frame(maxWidth: .infinity)
                    .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
            } else if failed {
                Label("Image unavailable", systemImage: "photo")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            } else {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(Color.secondary.opacity(0.12))
                    .frame(maxWidth: .infinity)
                    .frame(height: 160)
                    .overlay { ProgressView() }
            }
            if let caption = data.value("caption")?.stringValue, !caption.isEmpty {
                Text(caption)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .task { await load() }
    }

    private func load() async {
        guard image == nil else { return }
        if let attachment = attachment {
            do {
                let bytes = try await store.loadAttachmentData(attachment)
                image = UIImage(data: bytes)
                failed = image == nil
            } catch {
                failed = true
            }
        } else if let urlString = data.value("url")?.stringValue,
                  let url = URL(string: urlString),
                  ["http", "https"].contains(url.scheme?.lowercased() ?? "") {
            do {
                let (bytes, _) = try await URLSession.shared.data(from: url)
                image = UIImage(data: bytes)
                failed = image == nil
            } catch {
                failed = true
            }
        } else {
            failed = true
        }
    }

    private var attachment: MarbleAttachment? {
        if case .object(let object) = data.value("attachment") {
            guard let id = object["id"]?.stringValue,
                  let scopeId = object["scopeId"]?.stringValue else { return nil }
            return MarbleAttachment(
                id: id,
                scopeId: scopeId,
                name: object["name"]?.stringValue ?? "image",
                mediaType: object["mediaType"]?.stringValue ?? "image/png",
                sizeBytes: UInt64(object["sizeBytes"]?.numberValue ?? 0),
                isImage: true,
                workspacePath: object["workspacePath"]?.stringValue,
                createdAt: UInt64(object["createdAt"]?.numberValue ?? 0)
            )
        }
        guard let id = data.value("attachmentId")?.stringValue,
              let scopeId = data.value("scopeId")?.stringValue ?? data.value("conversationId")?.stringValue
        else { return nil }
        return MarbleAttachment(
            id: id,
            scopeId: scopeId,
            name: data.value("name")?.stringValue ?? "image",
            mediaType: data.value("mediaType")?.stringValue ?? "image/png",
            sizeBytes: 0,
            isImage: true
        )
    }
}

private struct MarblePageTableBlock: View {
    let data: MarbleJSON

    var body: some View {
        let columns = strings("columns")
        let rows = rowStrings
        if columns.isEmpty && rows.isEmpty {
            Text(data.summary)
                .font(.footnote)
                .foregroundStyle(.secondary)
        } else {
            ScrollView(.horizontal, showsIndicators: false) {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 7) {
                    if !columns.isEmpty {
                        GridRow {
                            ForEach(columns.indices, id: \.self) { index in
                                Text(columns[index])
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Divider().gridCellUnsizedAxes(.horizontal)
                    }
                    ForEach(rows.indices, id: \.self) { rowIndex in
                        GridRow {
                            ForEach(rows[rowIndex].indices, id: \.self) { columnIndex in
                                Text(rows[rowIndex][columnIndex])
                                    .font(.footnote)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                    }
                }
                .padding(10)
            }
            .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
    }

    private func strings(_ key: String) -> [String] {
        guard case .array(let values) = data.value(key) else { return [] }
        return values.compactMap(\.stringValue)
    }

    private var rowStrings: [[String]] {
        guard case .array(let rows) = data.value("rows") else { return [] }
        return rows.compactMap { row in
            if case .array(let cells) = row {
                return cells.map { $0.stringValue ?? $0.summary }
            }
            return nil
        }
    }
}


private struct MarblePageMetricBlock: View {
    let data: MarbleJSON

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            if let label = data.value("label")?.stringValue ?? data.value("title")?.stringValue {
                Text(label)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text(data.value("value")?.stringValue ?? data.value("value")?.numberValue.map { Self.number($0) } ?? "—")
                    .font(.title2.weight(.semibold))
                if let unit = data.value("unit")?.stringValue, !unit.isEmpty {
                    Text(unit)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            if let caption = data.value("caption")?.stringValue ?? data.value("detail")?.stringValue,
               !caption.isEmpty {
                Text(caption)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private static func number(_ value: Double) -> String {
        value.rounded() == value ? String(Int(value)) : String(format: "%.2f", value)
    }
}

private struct MarblePageChartBlock: View {
    let data: MarbleJSON

    private struct Series: Identifiable {
        var name: String
        var values: [Double]
        var id: String { name }
    }

    var body: some View {
        let labels = stringArray(data.value("labels"))
        let series = parsedSeries
        VStack(alignment: .leading, spacing: 8) {
            if let title = data.value("title")?.stringValue, !title.isEmpty {
                Text(title)
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(.secondary)
            }
            if series.isEmpty {
                Text("No chart data")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            } else {
                Chart {
                    ForEach(series) { item in
                        ForEach(item.values.indices, id: \.self) { index in
                            let label = index < labels.count ? labels[index] : "\(index + 1)"
                            if chartKind == "bar" {
                                BarMark(
                                    x: .value("Index", label),
                                    y: .value(item.name, item.values[index])
                                )
                                .foregroundStyle(by: .value("Series", item.name))
                            } else if chartKind == "point" {
                                PointMark(
                                    x: .value("Index", label),
                                    y: .value(item.name, item.values[index])
                                )
                                .foregroundStyle(by: .value("Series", item.name))
                            } else {
                                LineMark(
                                    x: .value("Index", label),
                                    y: .value(item.name, item.values[index])
                                )
                                .foregroundStyle(by: .value("Series", item.name))
                            }
                        }
                    }
                }
                .frame(height: 190)
                .chartLegend(series.count > 1 ? .visible : .hidden)
            }
        }
        .padding(12)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private var chartKind: String {
        data.value("chartType")?.stringValue
            ?? data.value("chart")?.stringValue
            ?? data.value("kind")?.stringValue
            ?? "line"
    }

    private var parsedSeries: [Series] {
        if let seriesJSON = data.value("series"), case .array(let entries) = seriesJSON {
            let parsed: [Series] = entries.enumerated().compactMap { index, entry in
                if case .object(let object) = entry,
                   let values = object["values"], case .array(let rawValues) = values {
                    return Series(
                        name: object["name"]?.stringValue ?? "Series \(index + 1)",
                        values: rawValues.compactMap(\.numberValue)
                    )
                }
                return nil
            }
            if !parsed.isEmpty { return parsed }
        }
        if let values = data.value("values"), case .array(let rawValues) = values {
            return [Series(name: data.value("name")?.stringValue ?? "Value", values: rawValues.compactMap(\.numberValue))]
        }
        if let points = data.value("points"), case .array(let rawPoints) = points {
            let values: [Double] = rawPoints.compactMap { point in
                guard case .object(let object) = point else { return nil }
                return object["y"]?.numberValue ?? object["value"]?.numberValue
            }
            return values.isEmpty ? [] : [Series(name: data.value("name")?.stringValue ?? "Value", values: values)]
        }
        return []
    }

    private func stringArray(_ value: MarbleJSON?) -> [String] {
        guard let value, case .array(let entries) = value else { return [] }
        return entries.map { $0.stringValue ?? $0.summary }
    }
}

private struct MarblePageFileBlock: View {
    let data: MarbleJSON

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "doc")
                .foregroundStyle(MarbleTheme.tint)
                .frame(width: 24)
            VStack(alignment: .leading, spacing: 2) {
                Text(data.value("name")?.stringValue ?? data.value("path")?.stringValue ?? "File")
                    .font(MarbleFont.body)
                    .lineLimit(1)
                if let detail = data.value("mediaType")?.stringValue ?? data.value("workspacePath")?.stringValue,
                   !detail.isEmpty {
                    Text(detail)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(10)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }
}

private extension MarbleJSON {
    var numberValue: Double? {
        if case .number(let value) = self { return value }
        return nil
    }
}
