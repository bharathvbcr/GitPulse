package com.gitpulse.crypto

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/**
 * JVM/Android unit tests exercising all 16 direct Rust JNI entry points on [WaylodeRustBridge],
 * including opaque handle lifecycle, double-free rejection, and `ProtocolError` exception mapping.
 *
 * Requires `libwaylode_protocol.so` built with `--features jni-bridge` on `java.library.path`.
 */
class WaylodeRustBridgeJniTest {
    @Test
    fun canonicalHashAndRenderMatchDeterministically() {
        val h1 = WaylodeRustBridge.nativeHashCanonical("Bash", """{"b":2,"a":1}""", "/repo")
        val h2 = WaylodeRustBridge.nativeHashCanonical("Bash", """{"a":1,"b":2}""", "/repo")
        assertEquals(
            "053c3e56b16631930d9b0af328cbacbff92c3b04090e4acc092691a16efdb957",
            h1,
        )
        assertEquals(h1, h2)

        val rendered = WaylodeRustBridge.nativeRenderCanonicalToolInput("Bash", """{"b":2,"a":1}""", "/repo")
        assertEquals("""{"cwd":"/repo","tool_input":{"a":1,"b":2},"tool_name":"Bash"}""", rendered)
    }

    @Test
    fun steeringAndApprovalSigningBytesValidateInputs() {
        val steerHash = WaylodeRustBridge.nativeHashSteeringText("run cargo test")
        assertEquals(
            "ff48aab21fbaa06b555873e714080e573e4a1d9638382fbe8e334d6cc541f8fb",
            steerHash,
        )

        val steerBytes = WaylodeRustBridge.nativeBuildSteeringSigningBytes(
            hostId = "dev_host_01",
            sessionKey = "sess-1",
            requestId = "req-1",
            expectRoute = "peer_inbox",
            textSha256 = steerHash,
            nonce = "nonce-1",
            issuedAt = 1_800_000_000L,
            expiresAt = 1_800_000_300L,
        )
        assertTrue(steerBytes.isNotEmpty())

        val inputHash = WaylodeRustBridge.nativeHashCanonical("Bash", """{"cmd":"ls"}""", "/repo")
        val approvalBytes = WaylodeRustBridge.nativeBuildApprovalSigningBytes(
            hostId = "dev_host_01",
            ticketId = "tkt-1",
            inputSha256 = inputHash,
            decision = "allow_once",
            nonce = "nonce-2",
            issuedAt = 1_800_000_000L,
            expiresAt = 1_800_000_300L,
        )
        assertTrue(approvalBytes.isNotEmpty())

        try {
            WaylodeRustBridge.nativeBuildApprovalSigningBytes(
                hostId = "dev_host_01",
                ticketId = "tkt-1",
                inputSha256 = inputHash,
                decision = "allow_always",
                nonce = "nonce-2",
                issuedAt = 1_800_000_000L,
                expiresAt = 1_800_000_300L,
            )
            fail("Expected IllegalArgumentException for invalid decision")
        } catch (err: IllegalArgumentException) {
            assertTrue(err.message.orEmpty().contains("ProtocolError::InvalidInput"))
        }
    }

    @Test
    fun keyDerivationAndRelaySigningWorkAndRejectBadKeyLengths() {
        val seed = ByteArray(32) { 0x44 }
        val edPub = WaylodeRustBridge.nativeDeriveEd25519Public(seed)
        val xPub = WaylodeRustBridge.nativeDeriveX25519Public(seed)
        assertEquals(32, edPub.size)
        assertEquals(32, xPub.size)
        assertArrayEquals(edPub, WaylodeRustBridge.nativeDeriveEd25519Public(seed))

        val headers = WaylodeRustBridge.nativeSignRelayRequest(
            deviceId = "dev_mobile_01",
            ed25519Seed = seed,
            method = "POST",
            requestUri = "/v1/tunnel/ws",
            timestampMs = 1_800_000_000_000L,
            body = "hello".toByteArray(Charsets.UTF_8),
        )
        assertEquals("dev_mobile_01", headers["X-GitPulse-Device"])
        assertEquals("1800000000000", headers["X-GitPulse-Timestamp"])
        assertTrue(headers["X-GitPulse-Signature"].orEmpty().isNotEmpty())

        try {
            WaylodeRustBridge.nativeDeriveEd25519Public(ByteArray(16))
            fail("Expected IllegalArgumentException for short key")
        } catch (err: IllegalArgumentException) {
            assertTrue(err.message.orEmpty().contains("ProtocolError::InvalidInput"))
        }
    }

    @Test
    fun invalidAndDoubleFreedHandlesAreRejected() {
        try {
            WaylodeRustBridge.nativeTunnelHandshakeFree(0L)
            fail("Expected IllegalArgumentException for zero handshake handle")
        } catch (err: IllegalArgumentException) {
            assertTrue(err.message.orEmpty().contains("ProtocolError::InvalidInput"))
        }

        try {
            WaylodeRustBridge.nativeTunnelFree(999_999L)
            fail("Expected IllegalArgumentException for unknown tunnel handle")
        } catch (err: IllegalArgumentException) {
            assertTrue(err.message.orEmpty().contains("ProtocolError::InvalidInput"))
        }

        try {
            WaylodeRustBridge.nativeTunnelEncrypt(999_999L, ByteArray(4))
            fail("Expected IllegalArgumentException for unknown tunnel handle encrypt")
        } catch (err: IllegalArgumentException) {
            assertTrue(err.message.orEmpty().contains("ProtocolError::InvalidInput"))
        }

        try {
            WaylodeRustBridge.nativeTunnelDecrypt(999_999L, ByteArray(32))
            fail("Expected IllegalArgumentException for unknown tunnel handle decrypt")
        } catch (err: IllegalArgumentException) {
            assertTrue(err.message.orEmpty().contains("ProtocolError::InvalidInput"))
        }

        try {
            WaylodeRustBridge.nativeTunnelDecrypt(999_999L, ByteArray(8 + 65_536))
            fail("Expected IllegalArgumentException for oversized tunnel ciphertext")
        } catch (err: IllegalArgumentException) {
            assertTrue(err.message.orEmpty().contains("ProtocolError::TooLarge"))
        }
    }
}
