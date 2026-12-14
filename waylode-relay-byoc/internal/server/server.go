// Package server implements the open-source, zero-knowledge BYOC relay HTTP and
// WebSocket server.
//
// Deliberately excluded (hosted SaaS only):
// - No Stripe or payment webhooks
// - No SaaS multi-tenant billing or subscription enforcement
// - No R2 cache billing
package server

import (
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/protocol"
	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/store"
	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/ws"
)

const (
	maxHTTPBodyBytes = 256 * 1024
	replayWindowMS   = 300_000 // 5 minutes
)

type Config struct {
	GitHubAPIBase string
	// PaywallMode is "byoc" (default: all authenticated org devices allowed)
	// or "enforced" (local tier gate for E2E contract verification).
	PaywallMode string
	Logger      *slog.Logger
}

type Server struct {
	cfg   Config
	store *store.Store

	replayMu sync.Mutex
	replays  map[string]int64 // key -> timestamp_ms

	hubMu sync.RWMutex
	conns map[string]*ws.Conn // device_id -> active WS conn
}

func New(st *store.Store, cfg Config) *Server {
	if cfg.GitHubAPIBase == "" {
		cfg.GitHubAPIBase = "https://api.github.com"
	}
	if cfg.PaywallMode == "" {
		cfg.PaywallMode = "byoc"
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	return &Server{
		cfg:     cfg,
		store:   st,
		replays: make(map[string]int64),
		conns:   make(map[string]*ws.Conn),
	}
}

func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("/healthz", s.handleHealthz)
	mux.HandleFunc("/v1/auth/github", s.handleAuthGitHub)
	mux.HandleFunc("/v1/entitlements", s.handleEntitlements)
	mux.HandleFunc("/v1/devices", s.handleDevices)
	mux.HandleFunc("/v1/devices/me/enc-key", s.handleDeviceEncKey)
	mux.HandleFunc("/v1/devices/", s.handleDeviceByID)
	mux.HandleFunc("/v1/identity", s.handleIdentity)
	mux.HandleFunc("/v1/identity/revocations", s.handleRevocations)
	mux.HandleFunc("/v1/enrolments", s.handleEnrolments)
	mux.HandleFunc("/v1/enrolments/self", s.handleEnrolmentSelf)
	mux.HandleFunc("/v1/enrolments/", s.handleEnrolmentAction)
	mux.HandleFunc("/v1/tunnel/ws", s.handleTunnelWS)
	return mux
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(v)
}

func writeError(w http.ResponseWriter, status int, code, msg string) {
	writeJSON(w, status, map[string]string{
		"error":   code,
		"message": msg,
	})
}

func (s *Server) entitlementsForLogin(login string) map[string]any {
	tier := s.store.ReadTierGrant(login)
	if tier == "" {
		if s.cfg.PaywallMode == "enforced" {
			tier = "free"
		} else {
			tier = "enterprise"
		}
	}
	features := []string{"share_inbox"}
	switch tier {
	case "pro":
		features = append(features, "remote_control", "device_sync")
	case "team":
		features = append(features, "remote_control", "device_sync", "space_radar")
	case "enterprise":
		features = append(features, "remote_control", "device_sync", "space_radar", "byoc_relay", "org_policy_bundles")
	}
	return map[string]any{
		"tier":         tier,
		"paywall_mode": s.cfg.PaywallMode,
		"features":     features,
	}
}

func (s *Server) hasFeature(login, feature string) bool {
	ent := s.entitlementsForLogin(login)
	feats, _ := ent["features"].([]string)
	for _, f := range feats {
		if f == feature {
			return true
		}
	}
	return false
}

func (s *Server) handleHealthz(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "GET required")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"ok":      true,
		"mode":    "byoc",
		"version": "1",
	})
}

