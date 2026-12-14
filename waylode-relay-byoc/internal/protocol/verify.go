// Package protocol implements wire-compatible cryptographic verification for
// waylode-protocol (Ed25519 request signing, DeviceCertificate v2,
// SignedRevocationList, and GPTF v1 OuterFrame validation).
//
// Security invariant: the relay NEVER decrypts Noise IK ciphertexts or inspects
// inner control-plane payloads or repository source code.
package protocol

import (
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"math"
	"strings"
)

const (
	DeviceHeader    = "X-GitPulse-Device"
	TimestampHeader = "X-GitPulse-Timestamp"
	SignatureHeader = "X-GitPulse-Signature"

	GPTFVersion          = 1
	DeviceCertVersion    = 2
	MaxCertTTLSecs       = 30 * 24 * 60 * 60
	ClockSkewSecs        = 300
	MaxControlFrameBytes = 64 * 1024
	MaxPtyFrameBytes     = 16 * 1024

	WSCloseRevokedOrDowngraded uint16 = 4003
)

var (
	domainDeviceCertV2   = []byte("gitpulse-protocol/v2/device-cert\x00")
	domainRevocationList = []byte("gitpulse-protocol/v1/revocation-list\x00")
)

// OuterFrame is the zero-knowledge GPTF v1 routing envelope visible to the relay.
type OuterFrame struct {
	V             uint8    `json:"v"`
	FrameID       string   `json:"frame_id"`
	StreamID      string   `json:"stream_id"`
	Seq           uint64   `json:"seq"`
	FromDevice    string   `json:"from_device"`
	ToDevices     []string `json:"to_devices"`
	TTLSec        uint32   `json:"ttl_sec"`
	Class         string   `json:"class"`
	CiphertextB64 string   `json:"ciphertext_b64"`
}

// DeviceCertificate is an Account IdentityKey-signed DeviceCertificate v2.
type DeviceCertificate struct {
	Version            uint8   `json:"version"`
	DeviceID           string  `json:"device_id"`
	Kind               string  `json:"kind"`
	Name               string  `json:"name"`
	Ed25519PubB64      string  `json:"ed25519_pub_b64"`
	X25519PubB64       string  `json:"x25519_pub_b64"`
	ApprovalPubP256B64 *string `json:"approval_pub_p256_b64,omitempty"`
	CreatedAt          int64   `json:"created_at"`
	ExpiresAt          int64   `json:"expires_at"`
	IdentitySigB64     string  `json:"identity_sig_b64"`
}

// SignedRevocationList is a monotonic Account IdentityKey-signed revocation list.
type SignedRevocationList struct {
	Version          uint64   `json:"version"`
	IssuedAt         int64    `json:"issued_at"`
	ExpiresAt        int64    `json:"expires_at"`
	RevokedDeviceIDs []string `json:"revoked_device_ids"`
	IdentitySigB64   string   `json:"identity_sig_b64"`
}

// RelaySigningMessage computes the exact canonical byte payload signed by
// waylode-protocol: METHOD\nRequestURI\nts\nhex(sha256(body)).
func RelaySigningMessage(method, requestURI string, timestampMS int64, body []byte) ([]byte, error) {
	if method == "" {
		return nil, errors.New("empty HTTP method")
	}
	for i := 0; i < len(method); i++ {
		if method[i] < 'A' || method[i] > 'Z' {
			return nil, errors.New("HTTP method must be ASCII uppercase")
		}
	}
	if !strings.HasPrefix(requestURI, "/") {
		return nil, errors.New("request URI must start with '/'")
	}
	for i := 0; i < len(requestURI); i++ {
		if requestURI[i] <= ' ' || requestURI[i] == 0x7f {
			return nil, errors.New("request URI contains invalid characters")
		}
	}
	if timestampMS < 0 {
		return nil, errors.New("negative timestamp")
	}
	sum := sha256.Sum256(body)
	msg := fmt.Sprintf("%s\n%s\n%d\n%s", method, requestURI, timestampMS, hex.EncodeToString(sum[:]))
	return []byte(msg), nil
}

