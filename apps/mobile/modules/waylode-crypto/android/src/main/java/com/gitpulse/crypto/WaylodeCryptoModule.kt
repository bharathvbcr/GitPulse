package com.gitpulse.crypto

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import android.util.Base64
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import expo.modules.kotlin.Promise
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.util.Arrays
import java.util.UUID

/**
 * Waylode Native Crypto & Hardware Signing Expo Module for Android (Opus M1–M4).
 * Aligned 100% with `src-tauri/crates/waylode-protocol` (board #18).
 */
class WaylodeCryptoModule : Module() {
    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val APPROVAL_P256_ALIAS = "com.gitpulse.mobile.approval.p256.v1"
        private const val META_PREFS = "gitpulse_device_meta"
        private const val KEY_DEVICE_ID = "device_id"
        private const val KEY_STRONGBOX_BACKED = "strongbox_backed"
        private const val PAIRED_HOST_KEY = "paired_host_v1"
    }

    private val reactContext: Context
        get() = requireNotNull(appContext.reactContext) { "Android ReactContext unavailable" }

    override fun definition() = ModuleDefinition {
        Name("WaylodeCrypto")

        AsyncFunction("ensureDeviceKeys") {
            ensureOrCreateDeviceKeys()
        }

        AsyncFunction("verifyPairingQr") { rawQrPayload: String, nowMs: Long? ->
            val tsMs = nowMs ?: System.currentTimeMillis()
            val verifiedJson = WaylodeRustBridge.nativeVerifyPairingQr(rawQrPayload, tsMs)
            jsonObjectToMap(JSONObject(verifiedJson))
        }

        AsyncFunction("completeEnrollment") { request: Map<String, Any?> ->
            runNativeEnrollment(request)
        }

        AsyncFunction("getPairedHost") {
            loadPairedHostSummary()
        }

        AsyncFunction("clearPairedHost") {
            WaylodeRustBridge.deleteWrappedBlob(reactContext, PAIRED_HOST_KEY)
        }

        AsyncFunction("hashCanonical") { toolName: String, toolInputJson: String, cwd: String ->
            WaylodeRustBridge.nativeHashCanonical(toolName, toolInputJson, cwd)
        }

        AsyncFunction("renderCanonicalToolInput") { toolName: String, toolInputJson: String, cwd: String ->
            WaylodeRustBridge.nativeRenderCanonicalToolInput(toolName, toolInputJson, cwd)
        }

        AsyncFunction("signRelayRequest") { method: String, requestUri: String, timestampMs: Long, bodyBytesB64: String ->
            val bodyBytes = Base64.decode(bodyBytesB64, Base64.DEFAULT)
            val deviceId = ensureDeviceId()
            WaylodeRustBridge.signRelayRequestWithStoredKey(
                reactContext,
                deviceId,
                method,
                requestUri,
                timestampMs,
                bodyBytes,
            )
        }

        AsyncFunction("openPreview") { previewCtB64: String, senderEd25519PubB64: String, expectedSenderDeviceId: String ->
            val sealed = Base64.decode(previewCtB64, Base64.DEFAULT)
            val senderPub = Base64.decode(senderEd25519PubB64, Base64.DEFAULT)
            val plaintextJson = WaylodeRustBridge.openPreviewWithStoredIdentityKey(
                reactContext,
                sealed,
                senderPub,
                expectedSenderDeviceId,
            )
            val obj = JSONObject(plaintextJson)
            mapOf(
                "ticket_id" to obj.optString("ticket_id"),
                "title" to obj.optString("title"),
                "subtitle" to obj.optString("subtitle"),
                "body" to obj.optString("body"),
            )
        }

        AsyncFunction("tunnelInitiatorNew") { params: Map<String, Any?> ->
            val explicitCert = params["remote_cert_json"] as? String ?: ""
            val certHandle = params["cert_handle"] as? String ?: ""
            val remoteCertJson = if (explicitCert.isNotEmpty()) {
                explicitCert
            } else if (certHandle.isNotEmpty()) {
                resolveRemoteCertJson(certHandle)
            } else {
                throw IllegalArgumentException("tunnelInitiatorNew requires remote_cert_json or cert_handle")
            }
            val revocationsJson = params["revocations_json"] as? String ?: ""
            val minRevVersion = (params["min_revocation_version"] as? Number)?.toLong() ?: 0L
            val nowSec = (params["now_sec"] as? Number)?.toLong() ?: (System.currentTimeMillis() / 1000L)
            val streamId = params["stream_id"] as? String ?: ""
            val hostEpoch = (params["host_epoch"] as? Number)?.toLong() ?: 0L

            val (sessionId, initB64) = WaylodeRustBridge.tunnelInitiatorNew(
                reactContext,
                remoteCertJson,
                revocationsJson,
                minRevVersion,
                nowSec,
                streamId,
                hostEpoch,
            )
            mapOf(
                "session_id" to sessionId,
                "handshake_init_b64" to initB64,
            )
        }

        AsyncFunction("tunnelHandshakeComplete") { sessionId: String, msg2B64: String ->
            val msg2 = Base64.decode(msg2B64, Base64.DEFAULT)
            require(msg2.isNotEmpty()) { "Invalid base64 Noise IK msg2 payload" }
            val handshakeHashB64 = WaylodeRustBridge.tunnelHandshakeComplete(sessionId, msg2)
            mapOf(
                "session_id" to sessionId,
                "handshake_hash_b64" to handshakeHashB64,
            )
        }

        AsyncFunction("tunnelEncrypt") { sessionId: String, plaintextB64: String ->
            val plaintext = Base64.decode(plaintextB64, Base64.DEFAULT)
            WaylodeRustBridge.tunnelEncrypt(sessionId, plaintext)
        }

        AsyncFunction("tunnelDecrypt") { sessionId: String, ciphertextB64: String ->
            val ct = Base64.decode(ciphertextB64, Base64.DEFAULT)
            val plaintext = WaylodeRustBridge.tunnelDecrypt(sessionId, ct)
            Base64.encodeToString(plaintext, Base64.NO_WRAP)
        }

        AsyncFunction("tunnelClose") { sessionId: String ->
            WaylodeRustBridge.tunnelClose(sessionId)
        }

        AsyncFunction("presentApprovalSheet") { request: Map<String, Any?>, promise: Promise ->
            val activity = appContext.currentActivity as? FragmentActivity
            if (activity == null) {
                promise.resolve(
                    mapOf(
                        "status" to "cancelled",
                        "error_message" to "Active FragmentActivity unavailable for native approval sheet",
                    ),
                )
                return@AsyncFunction
            }
            activity.runOnUiThread {
                WaylodeApprovalSheetPresenter.present(
                    activity = activity,
                    request = request,
                    deviceId = ensureDeviceId(),
                    prepareSignature = { prepareP256Signature() },
                    onOutcome = { outcome -> promise.resolve(outcome) },
                )
            }
        }

        // Opus #23 P1: Steering confirmation MUST be rendered and P-256 biometric-signed natively
        // so compromised JS/OTA cannot forge HumanConfirmed mailbox envelopes.
        AsyncFunction("presentSteeringConfirmSheet") { request: Map<String, Any?>, promise: Promise ->
            val activity = appContext.currentActivity as? FragmentActivity
            if (activity == null) {
                promise.resolve(
                    mapOf(
                        "status" to "cancelled",
                        "error_message" to "Active FragmentActivity unavailable for native steering sheet",
                    ),
                )
                return@AsyncFunction
            }
            activity.runOnUiThread {
                WaylodeSteeringSheetPresenter.present(
                    activity = activity,
                    request = request,
                    deviceId = ensureDeviceId(),
                    prepareSignature = { prepareP256Signature() },
                    onOutcome = { outcome -> promise.resolve(outcome) },
                )
            }
        }

        // Opus M1: Notification quick-action signing ONLY permits deny and deny_and_interrupt.
        AsyncFunction("signDenyDecision") { request: Map<String, Any?>, promise: Promise ->
            val decision = request["decision"] as? String
            if (decision != "deny" && decision != "deny_and_interrupt") {
                promise.reject(
                    "ERR_FORBIDDEN_DECISION",
                    "Opus M1: signDenyDecision accepts ONLY deny or deny_and_interrupt.",
                    null,
                )
                return@AsyncFunction
            }

            val activity = appContext.currentActivity as? FragmentActivity
            if (activity == null) {
                promise.reject("ERR_NO_ACTIVITY", "FragmentActivity required for StrongBox biometric signing", null)
                return@AsyncFunction
            }

            val hostId = request["host_id"] as? String ?: ""
            val ticketId = request["ticket_id"] as? String ?: ""
            val inputSha256 = request["input_sha256"] as? String ?: ""
            val expiresAt = (request["expires_at"] as? Number)?.toLong() ?: 0L
            val nonce = UUID.randomUUID().toString()
            val issuedAt = System.currentTimeMillis() / 1000L
            val deviceId = ensureDeviceId()

            val signingBytes = WaylodeRustBridge.nativeBuildApprovalSigningBytes(
                hostId = hostId,
                ticketId = ticketId,
                inputSha256 = inputSha256,
                decision = decision,
                nonce = nonce,
                issuedAt = issuedAt,
                expiresAt = expiresAt,
            )

            activity.runOnUiThread {
                val signature = prepareP256Signature()
                val executor = ContextCompat.getMainExecutor(activity)
                val prompt = BiometricPrompt(
                    activity,
                    executor,
                    object : BiometricPrompt.AuthenticationCallback() {
                        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                            try {
                                val unlockedSig = requireNotNull(result.cryptoObject?.signature)
                                unlockedSig.update(signingBytes)
                                val sigDer = unlockedSig.sign()
                                promise.resolve(
                                    mapOf(
                                        "host_id" to hostId,
                                        "ticket_id" to ticketId,
                                        "input_sha256" to inputSha256,
                                        "decision" to decision,
                                        "nonce" to nonce,
                                        "issued_at" to issuedAt,
                                        "expires_at" to expiresAt,
                                        "device_id" to deviceId,
                                        "sig_p256_der_b64" to Base64.encodeToString(sigDer, Base64.NO_WRAP),
                                    ),
                                )
                            } catch (e: Throwable) {
                                promise.reject("ERR_SIGN_FAILED", e.message, e)
                            }
                        }

                        override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                            promise.reject("ERR_BIOMETRIC", errString.toString(), null)
                        }
                    },
                )
                val info = BiometricPrompt.PromptInfo.Builder()
                    .setTitle("Confirm Deny Decision")
                    .setSubtitle("Sign $decision with hardware P-256 key")
                    .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
                    .setNegativeButtonText("Cancel")
                    .build()
                prompt.authenticate(info, BiometricPrompt.CryptoObject(signature))
            }
        }

        AsyncFunction("verifyApprovalDecision") { params: Map<String, Any?> ->
            val identityPub = WaylodeRustBridge.loadPinnedAccountIdentityPub(reactContext)
            WaylodeRustBridge.nativeVerifyApprovalDecision(
                decisionJson = params["decision_json"] as? String ?: "",
                certJson = params["cert_json"] as? String ?: "",
                identityPubEd25519 = identityPub,
                expectedHostId = params["expected_host_id"] as? String ?: "",
                expectedTicketId = params["expected_ticket_id"] as? String ?: "",
                expectedInputSha256 = params["expected_input_sha256"] as? String ?: "",
                revocationsJson = params["revocations_json"] as? String ?: "",
                minRevocationVersion = (params["min_revocation_version"] as? Number)?.toLong() ?: 0L,
                nowSec = (params["now_sec"] as? Number)?.toLong() ?: (System.currentTimeMillis() / 1000L),
            )
        }

        AsyncFunction("authenticateBiometricStepUp") { reason: String, promise: Promise ->
            val activity = appContext.currentActivity as? FragmentActivity
            if (activity == null) {
                promise.resolve(mapOf("ok" to false, "error_message" to "No active FragmentActivity"))
                return@AsyncFunction
            }
            activity.runOnUiThread {
                val executor = ContextCompat.getMainExecutor(activity)
                val prompt = BiometricPrompt(
                    activity,
                    executor,
                    object : BiometricPrompt.AuthenticationCallback() {
                        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                            promise.resolve(
                                mapOf(
                                    "ok" to true,
                                    "attested_at_ms" to System.currentTimeMillis(),
                                ),
                            )
                        }

                        override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                            promise.resolve(mapOf("ok" to false, "error_message" to errString.toString()))
                        }
                    },
                )
                val info = BiometricPrompt.PromptInfo.Builder()
                    .setTitle("Waylode Biometric Step-Up")
                    .setSubtitle(reason)
                    .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
                    .setNegativeButtonText("Cancel")
                    .build()
                prompt.authenticate(info)
            }
        }

        View(WaylodeApprovalSheetView::class) {
            Prop("request") { view: WaylodeApprovalSheetView, request: Map<String, Any?> ->
                view.configure(request)
            }
            Events("onOutcome")
        }
    }

    private fun ensureOrCreateDeviceKeys(): Map<String, Any> {
        val deviceId = ensureDeviceId()
        val strongBoxBacked = ensureApprovalP256KeyPair()
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val ecPub = ks.getCertificate(APPROVAL_P256_ALIAS).publicKey as ECPublicKey
        val sec1P256 = encodeUncompressedSec1P256(ecPub)

        val edSecret = WaylodeRustBridge.ensureWrappedIdentitySecret(reactContext, "ed25519_v1")
        val edPub = try {
            WaylodeRustBridge.nativeDeriveEd25519Public(edSecret)
        } finally {
            Arrays.fill(edSecret, 0.toByte())
        }

        val xSecret = WaylodeRustBridge.ensureWrappedIdentitySecret(reactContext, "x25519_v1")
        val xPub = try {
            WaylodeRustBridge.nativeDeriveX25519Public(xSecret)
        } finally {
            Arrays.fill(xSecret, 0.toByte())
        }

        return mapOf(
            "device_id" to deviceId,
            "ed25519_pub_b64" to Base64.encodeToString(edPub, Base64.NO_WRAP),
            "x25519_pub_b64" to Base64.encodeToString(xPub, Base64.NO_WRAP),
            "approval_pub_p256_b64" to Base64.encodeToString(sec1P256, Base64.NO_WRAP),
            "hardware_backed" to strongBoxBacked,
            "key_storage_backend" to if (strongBoxBacked) "android_strongbox" else "android_tee",
        )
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

    private fun ensureApprovalP256KeyPair(): Boolean {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val prefs = reactContext.getSharedPreferences(META_PREFS, Context.MODE_PRIVATE)
        if (ks.containsAlias(APPROVAL_P256_ALIAS)) {
            return prefs.getBoolean(KEY_STRONGBOX_BACKED, false)
        }

        val kpg = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE)
        val strongBoxResult = try {
            kpg.initialize(buildP256Spec(useStrongBox = true))
            kpg.generateKeyPair()
            true
        } catch (_: StrongBoxUnavailableException) {
            kpg.initialize(buildP256Spec(useStrongBox = false))
            kpg.generateKeyPair()
            false
        }
        prefs.edit().putBoolean(KEY_STRONGBOX_BACKED, strongBoxResult).apply()
        return strongBoxResult
    }

    private fun buildP256Spec(useStrongBox: Boolean): KeyGenParameterSpec {
        val builder = KeyGenParameterSpec.Builder(
            APPROVAL_P256_ALIAS,
            KeyProperties.PURPOSE_SIGN,
        )
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .setUserAuthenticationRequired(true)
            .setInvalidatedByBiometricEnrollment(true)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            builder.setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
        }
        if (useStrongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            builder.setIsStrongBoxBacked(true)
        }
        return builder.build()
    }

    private fun prepareP256Signature(): Signature {
        ensureApprovalP256KeyPair()
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val privateKey = ks.getKey(APPROVAL_P256_ALIAS, null) as PrivateKey
        return Signature.getInstance("SHA256withECDSA").apply {
            initSign(privateKey)
        }
    }

    private fun ensureDeviceId(): String {
        val prefs = reactContext.getSharedPreferences(META_PREFS, Context.MODE_PRIVATE)
        prefs.getString(KEY_DEVICE_ID, null)?.takeIf { it.isNotEmpty() }?.let { return it }
        val generated = "android-${UUID.randomUUID()}"
        prefs.edit().putString(KEY_DEVICE_ID, generated).apply()
        return generated
    }

    private fun jsonObjectToMap(obj: JSONObject): Map<String, Any?> {
        val out = mutableMapOf<String, Any?>()
        val keys = obj.keys()
        while (keys.hasNext()) {
            val k = keys.next()
            val v = obj.opt(k)
            out[k] = when (v) {
                JSONObject.NULL -> null
                is JSONObject -> jsonObjectToMap(v)
                else -> v
            }
        }
        return out
    }

    private fun loadPairedHostRecord(): JSONObject? {
        val raw = WaylodeRustBridge.loadWrappedBlob(reactContext, PAIRED_HOST_KEY) ?: return null
        return JSONObject(String(raw, Charsets.UTF_8))
    }

    private fun loadPairedHostSummary(): Map<String, Any?>? {
        val record = loadPairedHostRecord() ?: return null
        return mapOf(
            "host_id" to record.optString("host_id"),
            "host_label" to record.optString("host_label"),
            "relay_url" to record.optString("relay_url"),
            "safety_code" to record.optString("safety_code"),
            "cert_handle" to record.optString("cert_handle"),
            "cert_version" to record.optInt("cert_version", 2),
            "paired_at_ms" to record.optLong("paired_at_ms", 0L),
            "cert_expires_at_sec" to record.optLong("cert_expires_at_sec", 0L),
            "storage_backend" to "android_keystore",
        )
    }

    private fun resolveRemoteCertJson(certHandle: String): String {
        val record = loadPairedHostRecord()
            ?: throw IllegalStateException("No paired host stored in Android Keystore")
        if (record.optString("cert_handle") != certHandle) {
            throw IllegalArgumentException("Paired host cert_handle mismatch: $certHandle")
        }
        val cert = record.optString("remote_cert_json")
        require(cert.isNotEmpty()) { "Stored paired host record missing remote_cert_json" }
        return cert
    }

    private fun relayHttpBaseUrl(wsUrl: String): String {
        var base = wsUrl.trim()
        require(base.lowercase().startsWith("wss://")) { "Enrollment requires a wss:// relay URL" }
        base = "https://" + base.substring(6)
        val idx = base.lowercase().indexOf("/v1/tunnel/ws")
        if (idx >= 0) {
            base = base.substring(0, idx)
        }
        return base.trimEnd('/')
    }

    private fun performHttp(
        method: String,
        urlString: String,
        headers: Map<String, String>,
        body: String?,
    ): Pair<Int, String> {
        val conn = (URL(urlString).openConnection() as HttpURLConnection).apply {
            requestMethod = method
            connectTimeout = 20_000
            readTimeout = 20_000
            setRequestProperty("Content-Type", "application/json")
            headers.forEach { (k, v) -> setRequestProperty(k, v) }
            if (body != null) {
                doOutput = true
            }
        }
        try {
            if (body != null) {
                conn.outputStream.use { it.write(body.toByteArray(Charsets.UTF_8)) }
            }
            val status = conn.responseCode
            val stream = if (status in 200..299) conn.inputStream else conn.errorStream
            val text = stream?.bufferedReader(Charsets.UTF_8)?.use { it.readText() } ?: ""
            return status to text
        } finally {
            conn.disconnect()
        }
    }

    private fun executeSignedRustRequest(baseHttp: String, reqJson: String): Pair<Int, String> {
        val obj = JSONObject(reqJson)
        val method = obj.getString("method")
        val uri = obj.getString("request_uri")
        val hdrObj = obj.getJSONObject("headers")
        val headers = mutableMapOf<String, String>()
        val keys = hdrObj.keys()
        while (keys.hasNext()) {
            val k = keys.next()
            headers[k] = hdrObj.getString(k)
        }
        val body = if (obj.has("body_json") && !obj.isNull("body_json")) obj.getString("body_json") else null
        return performHttp(method, baseHttp + uri, headers, body)
    }

    private fun runNativeEnrollment(request: Map<String, Any?>): Map<String, Any?> {
        val rawQr = request["raw_qr_payload"] as? String
        require(!rawQr.isNullOrBlank()) { "completeEnrollment requires raw_qr_payload" }

        val nowMs = System.currentTimeMillis()
        val verifiedQrJson = WaylodeRustBridge.nativeVerifyPairingQr(rawQr, nowMs)
        val qrObj = JSONObject(verifiedQrJson)
        val relayUrl = qrObj.getString("relay_url")
        val pairingToken = qrObj.getString("pairing_token")
        val baseHttp = relayHttpBaseUrl(relayUrl)

        val keys = ensureOrCreateDeviceKeys()
        val edPubB64 = keys["ed25519_pub_b64"] as String
        val xPubB64 = keys["x25519_pub_b64"] as String
        val p256PubB64 = keys["approval_pub_p256_b64"] as? String
        val deviceName = (request["device_name"] as? String)?.trim()?.takeIf { it.isNotEmpty() }
            ?: "${Build.MANUFACTURER} ${Build.MODEL}".trim()

        // Step 1: POST /v1/devices
        val regBody = WaylodeRustBridge.nativeBuildEnrollmentRegisterBody(deviceName, edPubB64)
        val regHeaders = mutableMapOf<String, String>()
        val token = request["session_token"] as? String
        if (!token.isNullOrBlank()) {
            regHeaders["Authorization"] = "Bearer $token"
        }
        val (regStatus, regText) = performHttp("POST", "$baseHttp/v1/devices", regHeaders, regBody)
        require(regStatus == 200 || regStatus == 201) { "POST /v1/devices failed with HTTP $regStatus" }

        var deviceId = ensureDeviceId()
        runCatching { JSONObject(regText).optString("device_id") }
            .getOrNull()
            ?.takeIf { it.isNotEmpty() }
            ?.let { assigned ->
                deviceId = assigned
                reactContext.getSharedPreferences(META_PREFS, Context.MODE_PRIVATE)
                    .edit()
                    .putString(KEY_DEVICE_ID, assigned)
                    .apply()
            }

        val edSeed = WaylodeRustBridge.ensureWrappedIdentitySecret(reactContext, "ed25519_v1")
        try {
            // Step 2: PUT /v1/devices/me/enc-key
            val encReqJson = WaylodeRustBridge.nativeBuildEnrollmentEncKeyRequest(
                deviceId,
                edSeed,
                xPubB64,
                System.currentTimeMillis(),
            )
            val (encStatus, _) = executeSignedRustRequest(baseHttp, encReqJson)
            require(encStatus == 200 || encStatus == 204) {
                "PUT /v1/devices/me/enc-key failed with HTTP $encStatus"
            }

            // Step 3: POST /v1/enrolments
            val createReqJson = WaylodeRustBridge.nativeBuildEnrollmentCreateRequest(
                deviceId,
                edSeed,
                xPubB64,
                p256PubB64,
                pairingToken,
                System.currentTimeMillis(),
            )
            val (createStatus, _) = executeSignedRustRequest(baseHttp, createReqJson)
            require(createStatus == 200 || createStatus == 201) {
                "POST /v1/enrolments failed with HTTP $createStatus"
            }

            // Step 4: GET /v1/enrolments/self
            val pollReqJson = WaylodeRustBridge.nativeBuildEnrollmentPollRequest(
                deviceId,
                edSeed,
                System.currentTimeMillis(),
            )
            val (pollStatus, pollText) = executeSignedRustRequest(baseHttp, pollReqJson)
            require(pollStatus == 200) { "GET /v1/enrolments/self failed with HTTP $pollStatus" }

            val pinnedIdentity = WaylodeRustBridge.loadWrappedBlob(
                reactContext,
                "account_identity_pub_ed25519_v1",
            )
            val nowSec = System.currentTimeMillis() / 1000L
            val verifiedEnrolJson = WaylodeRustBridge.nativeVerifyEnrollmentResponse(
                pollText,
                verifiedQrJson,
                deviceId,
                edPubB64,
                xPubB64,
                p256PubB64,
                pinnedIdentity,
                null,
                0L,
                nowSec,
                System.currentTimeMillis(),
            )

            val recordObj = JSONObject(verifiedEnrolJson).getJSONObject("record")
            val idPubB64 = recordObj.optString("identity_pub_ed25519_b64")
            if (idPubB64.isNotEmpty()) {
                val idPubBytes = Base64.decode(idPubB64, Base64.NO_WRAP)
                if (idPubBytes.size == 32) {
                    WaylodeRustBridge.saveWrappedBlob(
                        reactContext,
                        "account_identity_pub_ed25519_v1",
                        idPubBytes,
                    )
                }
            }
            WaylodeRustBridge.saveWrappedBlob(
                reactContext,
                PAIRED_HOST_KEY,
                recordObj.toString().toByteArray(Charsets.UTF_8),
            )
            return loadPairedHostSummary() ?: emptyMap()
        } finally {
            Arrays.fill(edSeed, 0.toByte())
        }
    }
}
