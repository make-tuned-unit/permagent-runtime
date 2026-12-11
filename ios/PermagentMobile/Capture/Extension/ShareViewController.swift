// The Share Extension's entry point. The ONLY file that touches
// NSExtensionContext / NSItemProvider.
//
// Extension rules it keeps (spec 6.1): no UIApplication, no host-app launch,
// no network, no token. It loads the attachments, hands plain values to the
// model, and on Save the model writes to the App Group store and calls back.
// Compiled with APPLICATION_EXTENSION_API_ONLY, so a stray UIApplication.shared
// is a build error, not a review comment.

import SwiftUI
import UIKit
import UniformTypeIdentifiers

final class ShareViewController: UIViewController {
    private let model = CaptureShareModel()
    private var loadTask: Task<Void, Never>?

    override func viewDidLoad() {
        super.viewDidLoad()
        model.onFinish = { [weak self] in self?.extensionContext?.completeRequest(returningItems: nil) }
        model.onCancel = { [weak self] in
            self?.loadTask?.cancel()
            self?.extensionContext?.cancelRequest(withError: NSError(domain: NSCocoaErrorDomain, code: NSUserCancelledError))
        }

        let host = UIHostingController(rootView: CaptureShareView(model: model))
        addChild(host)
        host.view.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(host.view)
        NSLayoutConstraint.activate([
            host.view.topAnchor.constraint(equalTo: view.topAnchor),
            host.view.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            host.view.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            host.view.trailingAnchor.constraint(equalTo: view.trailingAnchor),
        ])
        host.didMove(toParent: self)

        let items = (extensionContext?.inputItems as? [NSExtensionItem]) ?? []
        loadTask = Task { [model] in
            let (reps, context) = await Self.load(items)
            if Task.isCancelled { return }
            model.begin(items: reps, contextText: context)
        }
    }

    /// Every representation of every attachment. Each load is bounded: a
    /// provider that never answers must not hold the sheet open forever.
    private static func load(_ items: [NSExtensionItem]) async -> ([LoadedRepresentation], String?) {
        var reps: [LoadedRepresentation] = []
        for item in items {
            for provider in item.attachments ?? [] {
                // A provider usually offers several representations of one
                // thing. Take the URL one if present, else text; both are kept
                // as values and the parser decides.
                // First type that loads wins: public.plain-text conforms to
                // public.text, so loading both would read the same text twice.
                for type in [UTType.url, UTType.plainText, UTType.text] where provider.hasItemConformingToTypeIdentifier(type.identifier) {
                    let rep = await loadOne(provider, type: type)
                    reps.append(rep)
                    if case .failed = rep { continue }
                    break
                }
            }
        }
        // The extension item's own text (a page title, a post caption) is
        // third-party text too; the parser treats it that way.
        let context = items.compactMap { $0.attributedContentText?.string }
            .first { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        return (reps, context)
    }

    /// Resumes a continuation exactly once, from whichever of {the provider's
    /// callback, the timeout} gets there first.
    private final class Once: @unchecked Sendable {
        private let lock = NSLock()
        private var cont: CheckedContinuation<LoadedRepresentation, Never>?
        init(_ cont: CheckedContinuation<LoadedRepresentation, Never>) { self.cont = cont }
        func resume(_ value: LoadedRepresentation) {
            lock.lock(); let c = cont; cont = nil; lock.unlock()
            c?.resume(returning: value)
        }
    }

    private static func loadOne(_ provider: NSItemProvider, type: UTType) async -> LoadedRepresentation {
        await withCheckedContinuation { cont in
            let once = Once(cont)
            // A provider that never answers must not hold the sheet open.
            Task { try? await Task.sleep(for: .seconds(5)); once.resume(.failed("timed out")) }
            provider.loadItem(forTypeIdentifier: type.identifier, options: nil) { item, error in
                if let error { once.resume(.failed(error.localizedDescription)); return }
                switch item {
                case let url as URL: once.resume(.url(url.absoluteString))
                case let s as String: once.resume(type == .url ? .url(s) : .text(s))
                case let a as NSAttributedString: once.resume(.text(a.string))
                case let d as Data:
                    if let s = String(data: d, encoding: .utf8) { once.resume(type == .url ? .url(s) : .text(s)) }
                    else { once.resume(.failed("undecodable data")) }
                default: once.resume(.failed("unsupported representation"))
                }
            }
        }
    }
}
