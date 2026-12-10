import Foundation
import WaylodeProtocolFFI

/// Thin Swift wrapper over the `src-tauri/crates/waylode-protocol` C ABI XCFramework (`WaylodeProtocolFFI`).
/// Copies Rust-allocated buffers into Swift `Data`/`String` and frees every allocation in `defer` blocks.
final class WaylodeRustBridge {
    static let shared = WaylodeRustBridge()

    enum BridgeError: Error, LocalizedError {
        case rustProtocolError(fn: String, code: Int, message: String)
        case tunnelSessionNotFound(String)

        var errorDescription: String? {
            switch self {
            case .rustProtocolError(let fn, let code, let message):
                return "WaylodeProtocolFFI \(fn) failed (code \(code)): \(message)"
            case .tunnelSessionNotFound(let id):
                return "Noise IK tunnel session not found: \(id)"
            }
        }
    }

    private let lock = NSLock()
    private var pendingHandshakes: [String: OpaquePointer] = [:]
    private var tunnelHandles: [String: OpaquePointer] = [:]

    deinit {
        lock.lock()
        let hs = pendingHandshakes.values
        let tunnels = tunnelHandles.values
        pendingHandshakes.removeAll()
        tunnelHandles.removeAll()
        lock.unlock()
        for h in hs {
            waylode_tunnel_handshake_free(h)
        }
        for t in tunnels {
            waylode_tunnel_free(t)
        }
    }

    private static func checkStatus(
        _ status: WaylodeStatus,
        errPtr: UnsafeMutablePointer<CChar>?,
        fn: String
    ) throws {
        defer {
            if let errPtr = errPtr {
                waylode_string_free(errPtr)
            }
        }
        if status != WaylodeStatus_Ok {
            let msg = errPtr.map { String(cString: $0) } ?? "unknown Rust FFI error"
            throw BridgeError.rustProtocolError(fn: fn, code: Int(status.rawValue), message: msg)
        }
    }

    private static func copyAndFreeString(_ ptr: UnsafeMutablePointer<CChar>?) -> String {
        defer {
            if let ptr = ptr {
                waylode_string_free(ptr)
            }
        }
        guard let ptr = ptr else { return "" }
        return String(cString: ptr)
    }

    private static func copyAndFreeByteBuf(_ buf: WaylodeByteBuf) -> Data {
        defer { waylode_byte_buf_free(buf) }
        guard let ptr = buf.ptr, buf.len > 0 else {
            return Data()
        }
        return Data(bytes: ptr, count: Int(buf.len))
    }

    func hashCanonical(toolName: String, toolInputJson: String, cwd: String) throws -> String {
        var outHex: UnsafeMutablePointer<CChar>?
        var outErr: UnsafeMutablePointer<CChar>?
        let status = waylode_hash_canonical(toolName, toolInputJson, cwd, &outHex, &outErr)
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_hash_canonical")
        return Self.copyAndFreeString(outHex)
    }

    func renderCanonicalToolInput(toolName: String, toolInputJson: String, cwd: String) throws -> String {
        var outJson: UnsafeMutablePointer<CChar>?
        var outErr: UnsafeMutablePointer<CChar>?
        let status = waylode_render_canonical_tool_input(toolName, toolInputJson, cwd, &outJson, &outErr)
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_render_canonical_tool_input")
        return Self.copyAndFreeString(outJson)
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
        var outBuf = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status = waylode_build_approval_signing_bytes(
            hostId,
            ticketId,
            inputSha256,
            decision,
            nonce,
            issuedAt,
            expiresAt,
            &outBuf,
            &outErr
        )
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_build_approval_signing_bytes")
        return Self.copyAndFreeByteBuf(outBuf)
    }

