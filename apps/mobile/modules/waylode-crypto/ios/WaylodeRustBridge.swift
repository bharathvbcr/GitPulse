import Foundation

#if canImport(WaylodeProtocol)
import WaylodeProtocol
#elseif canImport(WaylodeProtocolFFI)
// When built via CocoaPods (`WaylodeCrypto.podspec`), `Generated/WaylodeProtocol.swift`
// is compiled into the `WaylodeCrypto` module alongside this file and imports the
// `WaylodeProtocolFFI` C module from `WaylodeProtocol.xcframework`.
private enum WaylodeProtocol {
    typealias NoiseHandshake = WaylodeCrypto.NoiseHandshake
    typealias TunnelSession = WaylodeCrypto.TunnelSession
    typealias ApprovalDecisionKind = WaylodeCrypto.ApprovalDecisionKind

    static func hashCanonical(toolName: String, toolInputJson: String, cwd: String) throws -> String {
        try WaylodeCrypto.hashCanonical(toolName: toolName, toolInputJson: toolInputJson, cwd: cwd)
    }

    static func renderCanonicalToolInput(toolName: String, toolInputJson: String, cwd: String) throws -> String {
        try WaylodeCrypto.renderCanonicalToolInput(toolName: toolName, toolInputJson: toolInputJson, cwd: cwd)
    }

    static func buildApprovalSigningBytes(
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: ApprovalDecisionKind,
        nonce: String,
        issuedAt: Int64,
        expiresAt: Int64
    ) throws -> Data {
        try WaylodeCrypto.buildApprovalSigningBytes(
            hostId: hostId,
            ticketId: ticketId,
            inputSha256: inputSha256,
            decision: decision,
            nonce: nonce,
            issuedAt: issuedAt,
            expiresAt: expiresAt
        )
    }

    static func hashSteeringText(text: String) -> String {
        WaylodeCrypto.hashSteeringText(text: text)
    }

    static func buildSteeringSigningBytes(
        hostId: String,
        sessionKey: String,
        requestId: String,
        expectRoute: String,
        textSha256: String,
        nonce: String,
        issuedAt: Int64,
        expiresAt: Int64
    ) throws -> Data {
        try WaylodeCrypto.buildSteeringSigningBytes(
            hostId: hostId,
            sessionKey: sessionKey,
            requestId: requestId,
            expectRoute: expectRoute,
            textSha256: textSha256,
            nonce: nonce,
            issuedAt: issuedAt,
            expiresAt: expiresAt
        )
    }

    static func verifyApprovalDecision(
        decisionJson: String,
        certJson: String,
        identityPubEd25519: Data,
        expectedHostId: String,
        expectedTicketId: String,
        expectedInputSha256: String,
        revocationsJson: String,
        minRevocationVersion: UInt64,
        nowSec: Int64
    ) throws -> ApprovalDecisionKind {
        try WaylodeCrypto.verifyApprovalDecision(
            decisionJson: decisionJson,
            certJson: certJson,
            identityPubEd25519: identityPubEd25519,
            expectedHostId: expectedHostId,
            expectedTicketId: expectedTicketId,
            expectedInputSha256: expectedInputSha256,
            revocationsJson: revocationsJson,
            minRevocationVersion: minRevocationVersion,
            nowSec: nowSec
        )
    }

    static func openPreview(
        sealedBytes: Data,
        recipientX25519Secret: Data,
        senderEd25519Pub: Data,
        expectedSenderDeviceId: String
    ) throws -> Data {
        try WaylodeCrypto.openPreview(
            sealedBytes: sealedBytes,
            recipientX25519Secret: recipientX25519Secret,
            senderEd25519Pub: senderEd25519Pub,
            expectedSenderDeviceId: expectedSenderDeviceId
        )
    }

    static func signRelayRequest(
        deviceId: String,
        ed25519Seed: Data,
        method: String,
        requestUri: String,
        timestampMs: Int64,
        body: Data
    ) throws -> RelayAuthHeaders {
        try WaylodeCrypto.signRelayRequest(
            deviceId: deviceId,
            ed25519Seed: ed25519Seed,
            method: method,
            requestUri: requestUri,
            timestampMs: timestampMs,
            body: body
        )
    }

    static func tunnelInitiatorNew(
        localX25519Secret: Data,
        remoteCertJson: String,
        identityPubEd25519: Data,
        revocationsJson: String?,
        minRevocationVersion: UInt64,
        nowSec: Int64,
        streamId: String,
        hostEpoch: UInt64
    ) throws -> NoiseHandshake {
        try WaylodeCrypto.tunnelInitiatorNew(
            localX25519Secret: localX25519Secret,
            remoteCertJson: remoteCertJson,
            identityPubEd25519: identityPubEd25519,
            revocationsJson: revocationsJson,
            minRevocationVersion: minRevocationVersion,
            nowSec: nowSec,
            streamId: streamId,
            hostEpoch: hostEpoch
        )
    }

    static func tunnelEncrypt(session: TunnelSession, plaintext: Data) throws -> Data {
        try WaylodeCrypto.tunnelEncrypt(session: session, plaintext: plaintext)
    }

