package server

import (
	"bytes"
	"crypto/ecdsa"
	"crypto/ed25519"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"math/big"
	"net"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/protocol"
	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/store"
)

func TestHealthzAndMTLSWithCustomCA(t *testing.T) {
	// Generate internal CA, server cert, and client cert.
	caKey, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	caTmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: "Waylode Enterprise Test CA"},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(24 * time.Hour),
		IsCA:                  true,
		BasicConstraintsValid: true,
		KeyUsage:              x509.KeyUsageCertSign | x509.KeyUsageCRLSign,
	}
	caDER, err := x509.CreateCertificate(rand.Reader, caTmpl, caTmpl, &caKey.PublicKey, caKey)
	if err != nil {
		t.Fatal(err)
	}
	caCert, err := x509.ParseCertificate(caDER)
	if err != nil {
		t.Fatal(err)
	}

	srvKey, _ := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	srvTmpl := &x509.Certificate{
		SerialNumber: big.NewInt(2),
		Subject:      pkix.Name{CommonName: "127.0.0.1"},
		IPAddresses:  []net.IP{net.ParseIP("127.0.0.1")},
		DNSNames:     []string{"localhost"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	srvDER, err := x509.CreateCertificate(rand.Reader, srvTmpl, caCert, &srvKey.PublicKey, caKey)
	if err != nil {
		t.Fatal(err)
	}

	cliKey, _ := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	cliTmpl := &x509.Certificate{
		SerialNumber: big.NewInt(3),
		Subject:      pkix.Name{CommonName: "wayloded-host-01"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth},
	}
	cliDER, err := x509.CreateCertificate(rand.Reader, cliTmpl, caCert, &cliKey.PublicKey, caKey)
	if err != nil {
		t.Fatal(err)
	}

	caPool := x509.NewCertPool()
	caPool.AddCert(caCert)

	srvTLSCert := tls.Certificate{Certificate: [][]byte{srvDER}, PrivateKey: srvKey}
	cliTLSCert := tls.Certificate{Certificate: [][]byte{cliDER}, PrivateKey: cliKey}

	st, err := store.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	srv := New(st, Config{PaywallMode: "byoc"})

	ts := httptest.NewUnstartedServer(srv.Handler())
	ts.TLS = &tls.Config{
		MinVersion:   tls.VersionTLS12,
		Certificates: []tls.Certificate{srvTLSCert},
		ClientCAs:    caPool,
		ClientAuth:   tls.RequireAndVerifyClientCert,
	}
	ts.StartTLS()
	defer ts.Close()

	// 1. Client with custom CA + mTLS client cert succeeds.
	mtlsClient := &http.Client{
		Transport: &http.Transport{
			TLSClientConfig: &tls.Config{
				RootCAs:      caPool,
				Certificates: []tls.Certificate{cliTLSCert},
			},
		},
	}
	resp, err := mtlsClient.Get(ts.URL + "/healthz")
	if err != nil {
		t.Fatalf("mTLS request failed: %v", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("expected 200, got %d", resp.StatusCode)
	}
	var health map[string]any
	if err := json.NewDecoder(resp.Body).Decode(&health); err != nil {
		t.Fatal(err)
	}
	if health["ok"] != true || health["mode"] != "byoc" {
		t.Fatalf("unexpected health response: %v", health)
	}

	// 2. Client without mTLS client cert is rejected at TLS handshake.
	noCertClient := &http.Client{
		Transport: &http.Transport{
			TLSClientConfig: &tls.Config{
				RootCAs: caPool,
			},
		},
	}
	if _, err := noCertClient.Get(ts.URL + "/healthz"); err == nil {
		t.Fatal("expected TLS failure when client certificate is omitted")
	}

	// Verify PEM encoding helper works (unused import guard).
	_ = pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: caDER})
}