    func hashSteeringText(text: String) throws -> String {
        var outHex: UnsafeMutablePointer<CChar>?
        var outErr: UnsafeMutablePointer<CChar>?
        let status = waylode_hash_steering_text(text, &outHex, &outErr)
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_hash_steering_text")
        return Self.copyAndFreeString(outHex)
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
        var outBuf = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status = waylode_build_steering_signing_bytes(
            hostId,
            sessionKey,
            requestId,
            expectRoute,
            textSha256,
            nonce,
            issuedAt,
            expiresAt,
            &outBuf,
            &outErr
        )
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_build_steering_signing_bytes")
        return Self.copyAndFreeByteBuf(outBuf)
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
        var outDecision: UnsafeMutablePointer<CChar>?
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = identityPubEd25519.withUnsafeBytes { idBuf in
            waylode_verify_approval_decision(
                decisionJson,
                certJson,
                idBuf.bindMemory(to: UInt8.self).baseAddress,
                identityPubEd25519.count,
                expectedHostId,
                expectedTicketId,
                expectedInputSha256,
                revocationsJson,
                minRevocationVersion,
                nowSec,
                &outDecision,
                &outErr
            )
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_verify_approval_decision")
        return Self.copyAndFreeString(outDecision)
    }

    func openPreview(
        sealedBytes: Data,
        recipientX25519Secret: Data,
        senderEd25519Pub: Data,
        expectedSenderDeviceId: String
    ) throws -> Data {
        var outPlain = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = sealedBytes.withUnsafeBytes { sealedBuf in
            recipientX25519Secret.withUnsafeBytes { secretBuf in
                senderEd25519Pub.withUnsafeBytes { pubBuf in
                    waylode_open_preview(
                        sealedBuf.bindMemory(to: UInt8.self).baseAddress,
                        sealedBytes.count,
                        secretBuf.bindMemory(to: UInt8.self).baseAddress,
                        recipientX25519Secret.count,
                        pubBuf.bindMemory(to: UInt8.self).baseAddress,
                        senderEd25519Pub.count,
                        expectedSenderDeviceId,
                        &outPlain,
                        &outErr
                    )
                }
            }
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_open_preview")
        return Self.copyAndFreeByteBuf(outPlain)
    }

    func signRelayRequest(
        deviceId: String,
        ed25519Seed: Data,
        method: String,
        requestUri: String,
        timestampMs: Int64,
        body: Data
    ) throws -> [String: String] {
        var outHeaders = WaylodeRelayAuthHeaders(device: nil, timestamp: nil, signature: nil)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = ed25519Seed.withUnsafeBytes { seedBuf in
            body.withUnsafeBytes { bodyBuf in
                waylode_sign_relay_request(
                    deviceId,
                    seedBuf.bindMemory(to: UInt8.self).baseAddress,
                    ed25519Seed.count,
                    method,
                    requestUri,
                    timestampMs,
                    bodyBuf.bindMemory(to: UInt8.self).baseAddress,
                    body.count,
                    &outHeaders,
                    &outErr
                )
            }
        }
        defer { waylode_relay_auth_headers_free(outHeaders) }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_sign_relay_request")
        return [
            "X-GitPulse-Device": outHeaders.device.map { String(cString: $0) } ?? "",
            "X-GitPulse-Timestamp": outHeaders.timestamp.map { String(cString: $0) } ?? "",
            "X-GitPulse-Signature": outHeaders.signature.map { String(cString: $0) } ?? "",
        ]
    }

    func deriveEd25519Public(secret: Data) throws -> Data {
        var outPub = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = secret.withUnsafeBytes { secretBuf in
            waylode_derive_ed25519_public(
                secretBuf.bindMemory(to: UInt8.self).baseAddress,
                secret.count,
                &outPub,
                &outErr
            )
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_derive_ed25519_public")
        return Self.copyAndFreeByteBuf(outPub)
    }

    func deriveX25519Public(secret: Data) throws -> Data {
        var outPub = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = secret.withUnsafeBytes { secretBuf in
            waylode_derive_x25519_public(
                secretBuf.bindMemory(to: UInt8.self).baseAddress,
                secret.count,
                &outPub,
                &outErr
            )
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_derive_x25519_public")
        return Self.copyAndFreeByteBuf(outPub)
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
        var outHandshake: OpaquePointer?
        var outMsg1 = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = localX25519Secret.withUnsafeBytes { secretBuf in
            identityPubEd25519.withUnsafeBytes { idBuf in
                waylode_tunnel_initiator_new(
                    secretBuf.bindMemory(to: UInt8.self).baseAddress,
                    localX25519Secret.count,
                    remoteCertJson,
                    idBuf.bindMemory(to: UInt8.self).baseAddress,
                    identityPubEd25519.count,
                    revocationsJson,
                    minRevocationVersion,
                    nowSec,
                    streamId,
                    hostEpoch,
                    &outHandshake,
                    &outMsg1,
                    &outErr
                )
            }
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_tunnel_initiator_new")
        let msg1 = Self.copyAndFreeByteBuf(outMsg1)
        guard let handle = outHandshake else {
            throw BridgeError.rustProtocolError(
                fn: "waylode_tunnel_initiator_new",
                code: Int(WaylodeStatus_InvalidHandle.rawValue),
                message: "Rust returned null handshake handle"
            )
        }
        let sessionId = UUID().uuidString.lowercased()
        lock.lock()
        pendingHandshakes[sessionId] = handle
        lock.unlock()
        return (sessionId, msg1.base64EncodedString())
    }

    func tunnelHandshakeComplete(sessionId: String, msg2: Data) throws -> String {
        lock.lock()
        let handle = pendingHandshakes.removeValue(forKey: sessionId)
        lock.unlock()
        guard let handshake = handle else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        defer { waylode_tunnel_handshake_free(handshake) }

        var outSession: OpaquePointer?
        var outHash = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = msg2.withUnsafeBytes { msg2Buf in
            waylode_tunnel_handshake_complete(
                handshake,
                msg2Buf.bindMemory(to: UInt8.self).baseAddress,
                msg2.count,
                &outSession,
                &outHash,
                &outErr
            )
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_tunnel_handshake_complete")
        let hashData = Self.copyAndFreeByteBuf(outHash)
        guard let session = outSession else {
            throw BridgeError.rustProtocolError(
                fn: "waylode_tunnel_handshake_complete",
                code: Int(WaylodeStatus_InvalidHandle.rawValue),
                message: "Rust returned null tunnel session handle"
            )
        }
        lock.lock()
        tunnelHandles[sessionId] = session
        lock.unlock()
        return hashData.base64EncodedString()
    }

    func tunnelEncrypt(sessionId: String, plaintext: Data) throws -> Data {
        lock.lock()
        let session = tunnelHandles[sessionId]
        lock.unlock()
        guard let handle = session else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        var outCt = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = plaintext.withUnsafeBytes { ptBuf in
            waylode_tunnel_encrypt(
                handle,
                ptBuf.bindMemory(to: UInt8.self).baseAddress,
                plaintext.count,
                &outCt,
                &outErr
            )
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_tunnel_encrypt")
        return Self.copyAndFreeByteBuf(outCt)
    }

    func tunnelDecrypt(sessionId: String, ciphertext: Data) throws -> Data {
        lock.lock()
        let session = tunnelHandles[sessionId]
        lock.unlock()
        guard let handle = session else {
            throw BridgeError.tunnelSessionNotFound(sessionId)
        }
        var outPt = WaylodeByteBuf(ptr: nil, len: 0, cap: 0)
        var outErr: UnsafeMutablePointer<CChar>?
        let status: WaylodeStatus = ciphertext.withUnsafeBytes { ctBuf in
            waylode_tunnel_decrypt(
                handle,
                ctBuf.bindMemory(to: UInt8.self).baseAddress,
                ciphertext.count,
                &outPt,
                &outErr
            )
        }
        try Self.checkStatus(status, errPtr: outErr, fn: "waylode_tunnel_decrypt")
        return Self.copyAndFreeByteBuf(outPt)
    }

    func tunnelClose(sessionId: String) {
        lock.lock()
        let hs = pendingHandshakes.removeValue(forKey: sessionId)
        let session = tunnelHandles.removeValue(forKey: sessionId)
        lock.unlock()
        if let hs = hs {
            waylode_tunnel_handshake_free(hs)
        }
        if let session = session {
            waylode_tunnel_free(session)
        }
    }
}
