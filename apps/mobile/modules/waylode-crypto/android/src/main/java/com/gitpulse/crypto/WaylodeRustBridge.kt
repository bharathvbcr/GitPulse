package com.gitpulse.crypto

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import java.util.Arrays
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import uniffi.waylode_protocol.buildApprovalSigningBytes as uniffiBuildApprovalSigningBytes
import uniffi.waylode_protocol.buildSteeringSigningBytes as uniffiBuildSteeringSigningBytes
import uniffi.waylode_protocol.deriveEd25519Public as uniffiDeriveEd25519Public
import uniffi.waylode_protocol.deriveX25519Public as uniffiDeriveX25519Public
import uniffi.waylode_protocol.hashCanonical as uniffiHashCanonical
import uniffi.waylode_protocol.hashSteeringText as uniffiHashSteeringText
import uniffi.waylode_protocol.openPreview as uniffiOpenPreview
import uniffi.waylode_protocol.renderCanonicalToolInput as uniffiRenderCanonicalToolInput
import uniffi.waylode_protocol.signRelayRequest as uniffiSignRelayRequest
import uniffi.waylode_protocol.tunnelClose as uniffiTunnelClose
import uniffi.waylode_protocol.tunnelDecrypt as uniffiTunnelDecrypt
import uniffi.waylode_protocol.tunnelEncrypt as uniffiTunnelEncrypt
import uniffi.waylode_protocol.tunnelHandshakeComplete as uniffiTunnelHandshakeComplete
import uniffi.waylode_protocol.tunnelInitiatorNew as uniffiTunnelInitiatorNew
import uniffi.waylode_protocol.verifyApprovalDecision as uniffiVerifyApprovalDecision

/**
 * Thin Kotlin bridge to `libwaylode_protocol.so` via generated UniFFI bindings (Opus M4).
 * Matches frozen `uniffi_api.rs` contract (board #18) 1:1.
 *
 * Security invariants (Opus M2 & #15):
 * - Ed25519 / X25519 identity keys are encrypted at rest with an Android Keystore AES-256-GCM key.
 * - Unwrapped secret bytes live strictly in native/JVM memory for the Rust call and are
 *   immediately zeroed via `Arrays.fill(secret, 0)`.
 * - Raw private key bytes NEVER cross the JS bridge.
 * - Established Noise IK `TunnelSession` handles live in Rust's shared in-process registry keyed
 *   by opaque `session_id` so JSI `tunnelEncrypt`/`tunnelDecrypt` can operate without Base64 churn.
 */
object WaylodeRustBridge {
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val WRAP_KEY_ALIAS = "com.gitpulse.mobile.identity.wrap.aes256.v1"
    private const val PREFS_NAME = "gitpulse_wrapped_identity_keys"
    private const val PINNED_HOSTS_PREFS_NAME = "gitpulse_pinned_hosts"
    private const val ACCOUNT_IDENTITY_PUB_KEY = "account_identity_pub_ed25519_v1"
    private const val GCM_TAG_BITS = 128

    fun nativeHashCanonical(toolName: String, toolInputJson: String, cwd: String): String =
        uniffiHashCanonical(toolName, toolInputJson, cwd)

    fun nativeRenderCanonicalToolInput(toolName: String, toolInputJson: String, cwd: String): String =
        uniffiRenderCanonicalToolInput(toolName, toolInputJson, cwd)

    fun nativeBuildApprovalSigningBytes(
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: String,
        nonce: String,
        issuedAt: Long,
        expiresAt: Long,
    ): ByteArray = uniffiBuildApprovalSigningBytes(
        hostId = hostId,
        ticketId = ticketId,
        inputSha256 = inputSha256,
        decision = decision,
        nonce = nonce,
        issuedAt = issuedAt,
        expiresAt = expiresAt,
    )

