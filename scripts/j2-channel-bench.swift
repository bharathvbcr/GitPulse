import AppKit
import Foundation
import ObjectiveC
import WebKit

// End-to-end WKWebView J2 channel delivery benchmark (eval vs fetch).
// Invoked by `scripts/j2-channel-bench.mjs` on macOS.
//
// Measures Tauri's two raw-frame delivery paths from `src-tauri/framework/tauri/src/ipc/channel.rs`:
//   - eval:  `webview.evaluateJavaScript` with `new Uint8Array([...]).buffer`
//   - fetch: `webview.evaluateJavaScript` triggering `fetch(loopback).then(r => r.arrayBuffer())`
//
// Arguments:
//   1: base URL of the local benchmark HTTP server (`http://127.0.0.1:<port>`)
//   2: JSON config string: { sizes: [Int], rates: [{name, fps}], frames: Int, sets: Int }
//   3: deadline in seconds

struct RateSpec: Decodable {
    let name: String
    let fps: Double
}

struct BenchConfig: Decodable {
    let sizes: [Int]
    let rates: [RateSpec]
    let frames: Int
    let sets: Int
}

guard CommandLine.arguments.count == 4,
      let baseURL = URL(string: CommandLine.arguments[1]),
      baseURL.scheme == "http", baseURL.host == "127.0.0.1",
      let cfgData = CommandLine.arguments[2].data(using: .utf8),
      let config = try? JSONDecoder().decode(BenchConfig.self, from: cfgData),
      let deadline = Double(CommandLine.arguments[3]), deadline.isFinite, deadline >= 1, deadline <= 3600 else {
    fputs("Usage: j2-channel-bench.swift <http://127.0.0.1:port> <config-json> <deadline-s>\n", stderr)
    exit(2)
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let wkConfig = WKWebViewConfiguration()
if #available(macOS 14.0, *) { wkConfig.preferences.inactiveSchedulingPolicy = .none }
wkConfig.websiteDataStore = .nonPersistent()
typealias SetEnabled = @convention(c) (AnyObject, Selector, Bool) -> Void
for name in ["_setHiddenPageDOMTimerThrottlingEnabled:", "_setPageVisibilityBasedProcessSuppressionEnabled:"] {
    let selector = NSSelectorFromString(name)
    if let method = class_getInstanceMethod(WKPreferences.self, selector) {
        unsafeBitCast(method_getImplementation(method), to: SetEnabled.self)(wkConfig.preferences, selector, false)
    }
}

final class BenchRunner: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
    let webview: WKWebView
    let baseURL: URL
    let config: BenchConfig
    var pendingCompletion: (([Double]) -> Void)?
    var results: [[String: Any]] = []

    init(webview: WKWebView, baseURL: URL, config: BenchConfig) {
        self.webview = webview
        self.baseURL = baseURL
        self.config = config
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == "j2Done", let latencies = message.body as? [Double] else { return }
        let cb = pendingCompletion
        pendingCompletion = nil
        cb?(latencies)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        runAllArms()
    }

    func runBlock(size: Int, arm: String, rate: RateSpec, frames: Int, completion: @escaping ([Double]) -> Void) {
        let payload = (0..<size).map { ($0 * 31 + 7) & 0xff }
        let jsonArray = "[\(payload.map(String.init).joined(separator: ","))]"
        let intervalNs = UInt64(1_000_000_000.0 / max(1.0, rate.fps))

        webview.evaluateJavaScript("window.__j2Reset(\(frames));") { _, _ in
            self.pendingCompletion = completion
            let queue = DispatchQueue(label: "j2.sender")
            queue.async {
                for idx in 0..<frames {
                    let sentAt = ProcessInfo.processInfo.systemUptime * 1_000_000.0
                    let js: String
                    if arm == "eval" {
                        js = "window.__j2Deliver({ message: new Uint8Array(\(jsonArray)).buffer, index: \(idx), sentUs: \(sentAt) });"
                    } else {
                        js = "fetch('/__j2_fetch?size=\(size)&idx=\(idx)').then(r => r.arrayBuffer()).then(b => window.__j2Deliver({ message: b, index: \(idx), sentUs: \(sentAt) }));"
                    }
                    DispatchQueue.main.async {
                        self.webview.evaluateJavaScript(js, completionHandler: nil)
                    }
                    if intervalNs > 0 {
                        let sleepNs = UInt64(intervalNs)
                        var ts = timespec(tv_sec: Int(sleepNs / 1_000_000_000), tv_nsec: Int(sleepNs % 1_000_000_000))
                        nanosleep(&ts, nil)
                    }
                }
            }
        }
    }

    func runAllArms() {
        var plan: [(Int, RateSpec, Int, String)] = []
        for rate in config.rates {
            for size in config.sizes {
                for setIdx in 0..<config.sets {
                    // ABBA interleaving: eval, fetch, fetch, eval
                    for arm in ["eval", "fetch", "fetch", "eval"] {
                        plan.append((size, rate, setIdx, arm))
                    }
                }
            }
        }
        func step(_ i: Int) {
            if i >= plan.count {
                postResults()
                return
            }
            let (size, rate, setIdx, arm) = plan[i]
            let startUs = ProcessInfo.processInfo.systemUptime * 1_000_000.0
            runBlock(size: size, arm: arm, rate: rate, frames: config.frames) { latencies in
                let elapsedUs = ProcessInfo.processInfo.systemUptime * 1_000_000.0 - startUs
                self.results.append([
                    "size": size,
                    "rate": rate.name,
                    "fps": rate.fps,
                    "set": setIdx,
                    "arm": arm,
                    "frames": self.config.frames,
                    "wallUsPerFrame": elapsedUs / Double(max(1, self.config.frames)),
                    "jsUs": latencies
                ])
                step(i + 1)
            }
        }
        step(0)
    }

    func postResults() {
        let reportURL = baseURL.appendingPathComponent("__j2_report")
        var req = URLRequest(url: reportURL)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["engine": "wkwebview", "blocks": results])
        URLSession.shared.dataTask(with: req) { _, _, _ in
            DispatchQueue.main.async { NSApp.terminate(nil) }
        }.resume()
    }
}

let frame = NSRect(x: 0, y: 0, width: 800, height: 600)
let webview = WKWebView(frame: frame, configuration: wkConfig)
let runner = BenchRunner(webview: webview, baseURL: baseURL, config: config)
wkConfig.userContentController.add(runner, name: "j2Done")
webview.navigationDelegate = runner

let window = NSWindow(contentRect: frame, styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = "Waylode J2 channel bench"
window.contentView = webview
let occlusionSetter = NSSelectorFromString("_setWindowOcclusionDetectionEnabled:")
if let method = class_getInstanceMethod(WKWebView.self, occlusionSetter) {
    unsafeBitCast(method_getImplementation(method), to: SetEnabled.self)(webview, occlusionSetter, false)
}
window.alphaValue = 0
window.ignoresMouseEvents = true
window.collectionBehavior = [.transient, .ignoresCycle]
window.orderFrontRegardless()
webview.load(URLRequest(url: baseURL.appendingPathComponent("__j2_page")))
Timer.scheduledTimer(withTimeInterval: deadline, repeats: false) { _ in
    fputs("J2 benchmark deadline expired\n", stderr)
    exit(1)
}
app.run()
