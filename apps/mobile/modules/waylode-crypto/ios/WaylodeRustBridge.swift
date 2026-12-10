import Foundation

#if canImport(WaylodeProtocol)
import WaylodeProtocol
#endif

/// Thin Swift wrapper over the `src-tauri/crates/waylode-protocol` UniFFI XCFramework (Opus M4).
/// Matches the frozen `uniffi_api.rs` contract (board #18) 1:1.
final class WaylodeRustBridge {
    static let shared = WaylodeRustBridge()

    enum BridgeError: Error, LocalizedError {
        case frameworkUnavailable(String)
        case tunnelSessionNotFound(String)
        case invalidApprovalDecision(String)

        var errorDescription: String? {
            switch self {
            case .frameworkUnavailable(let fn):
                return "WaylodeProtocol XCFramework not linked for \(fn)"
            case .tunnelSessionNotFound(let id):
                return "Noise IK tunnel session not found: \(id)"
            case .invalidApprovalDecision(let raw):
                return "Invalid ApprovalDecisionKind wire value: \(raw)"
            }
        }
    }

    #if canImport(WaylodeProtocol)
    private static func toUniFFIDecision(_ raw: String) throws -> ApprovalDecisionKind {
        switch raw {
        case "allow_once":
            return .allowOnce
        case "deny":
            return .deny
        case "deny_and_interrupt":
            return .denyAndInterrupt
        default:
            throw BridgeError.invalidApprovalDecision(raw)
        }
    }

    private static func fromUniFFIDecision(_ kind: ApprovalDecisionKind) -> String {
        switch kind {
        case .allowOnce:
            return "allow_once"
        case .deny:
            return "deny"
        case .denyAndInterrupt:
            return "deny_and_interrupt"
        }
    }
    #endif

    private let lock = NSLock()
    private var pendingHandshakes: [String: AnyObject] = [:]
    private var tunnelHandles: [String: AnyObject] = [:]

    func hashCanonical(toolName: String, toolInputJson: String, cwd: String) throws -> String {
        #if canImport(WaylodeProtocol)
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
        #if canImport(WaylodeProtocol)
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
        #if canImport(WaylodeProtocol)
        let decisionKind = try Self.toUniFFIDecision(decision)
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
        #if canImport(WaylodeProtocol)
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
        #if canImport(WaylodeProtocol)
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
        #if canImport(WaylodeProtocol)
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
        return Self.fromUniFFIDecision(kind)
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
        #if canImport(WaylodeProtocol)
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

    func deriveEd25519Public(ed25519Seed: Data) throws -> Data {
        #if canImport(WaylodeProtocol)
        return try WaylodeProtocol.deriveEd25519Public(ed25519Seed: ed25519Seed)
        #else
        throw BridgeError.frameworkUnavailable("derive_ed25519_public")
        #endif
    }

    func deriveX25519Public(x25519Secret: Data) throws -> Data {
        #if canImport(WaylodeProtocol)
        return try WaylodeProtocol.deriveX25519Public(x25519Secret: x25519Secret)
        #else
        throw BridgeError.frameworkUnavailable("derive_x25519_public")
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
        #if canImport(WaylodeProtocol)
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
        #if canImport(WaylodeProtocol)
        let optionalRevocations: String? = revocationsJson.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? nil
            : revocationsJson
        let handshake = try WaylodeProtocol.tunnelInitiatorNew(
            localX25519Secret: localX25519Secret,
            remoteCertJson: remoteCertJson,
            identityPubEd25519: identityPubEd25519,
            revocationsJson: optionalRevocations,
            minRevocationVersion: minRevocationVersion,
            nowSec: nowSec,
            streamId: streamId,
            hostEpoch: hostEpoch
        )
        let msg1 = try handshake.writeMessage(payload: Data())
        let sessionId = UUID().uuidString.lowercased()
        lock.lock()
        pendingHandshakes[sessionId] = handshake as AnyObject
        lock.unlock()
        return (sessionId, msg1.base64EncodedString())
        #else
        throw BridgeError.frameworkUnavailable("tunnel_initiator_new")
        #endif
    }

    func tunnelHandshakeComplete(sessionId: String, msg2: Data) throws -> String {
        #if canImport(WaylodeProtocol)
        lock.lock()
        let rawHandle = pendingHandshakes.removeValue(forKey: sessionId)
        lock.unlock()
        guard let handshake = rawHandle as? NoiseHandshake else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        _ = try handshake.readMessage(message: msg2)
        let session = try handshake.intoTransport()
        let hashB64 = session.handshakeHash().base64EncodedString()
        lock.lock()
        tunnelHandles[sessionId] = session as AnyObject
        lock.unlock()
        return hashB64
        #else
        throw BridgeError.frameworkUnavailable("tunnel_handshake_complete")
        #endif
    }

    func tunnelEncrypt(sessionId: String, plaintext: Data) throws -> Data {
        #if canImport(WaylodeProtocol)
        lock.lock()
        let handle = tunnelHandles[sessionId]
        lock.unlock()
        guard let session = handle as? TunnelSession else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        return try WaylodeProtocol.tunnelEncrypt(session: session, plaintext: plaintext)
        #else
        throw BridgeError.frameworkUnavailable("tunnel_encrypt")
        #endif
    }

    func tunnelDecrypt(sessionId: String, ciphertext: Data) throws -> Data {
        #if canImport(WaylodeProtocol)
        lock.lock()
        let handle = tunnelHandles[sessionId]
        lock.unlock()
        guard let session = handle as? TunnelSession else {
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
        lock.unlock()
    }
}