    fun nativeHashSteeringText(text: String): String = uniffiHashSteeringText(text)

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
    ): String = uniffiVerifyApprovalDecision(
        decisionJson = decisionJson,
        certJson = certJson,
        identityPubEd25519 = identityPubEd25519,
        expectedHostId = expectedHostId,
        expectedTicketId = expectedTicketId,
        expectedInputSha256 = expectedInputSha256,
        revocationsJson = revocationsJson,
        minRevocationVersion = minRevocationVersion.coerceAtLeast(0L).toULong(),
        nowSec = nowSec,
    )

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
            "X-GitPulse-Device" to headers.device,
            "X-GitPulse-Timestamp" to headers.timestamp,
            "X-GitPulse-Signature" to headers.signature,
        )
    }

    fun nativeDeriveEd25519Public(secret: ByteArray): ByteArray = uniffiDeriveEd25519Public(secret)

    fun nativeDeriveX25519Public(secret: ByteArray): ByteArray = uniffiDeriveX25519Public(secret)

    fun pinAccountIdentityKey(context: Context, identityPubEd25519: ByteArray) {
        require(identityPubEd25519.size == 32) {
            "Account IdentityKey Ed25519 pubkey must be exactly 32 bytes"
        }
        wrapIdentitySecret(context, ACCOUNT_IDENTITY_PUB_KEY, identityPubEd25519)
    }

    fun pinHostEd25519PubKey(context: Context, hostDeviceId: String, hostEd25519Pub: ByteArray) {
        val trimmedId = hostDeviceId.trim()
        require(trimmedId.isNotEmpty() && trimmedId.length <= 64) {
            "Invalid hostDeviceId for Ed25519 pubkey pinning"
        }
        require(hostEd25519Pub.size == 32) {
            "Host Ed25519 pubkey must be exactly 32 bytes"
        }
        val prefs = context.getSharedPreferences(PINNED_HOSTS_PREFS_NAME, Context.MODE_PRIVATE)
        prefs.edit()
            .putString("ed25519_pub_$trimmedId", Base64.encodeToString(hostEd25519Pub, Base64.NO_WRAP))
            .apply()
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
        val identityPub = unwrapIdentitySecret(context, ACCOUNT_IDENTITY_PUB_KEY)
            ?: throw IllegalStateException("Pinned account IdentityKey pubkey missing")
        return try {
            val revOpt = revocationsJson.trim().takeIf { it.isNotEmpty() }
            val initResult = uniffiTunnelInitiatorNew(
                localX25519Secret = secret,
                remoteCertJson = remoteCertJson,
                identityPubEd25519 = identityPub,
                revocationsJson = revOpt,
                minRevocationVersion = minRevocationVersion.coerceAtLeast(0L).toULong(),
                nowSec = nowSec,
                streamId = streamId,
                hostEpoch = hostEpoch.coerceAtLeast(0L).toULong(),
            )
            initResult.sessionId to Base64.encodeToString(initResult.handshakeInit, Base64.NO_WRAP)
        } finally {
            Arrays.fill(secret, 0.toByte())
        }
    }

    fun tunnelHandshakeComplete(sessionId: String, msg2: ByteArray): String {
        val handshakeHash = uniffiTunnelHandshakeComplete(sessionId, msg2)
        return Base64.encodeToString(handshakeHash, Base64.NO_WRAP)
    }

    fun loadPinnedAccountIdentityPub(context: Context): ByteArray {
        return unwrapIdentitySecret(context, ACCOUNT_IDENTITY_PUB_KEY)
            ?: throw IllegalStateException("Pinned account IdentityKey pubkey missing")
    }

    fun tunnelEncrypt(sessionId: String, plaintext: ByteArray): String {
        val ct = uniffiTunnelEncrypt(sessionId, plaintext)
        return Base64.encodeToString(ct, Base64.NO_WRAP)
    }

    fun tunnelDecrypt(sessionId: String, ciphertext: ByteArray): ByteArray {
        return uniffiTunnelDecrypt(sessionId, ciphertext)
    }

    fun tunnelClose(sessionId: String) {
        uniffiTunnelClose(sessionId)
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