func (s *Server) handleAuthGitHub(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "POST required")
		return
	}
	var req struct {
		GitHubToken string `json:"github_token"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, maxHTTPBodyBytes)).Decode(&req); err != nil || strings.TrimSpace(req.GitHubToken) == "" {
		writeError(w, http.StatusBadRequest, "invalid_request", "github_token required")
		return
	}

	userReq, err := http.NewRequestWithContext(r.Context(), http.MethodGet, strings.TrimRight(s.cfg.GitHubAPIBase, "/")+"/user", nil)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "upstream_error", err.Error())
		return
	}
	userReq.Header.Set("Authorization", "Bearer "+req.GitHubToken)
	userReq.Header.Set("Accept", "application/vnd.github+json")
	client := &http.Client{Timeout: 10 * time.Second}
	resp, err := client.Do(userReq)
	if err != nil {
		writeError(w, http.StatusBadGateway, "github_unreachable", err.Error())
		return
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		writeError(w, http.StatusUnauthorized, "unauthorized", "invalid github token")
		return
	}
	var ghUser struct {
		ID    int64  `json:"id"`
		Login string `json:"login"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 64*1024)).Decode(&ghUser); err != nil || ghUser.Login == "" {
		writeError(w, http.StatusBadGateway, "invalid_github_response", "missing user login")
		return
	}

	sessionToken, err := s.store.UpsertSession(ghUser.ID, ghUser.Login)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "store_error", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"session_token": sessionToken,
		"user": map[string]any{
			"id":    ghUser.ID,
			"login": ghUser.Login,
		},
		"entitlements": s.entitlementsForLogin(ghUser.Login),
	})
}

func (s *Server) authenticateBearer(r *http.Request) (string, bool) {
	auth := strings.TrimSpace(r.Header.Get("Authorization"))
	if !strings.HasPrefix(auth, "Bearer ") {
		return "", false
	}
	token := strings.TrimSpace(strings.TrimPrefix(auth, "Bearer "))
	if token == "" {
		return "", false
	}
	return s.store.LookupSession(token)
}

func (s *Server) authenticateDevice(r *http.Request, body []byte) (*store.Device, int, string, string) {
	deviceID := strings.TrimSpace(r.Header.Get(protocol.DeviceHeader))
	tsStr := strings.TrimSpace(r.Header.Get(protocol.TimestampHeader))
	sigB64 := strings.TrimSpace(r.Header.Get(protocol.SignatureHeader))
	if deviceID == "" || tsStr == "" || sigB64 == "" {
		return nil, http.StatusUnauthorized, "missing_device_auth", "missing X-GitPulse-* auth headers"
	}
	tsMS, err := strconv.ParseInt(tsStr, 10, 64)
	if err != nil {
		return nil, http.StatusUnauthorized, "invalid_timestamp", "invalid X-GitPulse-Timestamp"
	}
	nowMS := time.Now().UnixMilli()
	diff := nowMS - tsMS
	if diff < 0 {
		diff = -diff
	}
	if diff > replayWindowMS {
		return nil, http.StatusUnauthorized, "timestamp_skew", "timestamp outside allowed window"
	}

	dev, ok := s.store.GetDevice(deviceID)
	if !ok {
		return nil, http.StatusUnauthorized, "unknown_device", "device not registered"
	}
	if dev.Revoked {
		return nil, http.StatusForbidden, "device_revoked", "device has been revoked"
	}
	pubRaw, err := base64.StdEncoding.DecodeString(dev.Ed25519PubB64)
	if err != nil || len(pubRaw) != ed25519.PublicKeySize {
		return nil, http.StatusUnauthorized, "invalid_device_key", "corrupt device public key"
	}
	if err := protocol.VerifyRelayRequest(ed25519.PublicKey(pubRaw), r.Method, r.URL.RequestURI(), tsMS, body, sigB64); err != nil {
		return nil, http.StatusUnauthorized, "bad_signature", err.Error()
	}

	replayKey := deviceID + ":" + tsStr + ":" + sigB64
	s.replayMu.Lock()
	if _, seen := s.replays[replayKey]; seen {
		s.replayMu.Unlock()
		return nil, http.StatusUnauthorized, "replay_detected", "request signature replayed"
	}
	s.replays[replayKey] = tsMS
	// Prune stale replay entries opportunistically.
	if len(s.replays) > 4096 {
		cutoff := nowMS - replayWindowMS
		for k, v := range s.replays {
			if v < cutoff {
				delete(s.replays, k)
			}
		}
	}
	s.replayMu.Unlock()

	return dev, http.StatusOK, "", ""
}

func readBody(r *http.Request) ([]byte, error) {
	if r.Body == nil {
		return nil, nil
	}
	return io.ReadAll(io.LimitReader(r.Body, maxHTTPBodyBytes))
}

func (s *Server) handleEntitlements(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "GET required")
		return
	}
	login, ok := s.authenticateBearer(r)
	if !ok {
		writeError(w, http.StatusUnauthorized, "unauthorized", "invalid session token")
		return
	}
	writeJSON(w, http.StatusOK, s.entitlementsForLogin(login))
}

