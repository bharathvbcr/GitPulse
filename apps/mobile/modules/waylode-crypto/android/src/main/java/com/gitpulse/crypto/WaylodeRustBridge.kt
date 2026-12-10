package com.gitpulse.crypto

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import java.util.Arrays
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Thin Kotlin bridge to `libwaylode_protocol.so` (src-tauri/crates/waylode-protocol UniFFI / JNI, Opus M4).
 * Matches frozen `uniffi_api.rs` contract (board #18) 1:1.
 *
 * Security invariants (Opus M2 & #15):
 * - Ed25519 / X25519 identity keys are encrypted at rest with an Android Keystore AES-256-GCM key.
 * - Unwrapped secret bytes live strictly in native/JVM memory for the Rust call and are
 *   immediately zeroed via `Arrays.fill(secret, 0)`.
 * - Raw private key bytes NEVER cross the JS bridge.
 */
object WaylodeRustBridge {
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val WRAP_KEY_ALIAS = "com.gitpulse.mobile.identity.wrap.aes256.v1"
    private const val PREFS_NAME = "gitpulse_wrapped_identity_keys"
    private const val GCM_TAG_BITS = 128

    private val pendingHandshakes = ConcurrentHashMap<String, Long>()
    private val tunnelHandles = ConcurrentHashMap<String, Long>()
    private val transportHandles = ConcurrentHashMap<String, Long>()

    init {
        try {
            System.loadLibrary("waylode_protocol")
        } catch (_: UnsatisfiedLinkError) {
            // Native .so is built via `cargo ndk` during Android prebuild/CI.
        }
    }

    external fun nativeHashCanonical(toolName: String, toolInputJson: String, cwd: String): String
    external fun nativeRenderCanonicalToolInput(toolName: String, toolInputJson: String, cwd: String): String

    external fun nativeBuildApprovalSigningBytes(
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: String,
        nonce: String,
        issuedAt: Long,
        expiresAt: Long,
    ): ByteArray

    external fun nativeHashSteeringText(text: String): String

    external fun nativeBuildSteeringSigningBytes(
        hostId: String,
        sessionKey: String,
        requestId: String,
        expectRoute: String,
        textSha256: String,
        nonce: String,
        issuedAt: Long,
        expiresAt: Long,
    ): ByteArray

    external fun nativeVerifyApprovalDecision(
        decisionJson: String,
        certJson: String,
        identityPubEd25519: ByteArray,
        expectedHostId: String,
        expectedTicketId: String,
        expectedInputSha256: String,
        revocationsJson: String,
        minRevocationVersion: Long,
        nowSec: Long,
    ): String

    external fun nativeOpenPreview(
        sealedBytes: ByteArray,
        recipientX25519Secret: ByteArray,
        senderEd25519Pub: ByteArray,
        expectedSenderDeviceId: String,
    ): ByteArray

    external fun nativeSignRelayRequest(
        deviceId: String,
        ed25519Seed: ByteArray,
        method: String,
        requestUri: String,
        timestampMs: Long,
        body: ByteArray,
    ): Map<String, String>

    external fun nativeTunnelInitiatorNew(
        localX25519Secret: ByteArray,
        remoteCertJson: String,
        identityPubEd25519: ByteArray,
        revocationsJson: String,
        minRevocationVersion: Long,
        nowSec: Long,
        streamId: String,
        hostEpoch: Long,
    ): Pair<Long, ByteArray>

    external fun nativeTunnelHandshakeComplete(handshakeHandle: Long, msg2: ByteArray): Pair<Long, ByteArray>
    external fun nativeTunnelHandshakeFree(handshakeHandle: Long)
    external fun nativeTunnelEncrypt(handle: Long, plaintext: ByteArray): ByteArray
    external fun nativeTunnelDecrypt(handle: Long, ciphertext: ByteArray): ByteArray
    external fun nativeTunnelFree(handle: Long)
    external fun nativeDeriveEd25519Public(secret: ByteArray): ByteArray
    external fun nativeDeriveX25519Public(secret: ByteArray): ByteArray

    interface NativeTransportCallback {
        fun onStateChange(state: String)
        fun onMessage(decryptedJson: String)
        fun onError(errorMessage: String)
        fun onClose(code: Int, reason: String)
    }

    external fun nativeTransportOpen(
        relayBaseUrl: String,
        deviceId: String,
        ed25519Seed: ByteArray,
        localX25519Secret: ByteArray,
        identityPubEd25519: ByteArray,
        hostId: String,
        remoteCertJson: String,
        deviceCertJson: String?,
        initialHostEpoch: Long,
        initialLastSeq: Long,
        heartbeatIntervalMs: Long,
        readTimeoutMs: Long,
        handshakeTimeoutMs: Long,
        callback: NativeTransportCallback,
    ): Long

    external fun nativeTransportSendEvent(handle: Long, payloadJson: String)
    external fun nativeTransportNotifyForeground(handle: Long)
    external fun nativeTransportNotifyNetworkChanged(handle: Long)
    external fun nativeTransportUpdateHostEpoch(handle: Long, newEpoch: Long)
    external fun nativeTransportClose(handle: Long)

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
            val (handle, firstMessage) = nativeTunnelInitiatorNew(
                secret,
                remoteCertJson,
                identityPub,
                revocationsJson,
                minRevocationVersion,
                nowSec,
                streamId,
                hostEpoch,
            )
            val sessionId = UUID.randomUUID().toString()
            pendingHandshakes[sessionId] = handle
            sessionId to Base64.encodeToString(firstMessage, Base64.NO_WRAP)
        } finally {
            Arrays.fill(secret, 0.toByte())
        }
    }

    fun tunnelHandshakeComplete(sessionId: String, msg2: ByteArray): String {
        val handshakeHandle = pendingHandshakes.remove(sessionId)
            ?: throw IllegalStateException("Noise IK pending handshake not found: $sessionId")
        return try {
            val (sessionHandle, handshakeHash) = nativeTunnelHandshakeComplete(handshakeHandle, msg2)
            tunnelHandles[sessionId] = sessionHandle
            Base64.encodeToString(handshakeHash, Base64.NO_WRAP)
        } finally {
            nativeTunnelHandshakeFree(handshakeHandle)
        }
    }

    fun loadPinnedAccountIdentityPub(context: Context): ByteArray {
        return unwrapIdentitySecret(context, "account_identity_pub_ed25519_v1")
            ?: throw IllegalStateException("Pinned account IdentityKey pubkey missing")
    }

    fun tunnelEncrypt(sessionId: String, plaintext: ByteArray): String {
        val handle = tunnelHandles[sessionId]
            ?: throw IllegalStateException("Noise IK tunnel session not found: $sessionId")
        val ct = nativeTunnelEncrypt(handle, plaintext)
        return Base64.encodeToString(ct, Base64.NO_WRAP)
    }

    fun tunnelDecrypt(sessionId: String, ciphertext: ByteArray): ByteArray {
        val handle = tunnelHandles[sessionId]
            ?: throw IllegalStateException("Noise IK tunnel session not found: $sessionId")
        return nativeTunnelDecrypt(handle, ciphertext)
    }

    fun tunnelClose(sessionId: String) {
        pendingHandshakes.remove(sessionId)?.let { nativeTunnelHandshakeFree(it) }
        val handle = tunnelHandles.remove(sessionId) ?: return
        nativeTunnelFree(handle)
    }

    fun transportOpen(
        context: Context,
        relayBaseUrl: String,
        deviceId: String,
        hostId: String,
        remoteCertJson: String,
        deviceCertJson: String?,
        initialHostEpoch: Long,
        initialLastSeq: Long,
        heartbeatIntervalMs: Long,
        readTimeoutMs: Long,
        handshakeTimeoutMs: Long,
        onEvent: (Map<String, Any>) -> Unit,
    ): String {
        val edSecret = unwrapIdentitySecret(context, "ed25519_v1")
            ?: throw IllegalStateException("Ed25519 identity key not initialized")
        val xSecret = unwrapIdentitySecret(context, "x25519_v1")
            ?: run {
                Arrays.fill(edSecret, 0.toByte())
                throw IllegalStateException("X25519 identity key not initialized")
            }
        val identityPub = unwrapIdentitySecret(context, "account_identity_pub_ed25519_v1")
            ?: run {
                Arrays.fill(edSecret, 0.toByte())
                Arrays.fill(xSecret, 0.toByte())
                throw IllegalStateException("Pinned account IdentityKey pubkey missing")
            }

        val sessionId = UUID.randomUUID().toString()
        val callback = object : NativeTransportCallback {
            override fun onStateChange(state: String) {
                onEvent(mapOf("session_id" to sessionId, "kind" to "state", "state" to state))
            }

            override fun onMessage(decryptedJson: String) {
                onEvent(mapOf("session_id" to sessionId, "kind" to "message", "data" to decryptedJson))
            }

            override fun onError(errorMessage: String) {
                onEvent(mapOf("session_id" to sessionId, "kind" to "error", "message" to errorMessage))
            }

            override fun onClose(code: Int, reason: String) {
                onEvent(mapOf("session_id" to sessionId, "kind" to "close", "code" to code, "reason" to reason))
            }
        }

        return try {
            val handle = nativeTransportOpen(
                relayBaseUrl,
                deviceId,
                edSecret,
                xSecret,
                identityPub,
                hostId,
                remoteCertJson,
                deviceCertJson,
                initialHostEpoch,
                initialLastSeq,
                heartbeatIntervalMs,
                readTimeoutMs,
                handshakeTimeoutMs,
                callback,
            )
            transportHandles[sessionId] = handle
            sessionId
        } finally {
            Arrays.fill(edSecret, 0.toByte())
            Arrays.fill(xSecret, 0.toByte())
        }
    }

    fun transportSendEvent(sessionId: String, payloadJson: String) {
        val handle = transportHandles[sessionId]
            ?: throw IllegalStateException("Native transport session not found: $sessionId")
        nativeTransportSendEvent(handle, payloadJson)
    }

    fun transportNotifyForeground(sessionId: String) {
        val handle = transportHandles[sessionId]
            ?: throw IllegalStateException("Native transport session not found: $sessionId")
        nativeTransportNotifyForeground(handle)
    }

    fun transportNotifyNetworkChanged(sessionId: String) {
        val handle = transportHandles[sessionId]
            ?: throw IllegalStateException("Native transport session not found: $sessionId")
        nativeTransportNotifyNetworkChanged(handle)
    }

    fun transportUpdateHostEpoch(sessionId: String, newEpoch: Long) {
        val handle = transportHandles[sessionId]
            ?: throw IllegalStateException("Native transport session not found: $sessionId")
        nativeTransportUpdateHostEpoch(handle, newEpoch)
    }

    fun transportClose(sessionId: String) {
        val handle = transportHandles.remove(sessionId) ?: return
        nativeTransportClose(handle)
    }

    fun transportCloseAll() {
        val keys = transportHandles.keys.toList()
        for (id in keys) {
            transportClose(id)
        }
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