    static func tunnelDecrypt(session: TunnelSession, ciphertext: Data) throws -> Data {
        try WaylodeCrypto.tunnelDecrypt(session: session, ciphertext: ciphertext)
    }
}
#endif

/// Thin Swift wrapper over the `src-tauri/crates/waylode-protocol` UniFFI XCFramework (Opus M4).
/// Matches the frozen `uniffi_api.rs` contract (board #18) 1:1.
final class WaylodeRustBridge {
    static let shared = WaylodeRustBridge()

    enum BridgeError: Error, LocalizedError {
        case frameworkUnavailable(String)
        case tunnelSessionNotFound(String)
        case invalidDecision(String)

        var errorDescription: String? {
            switch self {
            case .frameworkUnavailable(let fn):
                return "WaylodeProtocol XCFramework not linked for \(fn)"
            case .tunnelSessionNotFound(let id):
                return "Noise IK tunnel session not found: \(id)"
            case .invalidDecision(let decision):
                return "Invalid approval decision '\(decision)' (expected allow_once, deny, or deny_and_interrupt)"
            }
        }
    }

    private let lock = NSLock()
    private var completingHandshakes: Set<String> = []
    private var closedWhileCompleting: Set<String> = []
    #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
    private var pendingHandshakes: [String: WaylodeProtocol.NoiseHandshake] = [:]
    private var tunnelHandles: [String: WaylodeProtocol.TunnelSession] = [:]

    private static func parseApprovalDecision(_ raw: String) throws -> WaylodeProtocol.ApprovalDecisionKind {
        switch raw {
        case "allow_once":
            return .allowOnce
        case "deny":
            return .deny
        case "deny_and_interrupt":
            return .denyAndInterrupt
        default:
            throw BridgeError.invalidDecision(raw)
        }
    }

    private static func formatApprovalDecision(_ kind: WaylodeProtocol.ApprovalDecisionKind) -> String {
        switch kind {
        case .allowOnce:
            return "allow_once"
        case .deny:
            return "deny"
        case .denyAndInterrupt:
            return "deny_and_interrupt"
        }
    }
    #else
    private var pendingHandshakes: [String: AnyObject] = [:]
    private var tunnelHandles: [String: AnyObject] = [:]
    #endif

    func hashCanonical(toolName: String, toolInputJson: String, cwd: String) throws -> String {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        return try WaylodeProtocol.hashCanonical(
            toolName: toolName,
            toolInputJson: toolInputJson,
            cwd: cwd
        )
        #else
        throw BridgeError.frameworkUnavailable("hash_canonical")
        #endif
    }

    func renderCanonicalToolInput(toolName: String, toolInputJson: String, cwd: String) throws -> String {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        return try WaylodeProtocol.renderCanonicalToolInput(
            toolName: toolName,
            toolInputJson: toolInputJson,
            cwd: cwd
        )
        #else
        throw BridgeError.frameworkUnavailable("render_canonical_tool_input")
        #endif
    }

    func buildApprovalSigningBytes(
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: String,
        nonce: String,
        issuedAt: Int64,
        expiresAt: Int64
    ) throws -> Data {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        let decisionKind = try Self.parseApprovalDecision(decision)
        return try WaylodeProtocol.buildApprovalSigningBytes(
            hostId: hostId,
            ticketId: ticketId,
            inputSha256: inputSha256,
            decision: decisionKind,
            nonce: nonce,
            issuedAt: issuedAt,
            expiresAt: expiresAt
        )
        #else
        throw BridgeError.frameworkUnavailable("build_approval_signing_bytes")
        #endif
    }

    func hashSteeringText(text: String) throws -> String {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        return WaylodeProtocol.hashSteeringText(text: text)
        #else
        throw BridgeError.frameworkUnavailable("hash_steering_text")
        #endif
    }

    func buildSteeringSigningBytes(
        hostId: String,
        sessionKey: String,
        requestId: String,
        expectRoute: String,
        textSha256: String,
        nonce: String,
        issuedAt: Int64,
        expiresAt: Int64
    ) throws -> Data {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        return try WaylodeProtocol.buildSteeringSigningBytes(
            hostId: hostId,
            sessionKey: sessionKey,
            requestId: requestId,
            expectRoute: expectRoute,
            textSha256: textSha256,
            nonce: nonce,
            issuedAt: issuedAt,
            expiresAt: expiresAt
        )
        #else
        throw BridgeError.frameworkUnavailable("build_steering_signing_bytes")
        #endif
    }

    func verifyApprovalDecision(
        decisionJson: String,
        certJson: String,
        identityPubEd25519: Data,
        expectedHostId: String,
        expectedTicketId: String,
        expectedInputSha256: String,
        revocationsJson: String,
        minRevocationVersion: UInt64,
        nowSec: Int64
    ) throws -> String {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        let kind = try WaylodeProtocol.verifyApprovalDecision(
            decisionJson: decisionJson,
            certJson: certJson,
            identityPubEd25519: identityPubEd25519,
            expectedHostId: expectedHostId,
            expectedTicketId: expectedTicketId,
            expectedInputSha256: expectedInputSha256,
            revocationsJson: revocationsJson,
            minRevocationVersion: minRevocationVersion,
            nowSec: nowSec
        )
        return Self.formatApprovalDecision(kind)
        #else
        throw BridgeError.frameworkUnavailable("verify_approval_decision")
        #endif
    }

