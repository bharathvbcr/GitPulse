package com.gitpulse.crypto

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import com.gitpulse.protocol.ApprovalDecisionKind
import com.gitpulse.protocol.NoiseHandshake
import com.gitpulse.protocol.TunnelSession
import com.gitpulse.protocol.buildApprovalSigningBytes as uniffiBuildApprovalSigningBytes
import com.gitpulse.protocol.buildSteeringSigningBytes as uniffiBuildSteeringSigningBytes
import com.gitpulse.protocol.deriveEd25519Public as uniffiDeriveEd25519Public
import com.gitpulse.protocol.deriveX25519Public as uniffiDeriveX25519Public
import com.gitpulse.protocol.hashCanonical as uniffiHashCanonical
import com.gitpulse.protocol.hashSteeringText as uniffiHashSteeringText
import com.gitpulse.protocol.openPreview as uniffiOpenPreview
import com.gitpulse.protocol.renderCanonicalToolInput as uniffiRenderCanonicalToolInput
import com.gitpulse.protocol.signRelayRequest as uniffiSignRelayRequest
import com.gitpulse.protocol.tunnelDecrypt as uniffiTunnelDecrypt
import com.gitpulse.protocol.tunnelEncrypt as uniffiTunnelEncrypt
import com.gitpulse.protocol.tunnelInitiatorNew as uniffiTunnelInitiatorNew
import com.gitpulse.protocol.verifyApprovalDecision as uniffiVerifyApprovalDecision
import java.security.KeyStore
import java.util.Arrays
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Thin Kotlin bridge to `libwaylode_protocol.so` via UniFFI + JNA (`com.gitpulse.protocol`, Opus M4).
 * Matches frozen `uniffi_api.rs` contract (board #18) 1:1.
 *
 * Security invariants (Opus M2 & #15):
 * - Ed25519 / X25519 identity keys are encrypted at rest with an Android Keystore AES-256-GCM key.
 * - Unwrapped secret bytes live strictly in native/JVM memory for the Rust call and are
 *   immediately zeroed via `Arrays.fill(secret, 0)`.
 * - Raw private key bytes NEVER cross the JS bridge.
 * - Fails fast if `libwaylode_protocol.so` cannot be loaded.
 */
object WaylodeRustBridge {
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val WRAP_KEY_ALIAS = "com.gitpulse.mobile.identity.wrap.aes256.v1"
    private const val PREFS_NAME = "gitpulse_wrapped_identity_keys"
    private const val GCM_TAG_BITS = 128

    private val pendingHandshakes = ConcurrentHashMap<String, NoiseHandshake>()
    private val tunnelHandles = ConcurrentHashMap<String, TunnelSession>()

    init {
        // Fail fast if the native UniFFI shared library is missing or incompatible.
        System.loadLibrary("waylode_protocol")
    }

    private fun parseDecisionKind(decision: String): ApprovalDecisionKind = when (decision) {
        "allow_once" -> ApprovalDecisionKind.ALLOW_ONCE
        "deny" -> ApprovalDecisionKind.DENY
        "deny_and_interrupt" -> ApprovalDecisionKind.DENY_AND_INTERRUPT
        else -> throw IllegalArgumentException("Invalid approval decision kind: $decision")
    }

    private fun formatDecisionKind(kind: ApprovalDecisionKind): String = when (kind) {
        ApprovalDecisionKind.ALLOW_ONCE -> "allow_once"
        ApprovalDecisionKind.DENY -> "deny"
        ApprovalDecisionKind.DENY_AND_INTERRUPT -> "deny_and_interrupt"
    }

    private fun requireNonNegativeULong(value: Long, field: String): ULong {
        require(value >= 0L) { "$field must be non-negative (got $value)" }
        return value.toULong()
    }

    fun nativeHashCanonical(toolName: String, toolInputJson: String, cwd: String): String =
        uniffiHashCanonical(toolName = toolName, toolInputJson = toolInputJson, cwd = cwd)

    fun nativeRenderCanonicalToolInput(toolName: String, toolInputJson: String, cwd: String): String =
        uniffiRenderCanonicalToolInput(toolName = toolName, toolInputJson = toolInputJson, cwd = cwd)

    fun nativeBuildApprovalSigningBytes(
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: String,
        nonce: String,
        issuedAt: Long,
        expiresAt: Long,
        stepUpConfirmed: Boolean,
    ): ByteArray = uniffiBuildApprovalSigningBytes(
        hostId = hostId,
        ticketId = ticketId,
        inputSha256 = inputSha256,
        decision = parseDecisionKind(decision),
        nonce = nonce,
        issuedAt = issuedAt,
        expiresAt = expiresAt,
        stepUpConfirmed = stepUpConfirmed,
    )

    fun nativeHashSteeringText(text: String): String = uniffiHashSteeringText(text = text)

    fun nativeBuildSteeringSigningBytes(
        hostId: String,
        sessionKey: String,
        requestId: String,
        expectRoute: String,
        textSha256: String,
        nonce: String,
        issuedAt: Long,
        expiresAt: Long,
    ): ByteArray = uniffiBuildSteeringSigningBytes(
        hostId = hostId,
        sessionKey = sessionKey,
        requestId = requestId,
        expectRoute = expectRoute,
        textSha256 = textSha256,
        nonce = nonce,
        issuedAt = issuedAt,
        expiresAt = expiresAt,
    )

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
            revocationsJson = revocationsJson,
            minRevocationVersion = requireNonNegativeULong(minRevocationVersion, "minRevocationVersion"),
            nowSec = nowSec,
        )
        return formatDecisionKind(kind)
    }

    fun nativeOpenPreview(
        sealedBytes: ByteArray,
        recipientX25519Secret: ByteArray,
        senderEd25519Pub: ByteArray,
        expectedSenderDeviceId: String,
    ): ByteArray = uniffiOpenPreview(
        sealedBytes = sealedBytes,
        recipientX25519Secret = recipientX25519Secret,
        senderEd25519Pub = senderEd25519Pub,
        expectedSenderDeviceId = expectedSenderDeviceId,
    )

    fun nativeSignRelayRequest(
        deviceId: String,
        ed25519Seed: ByteArray,
        method: String,
        requestUri: String,
        timestampMs: Long,
        body: ByteArray,
    ): Map<String, String> {
        val headers = uniffiSignRelayRequest(
            deviceId = deviceId,
            ed25519Seed = ed25519Seed,
            method = method,
            requestUri = requestUri,
            timestampMs = timestampMs,
            body = body,
        )
        return mapOf(
            "X-GitPulse-Device" to headers.deviceId,
            "X-GitPulse-Timestamp" to headers.timestampMs.toString(),
            "X-GitPulse-Signature" to headers.signatureB64,
        )
    }

    fun nativeDeriveEd25519Public(secret: ByteArray): ByteArray =
        uniffiDeriveEd25519Public(secret = secret)

    fun nativeDeriveX25519Public(secret: ByteArray): ByteArray =
        uniffiDeriveX25519Public(secret = secret)

    fun openPreviewWithStoredIdentityKey(
        context: Context,
        sealedBytes: ByteArray,
        senderEd25519Pub: ByteArray,
        expectedSenderDeviceId: String,
    ): String {
        val secret = unwrapIdentitySecret(context, "x25519_v1")
            ?: throw IllegalStateException("X25519 identity key not initialized")
        return try {
            val plaintext = nativeOpenPreview(
                sealedBytes,
                secret,
                senderEd25519Pub,
                expectedSenderDeviceId,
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
            nativeSignRelayRequest(deviceId, secret, method, requestUri, timestampMs, bodyBytes)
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
        val identityPub = unwrapIdentitySecret(context, "account_identity_pub_ed25519_v1")
            ?: throw IllegalStateException("Pinned account IdentityKey pubkey missing")
        return try {
            val handshake = uniffiTunnelInitiatorNew(
                localX25519Secret = secret,
                remoteCertJson = remoteCertJson,
                identityPubEd25519 = identityPub,
                revocationsJson = revocationsJson.takeIf { it.isNotEmpty() },
                minRevocationVersion = requireNonNegativeULong(minRevocationVersion, "minRevocationVersion"),
                nowSec = nowSec,
                streamId = streamId,
                hostEpoch = requireNonNegativeULong(hostEpoch, "hostEpoch"),
            )
            val firstMessage = try {
                handshake.writeMessage(ByteArray(0))
            } catch (e: Throwable) {
                handshake.close()
                throw e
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
            tunnelHandles[sessionId] = session
            Base64.encodeToString(handshakeHash, Base64.NO_WRAP)
        } finally {
            handshake.close()
        }
    }

    fun loadPinnedAccountIdentityPub(context: Context): ByteArray {
        return unwrapIdentitySecret(context, "account_identity_pub_ed25519_v1")
            ?: throw IllegalStateException("Pinned account IdentityKey pubkey missing")
    }

    fun tunnelEncrypt(sessionId: String, plaintext: ByteArray): String {
        val session = tunnelHandles[sessionId]
            ?: throw IllegalStateException("Noise IK tunnel session not found: $sessionId")
        val ct = uniffiTunnelEncrypt(session = session, plaintext = plaintext)
        return Base64.encodeToString(ct, Base64.NO_WRAP)
    }

    fun tunnelDecrypt(sessionId: String, ciphertext: ByteArray): ByteArray {
        val session = tunnelHandles[sessionId]
            ?: throw IllegalStateException("Noise IK tunnel session not found: $sessionId")
        return uniffiTunnelDecrypt(session = session, ciphertext = ciphertext)
    }

    fun tunnelClose(sessionId: String) {
        pendingHandshakes.remove(sessionId)?.close()
        tunnelHandles.remove(sessionId)?.close()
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
