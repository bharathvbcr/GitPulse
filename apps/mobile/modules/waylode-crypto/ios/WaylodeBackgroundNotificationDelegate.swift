import Foundation
import UIKit
import UserNotifications

/// Native iOS `UNUserNotificationCenterDelegate` for zero-foreground lock-screen
/// `Deny` and `Deny & Stop` execution (Opus M1 & M2).
///
/// Security & reliability invariants:
/// - Handles ONLY `WAYLODE_ACTION_DENY` and `WAYLODE_ACTION_DENY_AND_INTERRUPT`.
///   Any other action (including default tap) is forwarded to the previously registered delegate.
/// - Signs with the dedicated non-biometric `AfterFirstUnlockThisDeviceOnly` deny-only key
///   (`WaylodeCryptoModule.signBackgroundDenyDecision`), NEVER invoking `signWithSecureEnclaveP256`.
/// - Submits the signed deny decision to `POST /v1/approvals/deny` authenticated with the
///   device Ed25519 relay key over a background `URLSession` task before calling `completionHandler()`.
/// - Cancels the original approval alert ONLY on confirmed 2xx delivery; on failure or timeout,
///   posts an explicit local failure notification instructing the operator to open the app.
public final class WaylodeBackgroundNotificationDelegate: NSObject, UNUserNotificationCenterDelegate {
    public static let shared = WaylodeBackgroundNotificationDelegate()

    private static let actionDenyId = "WAYLODE_ACTION_DENY"
    private static let actionDenyAndInterruptId = "WAYLODE_ACTION_DENY_AND_INTERRUPT"
    private static let denyEndpointPath = "/v1/approvals/deny"
    private static let deliveryTimeoutSeconds: TimeInterval = 15

    private weak var chainedDelegate: UNUserNotificationCenterDelegate?
    private var installed = false

