// Standalone investigation. This target is never linked by the player.
// Both the main resource and the negative-test URLs use local custom schemes.
import AppKit
import WebKit

private final class HostButton: NSButton {
    override var acceptsFirstResponder: Bool { true }
}

@MainActor
private final class Probe: NSObject, NSWindowDelegate, WKNavigationDelegate,
                           WKScriptMessageHandlerWithReply, WKURLSchemeHandler {
    private let window = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: 560, height: 548),
        styleMask: [.titled, .closable], backing: .buffered, defer: false)
    private let enter = HostButton()
    private let next = HostButton()
    private let remove = HostButton()
    private let status = NSTextField(labelWithString: "")
    private let manual = CommandLine.arguments.contains("--manual")
    private var live: WKWebView?
    private var url: URL?
    private var loading = false
    private var loaded = false
    private var busy = false
    private var retiring = false
    private var issued = 0
    private var revoked = 0
    private var blockedLinks = 0
    private var returnCount = 0
    private var staleChecks = 0
    private var rotated = 0
    private var lateMessages = [String]()
    private var focusReturns = [String]()
    private var fallbackReasons = [String]()

    func start() {
        window.title = "离线三维预览 · 独立验证"
        window.delegate = self
        window.isReleasedWhenClosed = false
        window.isRestorable = false
        for (button, title, action, x) in [
            (enter, "进入模型", #selector(enterPage), 12),
            (next, "下一页", #selector(changePage), 180),
            (remove, "撤销预览", #selector(revoke), 345),
        ] {
            button.title = title
            button.target = self
            button.action = action
            button.bezelStyle = .rounded
            button.frame = NSRect(x: x, y: 498, width: 150, height: 34)
            window.contentView?.addSubview(button)
        }
        status.frame = NSRect(x: 18, y: 8, width: 524, height: 24)
        window.contentView?.addSubview(status)
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate()
        if !manual {
            DispatchQueue.main.asyncAfter(deadline: .now() + 25) {
                self.stop("timeout")
            }
        }
        // Force an unavailable backend before instantiating WebKit. The same
        // native button must remain usable to enter a subsequent working view.
        present(backendAvailable: manual)
    }

    @objc private func enterPage() {
        guard !retiring else { return }
        guard let view = live else { return present() }
        guard loaded, window.makeFirstResponder(view) else { return }
        view.evaluateJavaScript("document.querySelector('canvas').focus()")
    }

    @objc private func changePage() { retire(.navigate) }
    @objc private func revoke() { retire(.revoke) }

    private func unavailable(_ reason: String) {
        next.isEnabled = false
        remove.isEnabled = false
        enter.title = "重试预览"
        status.stringValue = "三维预览不可用。可以关闭或重试。"
        guard live == nil, url == nil,
              window.contentView?.subviews.contains(where: { $0 is WKWebView }) == false,
              window.makeFirstResponder(enter), window.firstResponder === enter else {
            return stop("fallback-focus")
        }
        fallbackReasons.append(reason)
        if !manual {
            DispatchQueue.main.async { self.enter.performClick(nil) }
        }
    }

    private func present(backendAvailable: Bool = true) {
        guard live == nil, !retiring else { return stop("already-presented") }
        guard backendAvailable else { return unavailable("simulated_missing") }
        issued += 1
        status.stringValue = "第 \(issued) 页"
        enter.title = "进入模型"
        next.isEnabled = manual
        remove.isEnabled = manual
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        config.allowsAirPlayForMediaPlayback = false
        config.mediaTypesRequiringUserActionForPlayback = .all
        config.setURLSchemeHandler(self, forURLScheme: "iris-package")
        config.setURLSchemeHandler(self, forURLScheme: "iris-blocked")
        config.userContentController.addScriptMessageHandler(self, contentWorld: .page, name: "preview")
        let view = WKWebView(frame: NSRect(x: 16, y: 36, width: 528, height: 450), configuration: config)
        view.navigationDelegate = self
        view.allowsBackForwardNavigationGestures = false
        let target = URL(string: "iris-package://preview.invalid/page/\(issued)")!
        url = target
        live = view
        loading = true
        loaded = false
        busy = false
        window.contentView?.addSubview(view)
        window.makeFirstResponder(enter)
        view.load(URLRequest(url: target))
    }

    func webView(_ view: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping @MainActor (WKNavigationActionPolicy) -> Void) {
        if view === live, loading, action.targetFrame?.isMainFrame == true, action.request.url == url {
            loading = false
            decisionHandler(.allow)
            return
        }
        decisionHandler(.cancel)
        if view === live && loaded && action.request.url?.absoluteString == "iris-blocked://outside.invalid/link" {
            blockedLinks += 1
        } else if view === live {
            stop("navigation-denied")
        }
    }

    func webView(_ view: WKWebView, start task: WKURLSchemeTask) {
        guard view === live, let target = url, task.request.url == target, !busy, !loaded else {
            task.didFailWithError(URLError(.noPermissionsToReadFile))
            return stop("unexpected-resource")
        }
        busy = true
        task.didReceive(URLResponse(url: target, mimeType: "text/html",
                                    expectedContentLength: pinnedPage.count, textEncodingName: "utf-8"))
        task.didReceive(pinnedPage)
        task.didFinish()
    }

    func webView(_ view: WKWebView, stop task: WKURLSchemeTask) {
        // No pending reads. The only permitted bytes are already in this executable.
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage,
                               replyHandler: @escaping @MainActor (Any?, String?) -> Void) {
        // Authority is the exact controller, view, main frame and document.
        // No URL or authority supplied by the page participates in the check.
        guard let view = live, loaded, view === message.webView,
              controller === view.configuration.userContentController,
              message.frameInfo.isMainFrame, message.frameInfo.request.url == url, view.url == url,
              message.name == "preview", let action = message.body as? String else {
            if retiring && message.body as? String == "active" { staleChecks += 1 }
            replyHandler(false, nil)
            return
        }
        switch action {
        case "active": replyHandler(true, nil)
        case "return":
            let returned = window.makeFirstResponder(enter) && window.firstResponder === enter
            if returned { returnCount += 1 }
            replyHandler(returned, nil)
        default: replyHandler(false, nil)
        }
    }

    func webView(_ view: WKWebView, didFinish navigation: WKNavigation!) {
        guard view === live, view.url == url, busy, !loaded else { return stop("unexpected-document") }
        loaded = true
        if manual { return }
        guard window.makeFirstResponder(view),
              let responder = window.firstResponder as? NSView,
              responder === view || responder.isDescendant(of: view) else { return stop("enter-focus") }
        Task {
            do {
                let boundary = issued == 2 ? "tab" : issued == 3 ? "backtab" : "escape"
                let result = try await view.callAsyncJavaScript("return await exercise(boundary)",
                    arguments: ["boundary": boundary], contentWorld: .page)
                guard view === live else { return stop("late-exercise") }
                guard let state = result as? String, state == boundary else {
                    let reason = result as? String ?? ""
                    let known = ["unavailable", "focus", "keyboard", "pixels", "texture", "return"]
                    return stop(known.contains(reason) ? reason : "unexpected-result")
                }
                guard window.firstResponder === enter && returnCount == issued else { return stop("return-focus") }
                guard blockedLinks == issued else { return stop("external-link") }
                focusReturns.append(state)
                rotated += 1
                switch issued {
                case 1: changePage()
                case 2: revoke()
                case 3:
                    let lost = try await view.callAsyncJavaScript("return await requestContextLoss()", contentWorld: .page)
                    guard view === live, (lost as? Bool) == true else { return stop("context-loss") }
                    retire(.graphics)
                default: window.performClose(nil)
                }
            } catch {
                stop("page-execution")
            }
        }
    }

    private enum Transition: String { case navigate, revoke, graphics, close }

    private func retire(_ reason: Transition) {
        guard !retiring, let old = live else { return }
        // Invalidate synchronously, before waiting for JavaScript, loading the
        // next document or restoring focus. Verify a real late page message.
        retiring = true
        live = nil
        url = nil
        let ready = loaded
        loaded = false
        next.isEnabled = false
        remove.isEnabled = false
        window.makeFirstResponder(enter)
        Task {
            if ready {
                let oldCheck = staleChecks
                do {
                    let result = try await old.callAsyncJavaScript(
                        "return await bridge('active')", contentWorld: .page)
                    guard (result as? Bool) == false, staleChecks == oldCheck + 1 else {
                        return stop("late-authority")
                    }
                    lateMessages.append(reason.rawValue)
                } catch {
                    return stop("late-message")
                }
            }
            detach(old)
            retiring = false
            revoked += 1
            switch reason {
            case .navigate: present()
            case .graphics: unavailable("webgl_context_lost")
            case .revoke:
                status.stringValue = "已撤销预览。可返回原生界面或重新打开。"
                enter.title = "重新打开"
                if !manual {
                    guard window.firstResponder === enter, live == nil else { return stop("revoke-focus") }
                    present()
                }
            case .close: finish()
            }
        }
    }

    private func detach(_ web: WKWebView) {
        web.configuration.userContentController.removeScriptMessageHandler(forName: "preview", contentWorld: .page)
        web.navigationDelegate = nil
        web.stopLoading()
        web.removeFromSuperview()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if !retiring {
            if live == nil { finish() } else { retire(.close) }
        }
        return false
    }

    func webViewWebContentProcessDidTerminate(_ view: WKWebView) { stop("web-content-exit") }
    func webView(_ view: WKWebView, didFail navigation: WKNavigation!, withError error: Error) { stop("load") }
    func webView(_ view: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
                 withError error: Error) { stop("start") }

    private func stop(_ reason: String) {
        if let view = live { live = nil; detach(view) }
        window.orderOut(nil)
        print("failure \(reason)")
        exit(1)
    }

    private func finish() {
        guard live == nil, !retiring, issued == revoked else { return stop("unfinished") }
        if !manual && (issued != 4 || rotated != issued || blockedLinks != issued ||
                       returnCount != issued || staleChecks != issued) {
            return stop("incomplete")
        }
        window.delegate = nil
        window.close()
        if manual {
            print("manual-closed")
        } else {
            let results: [String: Any] = [
                "webgl_pixel_changes": rotated, "synthetic_keyboard_returns": returnCount,
                "blocked_links": blockedLinks, "late_messages_denied": lateMessages,
                "focus_returns": focusReturns, "fallback_recovered": fallbackReasons,
            ]
            guard let json = try? JSONSerialization.data(withJSONObject: results) else { return stop("report") }
            print(String(decoding: json, as: UTF8.self))
        }
        exit(0)
    }
}

@main
struct WebPreviewProbe {
    @MainActor
    static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let host = Probe()
        DispatchQueue.main.async { host.start() }
        withExtendedLifetime(host) { app.run() }
    }
}
