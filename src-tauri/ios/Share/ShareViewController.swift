import UIKit
import UniformTypeIdentifiers

/// Platter in the Share menu. Another app shares a song, album or artist link
/// (or text with one in it); this opens Platter on Search with it, through
/// platter://open?url=, the same way pasting the link into Search works.
/// Nothing is kept here: the app does the looking up.
@objc(ShareViewController)
final class ShareViewController: UIViewController {
    private var started = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .clear
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard !started else { return }
        started = true
        Task { @MainActor in
            guard let shared = await sharedText(), let url = ShareLink.openURL(for: shared) else {
                tell("Share a song, album or artist link to open it in Platter.")
                return
            }
            if await openInApp(url) {
                extensionContext?.completeRequest(returningItems: nil)
            } else {
                tell("Couldn't open Platter. Copy the link and paste it into Search instead.")
            }
        }
    }

    /// The first link shared, or else the first text.
    private func sharedText() async -> String? {
        let providers = (extensionContext?.inputItems as? [NSExtensionItem] ?? []).flatMap { $0.attachments ?? [] }
        for p in providers where p.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
            if let item = try? await p.loadItem(forTypeIdentifier: UTType.url.identifier) {
                if let url = item as? URL, !url.isFileURL { return url.absoluteString }
                if let s = item as? String { return s }
                if let d = item as? Data, let s = String(data: d, encoding: .utf8) { return s }
            }
        }
        for p in providers where p.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
            if let item = try? await p.loadItem(forTypeIdentifier: UTType.plainText.identifier) {
                if let s = item as? String { return s }
                if let d = item as? Data, let s = String(data: d, encoding: .utf8) { return s }
            }
        }
        return nil
    }

    /// Extensions can't open apps through the usual call, so ask the app
    /// itself, found up the responder chain, by name. Only the app: a window
    /// scene answers the same name but takes other options. True once the
    /// app says the link opened.
    private func openInApp(_ url: URL) async -> Bool {
        typealias Done = @convention(block) (Bool) -> Void
        typealias Open = @convention(c) (NSObject, Selector, NSURL, NSDictionary, Done?) -> Void
        let selector = NSSelectorFromString("openURL:options:completionHandler:")
        var responder: UIResponder? = self
        while let r = responder {
            if r is UIApplication, r.responds(to: selector), let imp = r.method(for: selector) {
                let open = unsafeBitCast(imp, to: Open.self)
                return await withCheckedContinuation { (finished: CheckedContinuation<Bool, Never>) in
                    let done: Done = { ok in finished.resume(returning: ok) }
                    open(r, selector, url as NSURL, NSDictionary(), done)
                }
            }
            responder = r.next
        }
        return false
    }

    private func tell(_ message: String) {
        let alert = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "OK", style: .default) { [weak self] _ in
            self?.extensionContext?.completeRequest(returningItems: nil)
        })
        present(alert, animated: true)
    }
}

/// Builds the link that opens Platter on Search.
enum ShareLink {
    /// The app reads at most this many characters.
    static let maxText = 2000

    static func openURL(for shared: String) -> URL? {
        let text = shared.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        // The app counts characters as Unicode scalars.
        var cut = String.UnicodeScalarView()
        cut.append(contentsOf: text.unicodeScalars.prefix(maxText))
        // Only letters, digits and -._~ stay as they are, so the link survives whole.
        let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~")
        guard let encoded = String(cut).addingPercentEncoding(withAllowedCharacters: allowed) else { return nil }
        return URL(string: "platter://open?url=\(encoded)")
    }
}