    private lazy var backgroundSession: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.waitsForConnectivity = false
        config.timeoutIntervalForRequest = Self.deliveryTimeoutSeconds
        config.timeoutIntervalForResource = Self.deliveryTimeoutSeconds
        config.allowsExpensiveNetworkAccess = true
        config.allowsConstrainedNetworkAccess = true
        return URLSession(configuration: config)
    }()

    public func install() {
        DispatchQueue.main.async {
            guard !self.installed else { return }
            let center = UNUserNotificationCenter.current()
            if center.delegate !== self {
                self.chainedDelegate = center.delegate
                center.delegate = self
            }
            self.installed = true
        }
    }

    public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        if let chained = chainedDelegate,
           chained.responds(to: #selector(UNUserNotificationCenterDelegate.userNotificationCenter(_:willPresent:withCompletionHandler:))) {
            chained.userNotificationCenter?(center, willPresent: notification, withCompletionHandler: completionHandler)
            return
        }
        completionHandler([.banner, .list, .sound])
    }

    public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let actionId = response.actionIdentifier
        guard actionId == Self.actionDenyId || actionId == Self.actionDenyAndInterruptId else {
            if let chained = chainedDelegate,
               chained.responds(to: #selector(UNUserNotificationCenterDelegate.userNotificationCenter(_:didReceive:withCompletionHandler:))) {
                chained.userNotificationCenter?(center, didReceive: response, withCompletionHandler: completionHandler)
            } else {
                completionHandler()
            }
            return
        }

        let decision = actionId == Self.actionDenyAndInterruptId ? "deny_and_interrupt" : "deny"
        let userInfo = response.notification.request.content.userInfo
        let requestIdentifier = response.notification.request.identifier
        let ticketId = (userInfo["ticket_id"] as? String) ?? ""
        let hostId = (userInfo["host_id"] as? String)
            ?? (userInfo["host_device"] as? String)
            ?? ""
        let inputSha256 = (userInfo["input_sha256"] as? String) ?? ""
        let expiresAt = (userInfo["expires_at"] as? NSNumber)?.int64Value
            ?? Int64(Date().timeIntervalSince1970) + 300

        guard !ticketId.isEmpty, !hostId.isEmpty, !inputSha256.isEmpty else {
            postFailureNotification(
                center: center,
                ticketId: ticketId,
                reason: "Missing ticket metadata. Open Waylode to reject this request."
            ) {
                completionHandler()
            }
            return
        }

        deliverBackgroundDeny(
            center: center,
            requestIdentifier: requestIdentifier,
            hostId: hostId,
            ticketId: ticketId,
            inputSha256: inputSha256,
            decision: decision,
            expiresAt: expiresAt,
            completionHandler: completionHandler
        )
    }

    private func deliverBackgroundDeny(
        center: UNUserNotificationCenter,
        requestIdentifier: String,
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: String,
        expiresAt: Int64,
        completionHandler: @escaping () -> Void
    ) {
        var bgTaskId: UIBackgroundTaskIdentifier = .invalid
        bgTaskId = UIApplication.shared.beginBackgroundTask(withName: "WaylodeBackgroundDeny") {
            if bgTaskId != .invalid {
                UIApplication.shared.endBackgroundTask(bgTaskId)
                bgTaskId = .invalid
            }
        }

        let finish: () -> Void = {
            if bgTaskId != .invalid {
                UIApplication.shared.endBackgroundTask(bgTaskId)
                bgTaskId = .invalid
            }
            completionHandler()
        }

        do {
            let signedDecision = try WaylodeCryptoModule.signBackgroundDenyDecision(
                hostId: hostId,
                ticketId: ticketId,
                inputSha256: inputSha256,
                decision: decision,
                expiresAt: expiresAt
            )
            let bodyData = try JSONSerialization.data(
                withJSONObject: [
                    "type": "approval_decide",
                    "decision": signedDecision,
                ],
                options: []
            )

            guard let relayBase = WaylodeCryptoModule.loadRelayBaseUrl(),
                  let targetUrl = buildSecureDenyUrl(relayBase: relayBase) else {
                postFailureNotification(
                    center: center,
                    ticketId: ticketId,
                    reason: "Relay endpoint is not configured. Open Waylode to deny this request."
                ) {
                    finish()
                }
                return
            }

            var edSecret = try WaylodeCryptoModule.loadSharedKeychainData(
                account: WaylodeCryptoModule.ed25519KeyAccount
            )
            defer { edSecret.resetBytes(in: 0..<edSecret.count) }
            let deviceId = try WaylodeCryptoModule.loadSharedDeviceId()
            let timestampMs = Int64(Date().timeIntervalSince1970 * 1000)

            let authHeaders = try WaylodeRustBridge.shared.signRelayRequest(
                deviceId: deviceId,
                ed25519Seed: edSecret,
                method: "POST",
                requestUri: Self.denyEndpointPath,
                timestampMs: timestampMs,
                body: bodyData
            )

            var urlRequest = URLRequest(url: targetUrl)
            urlRequest.httpMethod = "POST"
            urlRequest.httpBody = bodyData
            urlRequest.setValue("application/json", forHTTPHeaderField: "Content-Type")
            for (header, value) in authHeaders {
                urlRequest.setValue(value, forHTTPHeaderField: header)
            }

            let task = backgroundSession.dataTask(with: urlRequest) { _, response, error in
                let statusCode = (response as? HTTPURLResponse)?.statusCode ?? 0
                if error == nil && (200..<300).contains(statusCode) {
                    center.removeDeliveredNotifications(withIdentifiers: [requestIdentifier])
                    finish()
                } else {
                    let detail = error?.localizedDescription
                        ?? "Relay returned HTTP \(statusCode)"
                    self.postFailureNotification(
                        center: center,
                        ticketId: ticketId,
                        reason: "Could not deliver lock-screen Deny (\(detail)). Open Waylode to retry."
                    ) {
                        finish()
                    }
                }
            }
            task.resume()
        } catch {
            postFailureNotification(
                center: center,
                ticketId: ticketId,
                reason: "Background Deny failed (\(error.localizedDescription)). Open Waylode to retry."
            ) {
                finish()
            }
        }
    }

    private func buildSecureDenyUrl(relayBase: String) -> URL? {
        let normalized = relayBase
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "wss://", with: "https://")
            .replacingOccurrences(of: "ws://", with: "http://")
            .replacingOccurrences(of: "/v1/tunnel/ws", with: "")
            .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard let url = URL(string: "\(normalized)\(Self.denyEndpointPath)"),
              let scheme = url.scheme?.lowercased(),
              let host = url.host?.lowercased() else {
            return nil
        }
        let isLoopback = host == "127.0.0.1" || host == "localhost" || host == "::1"
        guard scheme == "https" || (scheme == "http" && isLoopback) else {
            return nil
        }
        return url
    }

    private func postFailureNotification(
        center: UNUserNotificationCenter,
        ticketId: String,
        reason: String,
        completion: @escaping () -> Void
    ) {
        let content = UNMutableNotificationContent()
        content.title = "Deny Delivery Failed"
        content.body = reason
        content.sound = .default
        if !ticketId.isEmpty {
            content.userInfo = [
                "ticket_id": ticketId,
                "deep_link": "gitpulse://approvals/\(ticketId)",
            ]
        }
        let reqId = ticketId.isEmpty
            ? "waylode-deny-failed-\(UUID().uuidString)"
            : "waylode-deny-failed-\(ticketId)"
        let request = UNNotificationRequest(identifier: reqId, content: content, trigger: nil)
        center.add(request) { _ in
            completion()
        }
    }
}