    func openPreview(
        sealedBytes: Data,
        recipientX25519Secret: Data,
        senderEd25519Pub: Data,
        expectedSenderDeviceId: String
    ) throws -> Data {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        return try WaylodeProtocol.openPreview(
            sealedBytes: sealedBytes,
            recipientX25519Secret: recipientX25519Secret,
            senderEd25519Pub: senderEd25519Pub,
            expectedSenderDeviceId: expectedSenderDeviceId
        )
        #else
        throw BridgeError.frameworkUnavailable("open_preview")
        #endif
    }

    func signRelayRequest(
        deviceId: String,
        ed25519Seed: Data,
        method: String,
        requestUri: String,
        timestampMs: Int64,
        body: Data
    ) throws -> [String: String] {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        let headers = try WaylodeProtocol.signRelayRequest(
            deviceId: deviceId,
            ed25519Seed: ed25519Seed,
            method: method,
            requestUri: requestUri,
            timestampMs: timestampMs,
            body: body
        )
        return [
            "X-GitPulse-Device": headers.deviceId,
            "X-GitPulse-Timestamp": String(headers.timestampMs),
            "X-GitPulse-Signature": headers.signatureB64,
        ]
        #else
        throw BridgeError.frameworkUnavailable("sign_relay_request")
        #endif
    }

    func tunnelInitiatorNew(
        localX25519Secret: Data,
        remoteCertJson: String,
        identityPubEd25519: Data,
        revocationsJson: String,
        minRevocationVersion: UInt64,
        nowSec: Int64,
        streamId: String,
        hostEpoch: UInt64
    ) throws -> (sessionId: String, handshakeInitB64: String) {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        let handshake = try WaylodeProtocol.tunnelInitiatorNew(
            localX25519Secret: localX25519Secret,
            remoteCertJson: remoteCertJson,
            identityPubEd25519: identityPubEd25519,
            revocationsJson: revocationsJson.isEmpty ? nil : revocationsJson,
            minRevocationVersion: minRevocationVersion,
            nowSec: nowSec,
            streamId: streamId,
            hostEpoch: hostEpoch
        )
        let msg1 = try handshake.writeMessage(payload: Data())
        let sessionId = UUID().uuidString.lowercased()
        lock.lock()
        pendingHandshakes[sessionId] = handshake
        lock.unlock()
        return (sessionId, msg1.base64EncodedString())
        #else
        throw BridgeError.frameworkUnavailable("tunnel_initiator_new")
        #endif
    }

    func tunnelHandshakeComplete(sessionId: String, msg2: Data) throws -> String {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        lock.lock()
        let handshake = pendingHandshakes.removeValue(forKey: sessionId)
        if handshake != nil {
            completingHandshakes.insert(sessionId)
        }
        lock.unlock()
        guard let handshake = handshake else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        do {
            _ = try handshake.readMessage(message: msg2)
            let session = try handshake.intoTransport()
            let hashB64 = session.handshakeHash().base64EncodedString()
            lock.lock()
            completingHandshakes.remove(sessionId)
            let closedConcurrently = closedWhileCompleting.remove(sessionId) != nil
            if !closedConcurrently {
                tunnelHandles[sessionId] = session
            }
            lock.unlock()
            if closedConcurrently {
                throw BridgeError.tunnelSessionNotFound(sessionId)
            }
            return hashB64
        } catch {
            lock.lock()
            completingHandshakes.remove(sessionId)
            closedWhileCompleting.remove(sessionId)
            lock.unlock()
            throw error
        }
        #else
        throw BridgeError.frameworkUnavailable("tunnel_handshake_complete")
        #endif
    }

    func tunnelEncrypt(sessionId: String, plaintext: Data) throws -> Data {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        lock.lock()
        let session = tunnelHandles[sessionId]
        lock.unlock()
        guard let session = session else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        return try WaylodeProtocol.tunnelEncrypt(session: session, plaintext: plaintext)
        #else
        throw BridgeError.frameworkUnavailable("tunnel_encrypt")
        #endif
    }

    func tunnelDecrypt(sessionId: String, ciphertext: Data) throws -> Data {
        #if canImport(WaylodeProtocol) || canImport(WaylodeProtocolFFI)
        lock.lock()
        let session = tunnelHandles[sessionId]
        lock.unlock()
        guard let session = session else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        return try WaylodeProtocol.tunnelDecrypt(session: session, ciphertext: ciphertext)
        #else
        throw BridgeError.frameworkUnavailable("tunnel_decrypt")
        #endif
    }

    func tunnelClose(sessionId: String) {
        lock.lock()
        pendingHandshakes.removeValue(forKey: sessionId)
        tunnelHandles.removeValue(forKey: sessionId)
        if completingHandshakes.contains(sessionId) {
            closedWhileCompleting.insert(sessionId)
        }
        lock.unlock()
    }
}
