package com.gitpulse.crypto

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONObject
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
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
    private const val DENY_P256_ALIAS = "com.gitpulse.mobile.deny.p256.v1"
    private const val META_PREFS = "gitpulse_device_meta"
    private const val KEY_DEVICE_ID = "device_id"
    private const val PREFS_NAME = "gitpulse_wrapped_identity_keys"
    private const val GCM_TAG_BITS = 128

    private val pendingHandshakes = ConcurrentHashMap<String, Long>()
    private val tunnelHandles = ConcurrentHashMap<String, Long>()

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

    fun ensureWrappedIdentitySecret(context: Context, keyName: String): ByteArray {
        unwrapIdentitySecret(context, keyName)?.let { return it }
        val secret = ByteArray(32)
        java.security.SecureRandom().nextBytes(secret)
        wrapIdentitySecret(context, keyName, secret)
        return secret
    }

    /**
     * Ensures the dedicated non-biometric AndroidKeyStore P-256 deny-only key exists and
     * returns its uncompressed 65-byte SEC1 public key (Opus M1 & M2).
     * This key is strictly for background `deny` / `deny_and_interrupt` and is NEVER
     * accepted by the host for `allow_once`.
     */
    fun ensureBackgroundDenyP256PublicKey(): ByteArray {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        if (!ks.containsAlias(DENY_P256_ALIAS)) {
            val kpg = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE)
            val spec = KeyGenParameterSpec.Builder(
                DENY_P256_ALIAS,
                KeyProperties.PURPOSE_SIGN,
            )
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setUserAuthenticationRequired(false)
                .build()
            kpg.initialize(spec)
            kpg.generateKeyPair()
        }
        val ecPub = ks.getCertificate(DENY_P256_ALIAS).publicKey as ECPublicKey
        return encodeUncompressedSec1P256(ecPub)
    }

    /**
     * Signs a `deny` or `deny_and_interrupt` decision using the non-biometric AndroidKeyStore
     * P-256 deny-only key so lock-screen background workers can sign without a FragmentActivity
     * or BiometricPrompt (Opus M1 & M2).
     */
    fun signBackgroundDenyDecision(
        context: Context,
        hostId: String,
        ticketId: String,
        inputSha256: String,
        decision: String,
        expiresAt: Long,
    ): JSONObject {
        require(decision == "deny" || decision == "deny_and_interrupt") {
            "Opus M1: signBackgroundDenyDecision accepts ONLY deny or deny_and_interrupt."
        }
        ensureBackgroundDenyP256PublicKey()
        val deviceId = getOrCreateDeviceId(context)
        val nonce = UUID.randomUUID().toString()
        val issuedAt = System.currentTimeMillis() / 1000L
        val effectiveExpiresAt = if (expiresAt > issuedAt) expiresAt else issuedAt + 300L

        val signingBytes = nativeBuildApprovalSigningBytes(
            hostId = hostId,
            ticketId = ticketId,
            inputSha256 = inputSha256,
            decision = decision,
            nonce = nonce,
            issuedAt = issuedAt,
            expiresAt = effectiveExpiresAt,
        )

        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val privateKey = ks.getKey(DENY_P256_ALIAS, null) as PrivateKey
        val sigDer = Signature.getInstance("SHA256withECDSA").apply {
            initSign(privateKey)
            update(signingBytes)
        }.sign()

        return JSONObject().apply {
            put("host_id", hostId)
            put("ticket_id", ticketId)
            put("input_sha256", inputSha256)
            put("decision", decision)
            put("nonce", nonce)
            put("issued_at", issuedAt)
            put("expires_at", effectiveExpiresAt)
            put("device_id", deviceId)
            put("sig_p256_der_b64", Base64.encodeToString(sigDer, Base64.NO_WRAP))
            put("key_scope", "background_deny_only")
        }
    }

    fun getOrCreateDeviceId(context: Context): String {
        val prefs = context.getSharedPreferences(META_PREFS, Context.MODE_PRIVATE)
        prefs.getString(KEY_DEVICE_ID, null)?.takeIf { it.isNotEmpty() }?.let { return it }
        val generated = "android-${UUID.randomUUID()}"
        prefs.edit().putString(KEY_DEVICE_ID, generated).apply()
        return generated
    }

    private fun encodeUncompressedSec1P256(pub: ECPublicKey): ByteArray {
        val x = toFixed32Bytes(pub.w.affineX.toByteArray())
        val y = toFixed32Bytes(pub.w.affineY.toByteArray())
        val sec1 = ByteArray(65)
        sec1[0] = 0x04
        System.arraycopy(x, 0, sec1, 1, 32)
        System.arraycopy(y, 0, sec1, 33, 32)
        return sec1
    }

    private fun toFixed32Bytes(src: ByteArray): ByteArray {
        val out = ByteArray(32)
        if (src.size >= 32) {
            System.arraycopy(src, src.size - 32, out, 0, 32)
        } else {
            System.arraycopy(src, 0, out, 32 - src.size, src.size)
        }
        return out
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
