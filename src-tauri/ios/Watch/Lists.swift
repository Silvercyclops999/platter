// Up next and Library: plain lists of rows. Tapping a row plays it on the
// iPhone and goes back to Now playing.

import SwiftUI

struct QueueScreen: View {
    @EnvironmentObject private var model: WatchModel
    let done: () -> Void

    var body: some View {
        RowsView(load: model.queue, empty: "Nothing up next", retry: model.loadQueue) { rows in
            Section {
                ForEach(rows) { row in
                    RowButton(row: row) {
                        model.jump(row)
                        done()
                    }
                }
            }
        }
        .navigationTitle("Up next")
        .onAppear(perform: model.loadQueue)
    }
}

struct LibraryScreen: View {
    @EnvironmentObject private var model: WatchModel
    let done: () -> Void

    var body: some View {
        RowsView(load: model.library, empty: "Nothing here yet", retry: model.loadLibrary) { sections in
            ForEach(sections) { section in
                Section {
                    ForEach(section.rows) { row in
                        RowButton(row: row) {
                            model.play(row)
                            done()
                        }
                    }
                } header: {
                    if let title = section.title {
                        Text(title)
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(Shelf.muted)
                            .textCase(nil)
                    }
                }
            }
        }
        .navigationTitle("Library")
        .onAppear(perform: model.loadLibrary)
    }
}

private struct RowsView<T: Equatable, Content: View>: View {
    let load: Loadable<T>
    let empty: String
    let retry: () -> Void
    @ViewBuilder let content: (T) -> Content

    var body: some View {
        Group {
            switch load {
            case .idle, .loading:
                ProgressView()
                    .tint(Shelf.brass)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .failed(let why):
                VStack(spacing: 10) {
                    Text(why)
                        .font(.system(size: 14))
                        .foregroundStyle(Shelf.secondary)
                        .multilineTextAlignment(.center)
                    Button("Try again", action: retry)
                        .foregroundStyle(Shelf.brass)
                }
                .padding(.horizontal, 8)
            case .ready(let value):
                if isEmpty(value) {
                    Text(empty)
                        .font(.system(size: 14))
                        .foregroundStyle(Shelf.secondary)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    List { content(value) }
                }
            }
        }
        .containerBackground(Shelf.base, for: .navigation)
    }

    private func isEmpty(_ value: T) -> Bool {
        if let rows = value as? [Row] { return rows.isEmpty }
        if let sections = value as? [RowSection] { return sections.allSatisfy { $0.rows.isEmpty } }
        return false
    }
}

private struct RowButton: View {
    let row: Row
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 2) {
                Text(row.title)
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Shelf.text)
                    .lineLimit(2)
                if let sub = row.subtitle, !sub.isEmpty {
                    Text(sub)
                        .font(.system(size: 12))
                        .foregroundStyle(Shelf.muted)
                        .lineLimit(1)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, 3)
        }
        .listRowBackground(
            RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Shelf.raised)
        )
    }
}