func (s *Server) handleDevices(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "POST required")
		return
	}
	login, ok := s.authenticateBearer(r)
	if !ok {
		writeError(w, http.StatusUnauthorized, "unauthorized", "invalid session token")
		return
	}
	var req struct {
		Name             string `json:"name"`
		Kind             string `json:"kind"`
		Ed25519PublicKey string `json:"ed25519_public_key"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, maxHTTPBodyBytes)).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_json", err.Error())
		return
	}
	if req.Kind != "desktop" && req.Kind != "mobile" {
		writeError(w, http.StatusBadRequest, "invalid_kind", "kind must be desktop or mobile")
		return
	}
	pub, err := base64.StdEncoding.DecodeString(req.Ed25519PublicKey)
	if err != nil || len(pub) != ed25519.PublicKeySize {
		writeError(w, http.StatusBadRequest, "invalid_ed25519_key", "expected 32-byte base64 Ed25519 public key")
		return
	}
	dev, err := s.store.RegisterDevice(login, req.Name, req.Kind, req.Ed25519PublicKey)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "store_error", err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{
		"device_id": dev.DeviceID,
		"name":      dev.Name,
		"kind":      dev.Kind,
	})
}

func (s *Server) handleDeviceByID(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodDelete {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "DELETE required")
		return
	}
	login, ok := s.authenticateBearer(r)
	if !ok {
		writeError(w, http.StatusUnauthorized, "unauthorized", "invalid session token")
		return
	}
	deviceID := strings.TrimPrefix(r.URL.Path, "/v1/devices/")
	if deviceID == "" || strings.Contains(deviceID, "/") {
		writeError(w, http.StatusBadRequest, "invalid_device_id", "invalid device id")
		return
	}
	found, err := s.store.RevokeDevice(login, deviceID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "store_error", err.Error())
		return
	}
	if !found {
		writeError(w, http.StatusNotFound, "not_found", "device not found")
		return
	}
	// Immediately close active WebSocket tunnel with code 4003.
	s.hubMu.Lock()
	conn := s.conns[deviceID]
	delete(s.conns, deviceID)
	s.hubMu.Unlock()
	if conn != nil {
		_ = conn.CloseWithCode(protocol.WSCloseRevokedOrDowngraded, "device revoked")
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) handleDeviceEncKey(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPut {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "PUT required")
		return
	}
	body, err := readBody(r)
	if err != nil {
		writeError(w, http.StatusBadRequest, "read_error", err.Error())
		return
	}
	dev, status, code, msg := s.authenticateDevice(r, body)
	if dev == nil {
		writeError(w, status, code, msg)
		return
	}
	var req struct {
		X25519PublicKey string `json:"x25519_public_key"`
	}
	if err := json.Unmarshal(body, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_json", err.Error())
		return
	}
	raw, err := base64.StdEncoding.DecodeString(req.X25519PublicKey)
	if err != nil || len(raw) != 32 {
		writeError(w, http.StatusBadRequest, "invalid_x25519_key", "expected 32-byte base64 X25519 public key")
		return
	}
	if err := s.store.SetDeviceEncKey(dev.DeviceID, req.X25519PublicKey); err != nil {
		writeError(w, http.StatusInternalServerError, "store_error", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"ok": true})
}

func (s *Server) handleIdentity(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPut {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "PUT required")
		return
	}
	body, err := readBody(r)
	if err != nil {
		writeError(w, http.StatusBadRequest, "read_error", err.Error())
		return
	}
	dev, status, code, msg := s.authenticateDevice(r, body)
	if dev == nil {
		writeError(w, status, code, msg)
		return
	}
	var req struct {
		IdentityPublicKey string `json:"identity_public_key"`
		Certificate       string `json:"certificate"`
	}
	if err := json.Unmarshal(body, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_json", err.Error())
		return
	}
	idPub, err := base64.StdEncoding.DecodeString(req.IdentityPublicKey)
	if err != nil || len(idPub) != ed25519.PublicKeySize {
		writeError(w, http.StatusBadRequest, "invalid_identity_key", "expected 32-byte base64 Ed25519 identity key")
		return
	}
	certBytes, err := base64.StdEncoding.DecodeString(req.Certificate)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid_certificate", "certificate must be base64")
		return
	}
	var cert protocol.DeviceCertificate
	if err := json.Unmarshal(certBytes, &cert); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_certificate", err.Error())
		return
	}
	if err := protocol.VerifyDeviceCertificate(&cert, ed25519.PublicKey(idPub), time.Now().Unix()); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_certificate", err.Error())
		return
	}
	if err := s.store.SetIdentity(dev.Login, dev.DeviceID, req.IdentityPublicKey, req.Certificate); err != nil {
		writeError(w, http.StatusInternalServerError, "store_error", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"ok": true})
}

func (s *Server) handleEnrolments(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "POST required")
		return
	}
	body, err := readBody(r)
	if err != nil {
		writeError(w, http.StatusBadRequest, "read_error", err.Error())
		return
	}
	dev, status, code, msg := s.authenticateDevice(r, body)
	if dev == nil {
		writeError(w, status, code, msg)
		return
	}
	var req struct {
		X25519PublicKey string `json:"x25519_public_key"`
	}
	if err := json.Unmarshal(body, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_json", err.Error())
		return
	}
	if err := s.store.CreateEnrolment(dev.Login, dev.DeviceID, req.X25519PublicKey); err != nil {
		writeError(w, http.StatusInternalServerError, "store_error", err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{
		"device_id": dev.DeviceID,
		"status":    "pending",
	})
}

func (s *Server) handleEnrolmentSelf(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "GET required")
		return
	}
	body, err := readBody(r)
	if err != nil {
		writeError(w, http.StatusBadRequest, "read_error", err.Error())
		return
	}
	dev, status, code, msg := s.authenticateDevice(r, body)
	if dev == nil {
		writeError(w, status, code, msg)
		return
	}
	enr, ok := s.store.GetEnrolment(dev.DeviceID)
	if !ok {
		writeError(w, http.StatusNotFound, "not_found", "no enrolment for device")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"device_id":   enr.DeviceID,
		"status":      enr.Status,
		"certificate": enr.CertificateB64,
		"payload":     enr.PayloadB64,
	})
}

func (s *Server) handleEnrolmentAction(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "POST required")
		return
	}
	rest := strings.TrimPrefix(r.URL.Path, "/v1/enrolments/")
	if !strings.HasSuffix(rest, "/approve") {
		writeError(w, http.StatusNotFound, "not_found", "unknown enrolment action")
		return
	}
	targetID := strings.TrimSuffix(rest, "/approve")
	body, err := readBody(r)
	if err != nil {
		writeError(w, http.StatusBadRequest, "read_error", err.Error())
		return
	}
	dev, status, code, msg := s.authenticateDevice(r, body)
	if dev == nil {
		writeError(w, status, code, msg)
		return
	}
	var req struct {
		Certificate string `json:"certificate"`
		Payload     string `json:"payload"`
	}
	if err := json.Unmarshal(body, &req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_json", err.Error())
		return
	}
	acc, ok := s.store.GetAccount(dev.Login)
	if !ok || acc.IdentityPubB64 == "" {
		writeError(w, http.StatusPreconditionFailed, "identity_not_set", "account identity key not registered")
		return
	}
	idPub, err := base64.StdEncoding.DecodeString(acc.IdentityPubB64)
	if err != nil || len(idPub) != ed25519.PublicKeySize {
		writeError(w, http.StatusInternalServerError, "invalid_identity_key", "corrupt account identity key")
		return
	}
	certBytes, err := base64.StdEncoding.DecodeString(req.Certificate)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid_certificate", "certificate must be base64")
		return
	}
	var cert protocol.DeviceCertificate
	if err := json.Unmarshal(certBytes, &cert); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_certificate", err.Error())
		return
	}
	if err := protocol.VerifyDeviceCertificate(&cert, ed25519.PublicKey(idPub), time.Now().Unix()); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_certificate", err.Error())
		return
	}
	if err := s.store.ApproveEnrolment(dev.Login, targetID, req.Certificate, req.Payload); err != nil {
		writeError(w, http.StatusNotFound, "not_found", err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"ok": true, "status": "approved"})
}

func (s *Server) handleRevocations(w http.ResponseWriter, r *http.Request) {
	body, err := readBody(r)
	if err != nil {
		writeError(w, http.StatusBadRequest, "read_error", err.Error())
		return
	}
	dev, status, code, msg := s.authenticateDevice(r, body)
	if dev == nil {
		writeError(w, status, code, msg)
		return
	}
	switch r.Method {
	case http.MethodPut:
		acc, ok := s.store.GetAccount(dev.Login)
		if !ok || acc.IdentityPubB64 == "" {
			writeError(w, http.StatusPreconditionFailed, "identity_not_set", "account identity key not registered")
			return
		}
		idPub, err := base64.StdEncoding.DecodeString(acc.IdentityPubB64)
		if err != nil || len(idPub) != ed25519.PublicKeySize {
			writeError(w, http.StatusInternalServerError, "invalid_identity_key", "corrupt account identity key")
			return
		}
		var list protocol.SignedRevocationList
		if err := json.Unmarshal(body, &list); err != nil {
			writeError(w, http.StatusBadRequest, "invalid_json", err.Error())
			return
		}
		if err := protocol.VerifyRevocationList(&list, ed25519.PublicKey(idPub), acc.MinRevocationVer, time.Now().Unix()); err != nil {
			writeError(w, http.StatusBadRequest, "invalid_revocation_list", err.Error())
			return
		}
		if err := s.store.SetRevocationList(dev.Login, &list); err != nil {
			writeError(w, http.StatusInternalServerError, "store_error", err.Error())
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"ok": true, "version": list.Version})
	case http.MethodGet:
		list, _, ok := s.store.GetRevocationList(dev.Login)
		if !ok {
			writeError(w, http.StatusNotFound, "not_found", "no revocation list published")
			return
		}
		writeJSON(w, http.StatusOK, list)
	default:
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "GET or PUT required")
	}
}

func (s *Server) handleTunnelWS(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		writeError(w, http.StatusMethodNotAllowed, "method_not_allowed", "GET required")
		return
	}
	dev, status, code, msg := s.authenticateDevice(r, nil)
	if dev == nil {
		writeError(w, status, code, msg)
		return
	}
	if !s.hasFeature(dev.Login, "remote_control") {
		writeError(w, http.StatusForbidden, "feature_required", "remote_control feature required for tunnel")
		return
	}
	role := r.URL.Query().Get("role")
	switch role {
	case "host":
		if dev.Kind != "desktop" {
			writeError(w, http.StatusForbidden, "role_device_kind_mismatch", "role=host requires desktop device")
			return
		}
	case "client":
		if dev.Kind != "mobile" {
			writeError(w, http.StatusForbidden, "role_device_kind_mismatch", "role=client requires mobile device")
			return
		}
	default:
		writeError(w, http.StatusBadRequest, "invalid_role", "role must be host or client")
		return
	}

	conn, err := ws.Upgrade(w, r)
	if err != nil {
		s.cfg.Logger.Warn("ws upgrade failed", "device_id", dev.DeviceID, "err", err)
		return
	}

	s.hubMu.Lock()
	if prev, exists := s.conns[dev.DeviceID]; exists {
		_ = prev.Close()
	}
	s.conns[dev.DeviceID] = conn
	s.hubMu.Unlock()

	defer func() {
		s.hubMu.Lock()
		if s.conns[dev.DeviceID] == conn {
			delete(s.conns, dev.DeviceID)
		}
		s.hubMu.Unlock()
		_ = conn.Close()
	}()

	for {
		op, payload, err := conn.ReadMessage()
		if err != nil {
			if !errors.Is(err, io.EOF) {
				s.cfg.Logger.Debug("ws read ended", "device_id", dev.DeviceID, "err", err)
			}
			return
		}
		if op != ws.OpText {
			continue
		}
		var frame protocol.OuterFrame
		if err := json.Unmarshal(payload, &frame); err != nil {
			continue
		}
		if err := protocol.ValidateOuterFrame(&frame, dev.DeviceID); err != nil {
			s.cfg.Logger.Warn("dropped invalid outer frame", "device_id", dev.DeviceID, "err", err)
			continue
		}
		s.forwardOpaqueFrame(dev.Login, dev.DeviceID, frame.ToDevices, payload)
	}
}

func (s *Server) forwardOpaqueFrame(login, senderID string, toDevices []string, rawFrame []byte) {
	targets := toDevices
	if len(targets) == 0 {
		for _, id := range s.store.ListAccountDeviceIDs(login) {
			if id != senderID {
				targets = append(targets, id)
			}
		}
	}
	s.hubMu.RLock()
	var dests []*ws.Conn
	for _, id := range targets {
		if id == senderID {
			continue
		}
		if c, ok := s.conns[id]; ok {
			dests = append(dests, c)
		}
	}
	s.hubMu.RUnlock()

	for _, c := range dests {
		if err := c.WriteText(rawFrame); err != nil {
			s.cfg.Logger.Debug("forward write error", "err", fmt.Sprint(err))
		}
	}
}