func TestDeviceAuthAndRevocationRollbackRejected(t *testing.T) {
	st, err := store.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	srv := New(st, Config{PaywallMode: "byoc"})
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	_, _ = st.UpsertSession(1, "alice")
	idPub, idPriv, _ := ed25519.GenerateKey(rand.Reader)
	devPub, devPriv, _ := ed25519.GenerateKey(rand.Reader)
	dev, err := st.RegisterDevice("alice", "linux-host", "desktop", base64.StdEncoding.EncodeToString(devPub))
	if err != nil {
		t.Fatal(err)
	}

	now := time.Now().Unix()
	xPub := make([]byte, 32)
	xPub[0] = 7
	cert := &protocol.DeviceCertificate{
		Version:       protocol.DeviceCertVersion,
		DeviceID:      dev.DeviceID,
		Kind:          "desktop",
		Name:          "linux-host",
		Ed25519PubB64: base64.StdEncoding.EncodeToString(devPub),
		X25519PubB64:  base64.StdEncoding.EncodeToString(xPub),
		CreatedAt:     now - 10,
		ExpiresAt:     now + 3600,
	}
	certPreimage, err := protocol.CertSignedBytes(cert)
	if err != nil {
		t.Fatal(err)
	}
	cert.IdentitySigB64 = base64.StdEncoding.EncodeToString(ed25519.Sign(idPriv, certPreimage))
	certJSON, _ := json.Marshal(cert)

	signDo := func(method, path string, body []byte, tsMS int64) *http.Response {
		msg, err := protocol.RelaySigningMessage(method, path, tsMS, body)
		if err != nil {
			t.Fatal(err)
		}
		sig := ed25519.Sign(devPriv, msg)
		req, _ := http.NewRequest(method, ts.URL+path, bytes.NewReader(body))
		req.Header.Set(protocol.DeviceHeader, dev.DeviceID)
		req.Header.Set(protocol.TimestampHeader, string(json.Number(time.UnixMilli(tsMS).Format(""))))
		req.Header.Set(protocol.TimestampHeader, formatInt64(tsMS))
		req.Header.Set(protocol.SignatureHeader, base64.StdEncoding.EncodeToString(sig))
		req.Header.Set("Content-Type", "application/json")
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		return resp
	}

	tsMS := time.Now().UnixMilli()
	idBody, _ := json.Marshal(map[string]string{
		"identity_public_key": base64.StdEncoding.EncodeToString(idPub),
		"certificate":         base64.StdEncoding.EncodeToString(certJSON),
	})
	resp := signDo(http.MethodPut, "/v1/identity", idBody, tsMS)
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("PUT /v1/identity expected 200, got %d", resp.StatusCode)
	}
	resp.Body.Close()

	// Replay of identical timestamp + signature must be rejected.
	replayResp := signDo(http.MethodPut, "/v1/identity", idBody, tsMS)
	if replayResp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("expected 401 on replay, got %d", replayResp.StatusCode)
	}
	replayResp.Body.Close()

	// Upload SignedRevocationList v2, then try rollback to v1 -> rejected.
	makeRev := func(ver uint64) []byte {
		rl := &protocol.SignedRevocationList{
			Version:          ver,
			IssuedAt:         now - 5,
			ExpiresAt:        now + 3600,
			RevokedDeviceIDs: []string{},
		}
		pre, err := protocol.RevocationSigningBytes(rl)
		if err != nil {
			t.Fatal(err)
		}
		rl.IdentitySigB64 = base64.StdEncoding.EncodeToString(ed25519.Sign(idPriv, pre))
		b, _ := json.Marshal(rl)
		return b
	}

	r2 := signDo(http.MethodPut, "/v1/identity/revocations", makeRev(2), tsMS+1)
	if r2.StatusCode != http.StatusOK {
		t.Fatalf("PUT revocations v2 expected 200, got %d", r2.StatusCode)
	}
	r2.Body.Close()

	r1 := signDo(http.MethodPut, "/v1/identity/revocations", makeRev(1), tsMS+2)
	if r1.StatusCode != http.StatusBadRequest {
		t.Fatalf("expected 400 on revocation rollback, got %d", r1.StatusCode)
	}
	r1.Body.Close()
}

func formatInt64(v int64) string {
	b, _ := json.Marshal(v)
	return string(b)
}