// VerifyRelayRequest verifies an Ed25519 relay HTTP or WebSocket upgrade signature.
func VerifyRelayRequest(pubKey ed25519.PublicKey, method, requestURI string, timestampMS int64, body []byte, sigB64 string) error {
	if len(pubKey) != ed25519.PublicKeySize {
		return errors.New("invalid Ed25519 public key length")
	}
	sig, err := base64.StdEncoding.DecodeString(sigB64)
	if err != nil || len(sig) != ed25519.SignatureSize {
		return errors.New("malformed Ed25519 signature")
	}
	msg, err := RelaySigningMessage(method, requestURI, timestampMS, body)
	if err != nil {
		return err
	}
	if !ed25519.Verify(pubKey, msg, sig) {
		return errors.New("bad Ed25519 request signature")
	}
	return nil
}

func appendU16Bytes(out []byte, b []byte) []byte {
	n := len(b)
	if n > math.MaxUint16 {
		n = math.MaxUint16
	}
	out = binary.BigEndian.AppendUint16(out, uint16(n))
	return append(out, b[:n]...)
}

func validateNonEmptyID(id, label string, maxLen int) error {
	if len(id) == 0 || len(id) > maxLen {
		return fmt.Errorf("%s length must be 1..=%d", label, maxLen)
	}
	for i := 0; i < len(id); i++ {
		c := id[i]
		if c <= ' ' || c == 0x7f {
			return fmt.Errorf("%s contains control or whitespace characters", label)
		}
	}
	return nil
}

// CertSignedBytes computes the exact domain-separated signing preimage for
// DeviceCertificate v2, matching waylode-protocol/src/crypto.rs:cert_signed_bytes.
func CertSignedBytes(cert *DeviceCertificate) ([]byte, error) {
	edPub, err := base64.StdEncoding.DecodeString(cert.Ed25519PubB64)
	if err != nil || len(edPub) != 32 {
		return nil, errors.New("invalid ed25519_pub_b64")
	}
	xPub, err := base64.StdEncoding.DecodeString(cert.X25519PubB64)
	if err != nil || len(xPub) != 32 {
		return nil, errors.New("invalid x25519_pub_b64")
	}
	var p256Pub []byte
	if cert.ApprovalPubP256B64 != nil {
		p256Pub, err = base64.StdEncoding.DecodeString(*cert.ApprovalPubP256B64)
		if err != nil || (len(p256Pub) != 33 && len(p256Pub) != 65) {
			return nil, errors.New("invalid approval_pub_p256_b64")
		}
	}

	var kindByte byte
	switch cert.Kind {
	case "desktop":
		kindByte = 1
	case "mobile":
		kindByte = 2
	default:
		return nil, fmt.Errorf("unsupported device kind %q", cert.Kind)
	}

	out := make([]byte, 0, 256)
	out = append(out, domainDeviceCertV2...)
	out = append(out, cert.Version)
	out = appendU16Bytes(out, []byte(cert.DeviceID))
	out = append(out, kindByte)
	out = appendU16Bytes(out, []byte(cert.Name))
	out = append(out, edPub...)
	out = append(out, xPub...)
	if p256Pub != nil {
		out = append(out, 1)
		out = appendU16Bytes(out, p256Pub)
	} else {
		out = append(out, 0)
	}
	out = binary.BigEndian.AppendUint64(out, uint64(cert.CreatedAt))
	out = binary.BigEndian.AppendUint64(out, uint64(cert.ExpiresAt))
	return out, nil
}

// VerifyDeviceCertificate verifies a DeviceCertificate v2 signature, TTL, and
// validity window against the Account IdentityKey Ed25519 public key.
func VerifyDeviceCertificate(cert *DeviceCertificate, identityPub ed25519.PublicKey, nowSec int64) error {
	if cert.Version != DeviceCertVersion {
		return fmt.Errorf("unsupported DeviceCertificate version %d", cert.Version)
	}
	if err := validateNonEmptyID(cert.DeviceID, "device_id", 64); err != nil {
		return err
	}
	if len(identityPub) != ed25519.PublicKeySize {
		return errors.New("invalid identity Ed25519 public key")
	}
	sig, err := base64.StdEncoding.DecodeString(cert.IdentitySigB64)
	if err != nil || len(sig) != ed25519.SignatureSize {
		return errors.New("malformed identity_sig_b64")
	}
	msg, err := CertSignedBytes(cert)
	if err != nil {
		return err
	}
	if !ed25519.Verify(identityPub, msg, sig) {
		return errors.New("bad device certificate signature")
	}
	if cert.ExpiresAt <= cert.CreatedAt || (cert.ExpiresAt-cert.CreatedAt) > MaxCertTTLSecs {
		return errors.New("device certificate TTL exceeded")
	}
	if nowSec >= cert.ExpiresAt {
		return errors.New("device certificate expired")
	}
	if cert.CreatedAt > nowSec+ClockSkewSecs {
		return errors.New("device certificate not yet valid")
	}
	return nil
}

