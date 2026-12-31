// Up next and Library: plain lists of rows. Tapping a row plays it (on the
// iPhone, or on the watch for the songs kept here) and goes back to Now
// playing. Swiping a row keeps it on the watch, or takes it off.

import SwiftUI

struct QueueScreen: View {
    @EnvironmentObject private var model: WatchModel
    let done: () -> Void

    var body: some View {
        Group {
            if model.local {
                RowsView(load: .ready(model.localQueue), empty: "Nothing up next", retry: {}) { rows in
                    Section { ForEach(rows) { row in RowButton(row: row) { model.jump(row); done() } } }
                }
            } else {
                RowsView(load: model.queue, empty: "Nothing up next", retry: model.loadQueue) { rows in
                    Section { ForEach(rows) { row in RowButton(row: row) { model.jump(row); done() } } }
                }
            }
        }
        .navigationTitle("Up next")
        .onAppear { if !model.local { model.loadQueue() } }
    }
}

struct LibraryScreen: View {
    @EnvironmentObject private var model: WatchModel
    let done: () -> Void

    var body: some View {
        Group {
            if model.kept.items.isEmpty {
                RowsView(load: model.library, empty: "Nothing here yet", retry: model.loadLibrary) { sections in
                    PhoneSections(sections: sections, done: done)
                }
            } else {
                // The songs on the watch always show, phone or not.
                List {
                    KeptSection(done: done)
                    switch model.library {
                    case .ready(let sections):
                        PhoneSections(sections: sections, done: done)
                    case .idle, .loading:
                        ProgressView().tint(Shelf.brass).frame(maxWidth: .infinity).listRowBackground(Color.clear)
                    case .failed(let why):
                        // With the phone away, only the watch's own songs show.
                        if model.reachable {
                            Button(action: model.loadLibrary) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(why).font(.system(size: 13)).foregroundStyle(Shelf.muted)
                                    Text("Try again").font(.system(size: 14, weight: .medium)).foregroundStyle(Shelf.brass)
                                }
                            }
                            .listRowBackground(Color.clear)
                        }
                    }
                }
                .containerBackground(Shelf.base, for: .navigation)
            }
        }
        .navigationTitle("Library")
        .onAppear(perform: model.loadLibrary)
    }
}

/// What's kept on the watch: tap plays it here, swipe takes it off.
private struct KeptSection: View {
    @EnvironmentObject private var model: WatchModel
    let done: () -> Void

    var body: some View {
        Section {
            ForEach(model.kept.items) { item in
                RowButton(row: Row(title: item.title, subtitle: subtitle(item), key: item.key)) {
                    model.playKept(item)
                    done()
                }
                .swipeActions {
                    Button(role: .destructive) { model.unkeep(item) } label: {
                        Label("Remove from watch", systemImage: "minus.circle")
                    }
                }
            }
        } header: {
            SectionTitle(text: "On this watch")
        }
    }

    private func subtitle(_ item: KeptItem) -> String {
        let here = model.demo == nil ? SongShelf.shared.onWatch(item) : item.songs.count
        let all = item.total
        if here >= all { return all == 1 ? "1 song" : "\(all) songs" }
        return "\(here) of \(all) on the watch"
    }
}

private struct PhoneSections: View {
    @EnvironmentObject private var model: WatchModel
    let sections: [RowSection]
    let done: () -> Void

    var body: some View {
        ForEach(sections) { section in
            Section {
                ForEach(section.rows) { row in
                    RowButton(row: row) {
                        model.play(row)
                        done()
                    }
                    .swipeActions {
                        if row.keep == true {
                            Button { model.keep(row) } label: {
                                Label("Keep on watch", systemImage: "applewatch")
                            }
                            .tint(Shelf.brass)
                        }
                    }
                }
            } header: {
                if let title = section.title { SectionTitle(text: title) }
            }
        }
    }
}

private struct SectionTitle: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(Shelf.muted)
            .textCase(nil)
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
