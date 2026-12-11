package com.gitpulse.crypto

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import uniffi.waylode_protocol.ApprovalDecisionKind
import uniffi.waylode_protocol.NoiseHandshake
import uniffi.waylode_protocol.TunnelSession
import uniffi.waylode_protocol.buildApprovalSigningBytes as uniffiBuildApprovalSigningBytes
import uniffi.waylode_protocol.buildSteeringSigningBytes as uniffiBuildSteeringSigningBytes
import uniffi.waylode_protocol.deriveEd25519Public as uniffiDeriveEd25519Public
import uniffi.waylode_protocol.deriveX25519Public as uniffiDeriveX25519Public
import uniffi.waylode_protocol.hashCanonical as uniffiHashCanonical
import uniffi.waylode_protocol.hashSteeringText as uniffiHashSteeringText
import uniffi.waylode_protocol.openPreview as uniffiOpenPreview
import uniffi.waylode_protocol.renderCanonicalToolInput as uniffiRenderCanonicalToolInput
import uniffi.waylode_protocol.signRelayRequest as uniffiSignRelayRequest
import uniffi.waylode_protocol.tunnelDecrypt as uniffiTunnelDecrypt
import uniffi.waylode_protocol.tunnelEncrypt as uniffiTunnelEncrypt
import uniffi.waylode_protocol.tunnelInitiatorNew as uniffiTunnelInitiatorNew
import uniffi.waylode_protocol.verifyApprovalDecision as uniffiVerifyApprovalDecision
import java.security.KeyStore
import java.security.MessageDigest
import java.util.Arrays
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Thin Kotlin bridge to `libwaylode_protocol.so` via generated UniFFI JNA bindings
 * (`uniffi.waylode_protocol`, built from `src-tauri/crates/waylode-protocol`).
 * Matches frozen `uniffi_api.rs` contract (board #18) 1:1.
 *
 * Security invariants (Opus M2 & #15):
 * - Ed25519 / X25519 identity keys are encrypted at rest with an Android Keystore AES-256-GCM key.
 * - Unwrapped secret bytes live strictly in native/JVM memory for the Rust call and are
 *   immediately zeroed via `Arrays.fill(secret, 0)`.
 * - Raw private key bytes NEVER cross the JS bridge.
 * - Fails closed if `libwaylode_protocol.so` or generated UniFFI symbols are unavailable.
 */
object WaylodeRustBridge {
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val WRAP_KEY_ALIAS = "com.gitpulse.mobile.identity.wrap.aes256.v1"
    private const val PREFS_NAME = "gitpulse_wrapped_identity_keys"
    private const val PINNED_HOSTS_PREFS = "gitpulse_pinned_hosts"
    private const val PINNED_ACCOUNT_IDENTITY_KEY = "account_identity_pub_ed25519_v1"
    private const val GCM_TAG_BITS = 128

    private val pendingHandshakes = ConcurrentHashMap<String, NoiseHandshake>()
    private val tunnelSessions = ConcurrentHashMap<String, TunnelSession>()

    fun nativeHashCanonical(toolName: String, toolInputJson: String, cwd: String): String {
        return uniffiHashCanonical(toolName, toolInputJson, cwd)
    }

    fun nativeRenderCanonicalToolInput(toolName: String, toolInputJson: String, cwd: String): String {
        return uniffiRenderCanonicalToolInput(toolName, toolInputJson, cwd)
    }

    fun nativeBuildApprovalSigningBytes(
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: String,
        nonce: String,
        issuedAt: Long,
        expiresAt: Long,
    ): ByteArray {
        return uniffiBuildApprovalSigningBytes(
            hostId = hostId,
            ticketId = ticketId,
            inputSha256 = inputSha256,
            decision = decisionToKind(decision),
            nonce = nonce,
            issuedAt = issuedAt,
            expiresAt = expiresAt,
        )
    }

    fun nativeHashSteeringText(text: String): String {
        return uniffiHashSteeringText(text)
    }

    fun nativeBuildSteeringSigningBytes(
        hostId: String,
        sessionKey: String,
        requestId: String,
        expectRoute: String,
        textSha256: String,
        nonce: String,
        issuedAt: Long,
        expiresAt: Long,
    ): ByteArray {
        return uniffiBuildSteeringSigningBytes(
            hostId = hostId,
            sessionKey = sessionKey,
            requestId = requestId,
            expectRoute = expectRoute,
            textSha256 = textSha256,
            nonce = nonce,
            issuedAt = issuedAt,
            expiresAt = expiresAt,
        )
    }

    fun nativeVerifyApprovalDecision(
        decisionJson: String,
        certJson: String,
        identityPubEd25519: ByteArray,
        expectedHostId: String,
        expectedTicketId: String,
        expectedInputSha256: String,
        revocationsJson: String,
        minRevocationVersion: Long,
        nowSec: Long,
    ): String {
        val kind = uniffiVerifyApprovalDecision(
            decisionJson = decisionJson,
            certJson = certJson,
            identityPubEd25519 = identityPubEd25519,
            expectedHostId = expectedHostId,
            expectedTicketId = expectedTicketId,
            expectedInputSha256 = expectedInputSha256,
            revocationsJson = revocationsJson.takeIf { it.isNotBlank() },
            minRevocationVersion = minRevocationVersion.coerceAtLeast(0L).toULong(),
            nowSec = nowSec,
        )
        return kindToWireString(kind)
    }

    fun nativeDeriveEd25519Public(secret: ByteArray): ByteArray {
        return uniffiDeriveEd25519Public(secret)
    }

    fun nativeDeriveX25519Public(secret: ByteArray): ByteArray {
        return uniffiDeriveX25519Public(secret)
    }

    fun openPreviewWithStoredIdentityKey(
        context: Context,
        sealedBytes: ByteArray,
        senderEd25519Pub: ByteArray,
        expectedSenderDeviceId: String,
    ): String {
        val secret = unwrapIdentitySecret(context, "x25519_v1")
            ?: throw IllegalStateException("X25519 identity key not initialized")
        return try {
            val plaintext = uniffiOpenPreview(
                sealedBytes = sealedBytes,
                recipientX25519Secret = secret,
                senderEd25519Pub = senderEd25519Pub,
                expectedSenderDeviceId = expectedSenderDeviceId,
            )
            String(plaintext, Charsets.UTF_8)
        } finally {
            Arrays.fill(secret, 0.toByte())
        }
    }

    fun signRelayRequestWithStoredKey(
        context: Context,
        deviceId: String,
        method: String,
        requestUri: String,
        timestampMs: Long,
        bodyBytes: ByteArray,
    ): Map<String, String> {
        val secret = unwrapIdentitySecret(context, "ed25519_v1")
            ?: throw IllegalStateException("Ed25519 identity key not initialized")
        return try {
            val headers = uniffiSignRelayRequest(
                deviceId = deviceId,
                ed25519Seed = secret,
                method = method,
                requestUri = requestUri,
                timestampMs = timestampMs,
                body = bodyBytes,
            )
            mapOf(
                "X-GitPulse-Device" to headers.deviceId,
                "X-GitPulse-Timestamp" to headers.timestampMs.toString(),
                "X-GitPulse-Signature" to headers.signatureB64,
            )
        } finally {
            Arrays.fill(secret, 0.toByte())
        }
    }

    fun tunnelInitiatorNew(
        context: Context,
        remoteCertJson: String,
        revocationsJson: String,
        minRevocationVersion: Long,
        nowSec: Long,
        streamId: String,
        hostEpoch: Long,
    ): Pair<String, String> {
        val secret = unwrapIdentitySecret(context, "x25519_v1")
            ?: throw IllegalStateException("X25519 identity key not initialized")
        val identityPub = unwrapIdentitySecret(context, PINNED_ACCOUNT_IDENTITY_KEY)
            ?: throw IllegalStateException("Pinned account IdentityKey pubkey missing")
        return try {
            val handshake = uniffiTunnelInitiatorNew(
                localX25519Secret = secret,
                remoteCertJson = remoteCertJson,
                identityPubEd25519 = identityPub,
                revocationsJson = revocationsJson.takeIf { it.isNotBlank() },
                minRevocationVersion = minRevocationVersion.coerceAtLeast(0L).toULong(),
                nowSec = nowSec,
                streamId = streamId,
                hostEpoch = hostEpoch.coerceAtLeast(0L).toULong(),
            )
            val firstMessage = try {
                handshake.writeMessage(ByteArray(0))
            } catch (err: Throwable) {
                handshake.close()
                throw err
            }
            val sessionId = UUID.randomUUID().toString()
            pendingHandshakes[sessionId] = handshake
            sessionId to Base64.encodeToString(firstMessage, Base64.NO_WRAP)
        } finally {
            Arrays.fill(secret, 0.toByte())
        }
    }

    fun tunnelHandshakeComplete(sessionId: String, msg2: ByteArray): String {
        val handshake = pendingHandshakes.remove(sessionId)
            ?: throw IllegalStateException("Noise IK pending handshake not found: $sessionId")
        return try {
            handshake.readMessage(msg2)
            val session = handshake.intoTransport()
            val handshakeHash = session.handshakeHash()
            tunnelSessions[sessionId] = session
            Base64.encodeToString(handshakeHash, Base64.NO_WRAP)
        } finally {
            handshake.close()
        }
    }

    fun loadPinnedAccountIdentityPub(context: Context): ByteArray {
        return unwrapIdentitySecret(context, PINNED_ACCOUNT_IDENTITY_KEY)
            ?: throw IllegalStateException("Pinned account IdentityKey pubkey missing")
    }

    /**
     * Pins the 32-byte account IdentityKey Ed25519 public key into Keystore-wrapped storage.
     * Rejects silent overwrites unless `allowOverwrite == true` (explicit unpair/reset flow).
     */
    fun pinAccountIdentityKey(
        context: Context,
        identityPubEd25519: ByteArray,
        allowOverwrite: Boolean = false,
    ): String {
        require(identityPubEd25519.size == 32) {
            "Account IdentityKey Ed25519 public key must decode to exactly 32 bytes."
        }
        val existing = unwrapIdentitySecret(context, PINNED_ACCOUNT_IDENTITY_KEY)
        if (existing != null) {
            if (existing.contentEquals(identityPubEd25519)) {
                return sha256Hex(identityPubEd25519)
            }
            if (!allowOverwrite) {
                throw IllegalStateException(
                    "Account IdentityKey is already pinned; explicit unpair or reset flow is required to replace it.",
                )
            }
        }
        wrapIdentitySecret(context, PINNED_ACCOUNT_IDENTITY_KEY, identityPubEd25519)
        return sha256Hex(identityPubEd25519)
    }

    /**
     * Pins a desktop host's 32-byte Ed25519 public key in the shared preferences store
     * read by `WaylodeMessagingService` for FCM push preview signature verification.
     */
    fun pinHostEd25519Pub(
        context: Context,
        hostDeviceId: String,
        hostEd25519Pub: ByteArray,
    ): String {
        val trimmedId = hostDeviceId.trim()
        require(trimmedId.isNotEmpty() && trimmedId.length <= 64 && trimmedId.none { it.isISOControl() }) {
            "hostDeviceId must be 1..=64 printable characters."
        }
        require(hostEd25519Pub.size == 32) {
            "Host Ed25519 public key must decode to exactly 32 bytes."
        }
        val prefs = context.getSharedPreferences(PINNED_HOSTS_PREFS, Context.MODE_PRIVATE)
        prefs.edit()
            .putString("ed25519_pub_$trimmedId", Base64.encodeToString(hostEd25519Pub, Base64.NO_WRAP))
            .apply()
        return trimmedId
    }

    fun tunnelEncrypt(sessionId: String, plaintext: ByteArray): String {
        val session = tunnelSessions[sessionId]
            ?: throw IllegalStateException("Noise IK tunnel session not found: $sessionId")
        val ct = uniffiTunnelEncrypt(session, plaintext)
        return Base64.encodeToString(ct, Base64.NO_WRAP)
    }

    fun tunnelDecrypt(sessionId: String, ciphertext: ByteArray): ByteArray {
        val session = tunnelSessions[sessionId]
            ?: throw IllegalStateException("Noise IK tunnel session not found: $sessionId")
        return uniffiTunnelDecrypt(session, ciphertext)
    }

    fun tunnelClose(sessionId: String) {
        pendingHandshakes.remove(sessionId)?.close()
        tunnelSessions.remove(sessionId)?.close()
    }

    private fun decisionToKind(decision: String): ApprovalDecisionKind {
        return when (decision) {
            "allow_once" -> ApprovalDecisionKind.ALLOW_ONCE
            "deny" -> ApprovalDecisionKind.DENY
            "deny_and_interrupt" -> ApprovalDecisionKind.DENY_AND_INTERRUPT
            else -> throw IllegalArgumentException("Unsupported approval decision kind: $decision")
        }
    }

    private fun kindToWireString(kind: ApprovalDecisionKind): String {
        return when (kind) {
            ApprovalDecisionKind.ALLOW_ONCE -> "allow_once"
            ApprovalDecisionKind.DENY -> "deny"
            ApprovalDecisionKind.DENY_AND_INTERRUPT -> "deny_and_interrupt"
        }
    }

    private fun sha256Hex(data: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(data)
        return digest.joinToString("") { "%02x".format(it) }
    }

    fun ensureWrappedIdentitySecret(context: Context, keyName: String): ByteArray {
        unwrapIdentitySecret(context, keyName)?.let { return it }
        val secret = ByteArray(32)
        java.security.SecureRandom().nextBytes(secret)
        wrapIdentitySecret(context, keyName, secret)
        return secret
    }

    private fun getOrCreateWrapKey(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (ks.getKey(WRAP_KEY_ALIAS, null) as? SecretKey)?.let { return it }

        val keyGen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val spec = KeyGenParameterSpec.Builder(
            WRAP_KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setRandomizedEncryptionRequired(true)
            .build()
        keyGen.init(spec)
        return keyGen.generateKey()
    }

    private fun wrapIdentitySecret(context: Context, keyName: String, plaintext: ByteArray) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateWrapKey())
        val ciphertext = cipher.doFinal(plaintext)
        val iv = cipher.iv
        val combined = ByteArray(1 + iv.size + ciphertext.size)
        combined[0] = iv.size.toByte()
        System.arraycopy(iv, 0, combined, 1, iv.size)
        System.arraycopy(ciphertext, 0, combined, 1 + iv.size, ciphertext.size)

        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        prefs.edit().putString(keyName, Base64.encodeToString(combined, Base64.NO_WRAP)).apply()
    }

    private fun unwrapIdentitySecret(context: Context, keyName: String): ByteArray? {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val encoded = prefs.getString(keyName, null) ?: return null
        val combined = Base64.decode(encoded, Base64.NO_WRAP)
        if (combined.size < 14) return null
        val ivLen = combined[0].toInt() and 0xFF
        if (combined.size <= 1 + ivLen) return null
        val iv = combined.copyOfRange(1, 1 + ivLen)
        val ciphertext = combined.copyOfRange(1 + ivLen, combined.size)

        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, getOrCreateWrapKey(), GCMParameterSpec(GCM_TAG_BITS, iv))
        return cipher.doFinal(ciphertext)
    }
}