// RevocationSigningBytes computes the exact domain-separated signing preimage
// for SignedRevocationList, matching waylode-protocol/src/crypto.rs.
func RevocationSigningBytes(list *SignedRevocationList) ([]byte, error) {
	out := make([]byte, 0, 128+len(list.RevokedDeviceIDs)*32)
	out = append(out, domainRevocationList...)
	out = binary.BigEndian.AppendUint64(out, list.Version)
	out = binary.BigEndian.AppendUint64(out, uint64(list.IssuedAt))
	out = binary.BigEndian.AppendUint64(out, uint64(list.ExpiresAt))
	out = binary.BigEndian.AppendUint32(out, uint32(len(list.RevokedDeviceIDs)))
	for _, id := range list.RevokedDeviceIDs {
		if err := validateNonEmptyID(id, "revoked_device_id", 64); err != nil {
			return nil, err
		}
		out = appendU16Bytes(out, []byte(id))
	}
	return out, nil
}

// VerifyRevocationList verifies a SignedRevocationList signature, monotonic
// version anti-rollback, and expiry against the Account IdentityKey.
func VerifyRevocationList(list *SignedRevocationList, identityPub ed25519.PublicKey, minVersion uint64, nowSec int64) error {
	if len(identityPub) != ed25519.PublicKeySize {
		return errors.New("invalid identity Ed25519 public key")
	}
	sig, err := base64.StdEncoding.DecodeString(list.IdentitySigB64)
	if err != nil || len(sig) != ed25519.SignatureSize {
		return errors.New("malformed revocation list signature")
	}
	msg, err := RevocationSigningBytes(list)
	if err != nil {
		return err
	}
	if !ed25519.Verify(identityPub, msg, sig) {
		return errors.New("bad revocation list signature")
	}
	if list.Version < minVersion {
		return fmt.Errorf("revocation list rollback: got %d < min %d", list.Version, minVersion)
	}
	if list.ExpiresAt <= list.IssuedAt {
		return errors.New("revocation list expires_at must be > issued_at")
	}
	if nowSec >= list.ExpiresAt {
		return errors.New("revocation list expired")
	}
	if list.IssuedAt > nowSec+ClockSkewSecs {
		return errors.New("revocation list issued_at too far in future")
	}
	return nil
}

// ValidateOuterFrame enforces GPTF v1 framing invariants and ciphertext size
// bounds without decrypting or inspecting the Noise IK payload.
func ValidateOuterFrame(frame *OuterFrame, authenticatedDeviceID string) error {
	if frame.V != GPTFVersion {
		return fmt.Errorf("unsupported GPTF version %d", frame.V)
	}
	if frame.FromDevice != authenticatedDeviceID {
		return errors.New("from_device mismatch with authenticated device")
	}
	if frame.FrameID == "" || frame.StreamID == "" {
		return errors.New("missing frame_id or stream_id")
	}
	raw, err := base64.StdEncoding.DecodeString(frame.CiphertextB64)
	if err != nil || len(raw) == 0 {
		return errors.New("invalid or empty ciphertext_b64")
	}
	switch frame.Class {
	case "control", "approval":
		if len(raw) > MaxControlFrameBytes {
			return errors.New("control/approval frame exceeds 64 KiB limit")
		}
	case "pty":
		if len(raw) > MaxPtyFrameBytes {
			return errors.New("pty frame exceeds 16 KiB limit")
		}
	default:
		return fmt.Errorf("unknown frame class %q", frame.Class)
	}
	return nil
}
