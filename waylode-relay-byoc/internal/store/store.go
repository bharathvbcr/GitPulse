// Package store provides a thread-safe, zero-CGO atomic file-backed store for
// waylode-relay-byoc state (accounts, devices, identities, enrolments,
// revocations, and local admin tier grants).
//
// Zero Stripe, zero SaaS multi-tenant billing, and zero R2 cache tables exist here.
package store

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"

	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/protocol"
)

type Account struct {
	UserID           int64                          `json:"user_id"`
	Login            string                         `json:"login"`
	IdentityPubB64   string                         `json:"identity_pub_b64,omitempty"`
	RevocationList   *protocol.SignedRevocationList `json:"revocation_list,omitempty"`
	MinRevocationVer uint64                         `json:"min_revocation_ver,omitempty"`
}

type Device struct {
	DeviceID       string `json:"device_id"`
	Login          string `json:"login"`
	Name           string `json:"name"`
	Kind           string `json:"kind"` // "desktop" or "mobile"
	Ed25519PubB64  string `json:"ed25519_pub_b64"`
	X25519PubB64   string `json:"x25519_pub_b64,omitempty"`
	CertificateB64 string `json:"certificate_b64,omitempty"`
	Revoked        bool   `json:"revoked"`
}

type Enrolment struct {
	DeviceID       string `json:"device_id"`
	Login          string `json:"login"`
	X25519PubB64   string `json:"x25519_pub_b64"`
	Status         string `json:"status"` // "pending" or "approved"
	CertificateB64 string `json:"certificate_b64,omitempty"`
	PayloadB64     string `json:"payload_b64,omitempty"`
}

type persistedState struct {
	Accounts   map[string]*Account   `json:"accounts"`
	Sessions   map[string]string     `json:"sessions"` // session_token -> login
	Devices    map[string]*Device    `json:"devices"`
	Enrolments map[string]*Enrolment `json:"enrolments"`
}

type Store struct {
	mu      sync.RWMutex
	dataDir string
	state   persistedState
}

func Open(dataDir string) (*Store, error) {
	if err := os.MkdirAll(dataDir, 0o700); err != nil {
		return nil, fmt.Errorf("create data dir: %w", err)
	}
	if err := os.MkdirAll(filepath.Join(dataDir, "grants"), 0o700); err != nil {
		return nil, fmt.Errorf("create grants dir: %w", err)
	}
	s := &Store{
		dataDir: dataDir,
		state: persistedState{
			Accounts:   make(map[string]*Account),
			Sessions:   make(map[string]string),
			Devices:    make(map[string]*Device),
			Enrolments: make(map[string]*Enrolment),
		},
	}
	statePath := filepath.Join(dataDir, "state.json")
	if raw, err := os.ReadFile(statePath); err == nil && len(raw) > 0 {
		if err := json.Unmarshal(raw, &s.state); err != nil {
			return nil, fmt.Errorf("parse state.json: %w", err)
		}
		if s.state.Accounts == nil {
			s.state.Accounts = make(map[string]*Account)
		}
		if s.state.Sessions == nil {
			s.state.Sessions = make(map[string]string)
		}
		if s.state.Devices == nil {
			s.state.Devices = make(map[string]*Device)
		}
		if s.state.Enrolments == nil {
			s.state.Enrolments = make(map[string]*Enrolment)
		}
	}
	return s, nil
}

func (s *Store) saveLocked() error {
	raw, err := json.MarshalIndent(&s.state, "", "  ")
	if err != nil {
		return err
	}
	tmp := filepath.Join(s.dataDir, "state.json.tmp")
	dst := filepath.Join(s.dataDir, "state.json")
	if err := os.WriteFile(tmp, raw, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, dst)
}

func randomHex(nBytes int) string {
	b := make([]byte, nBytes)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

func sanitizeLoginFilename(login string) string {
	var b strings.Builder
	for i := 0; i < len(login); i++ {
		c := login[i]
		if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '-' || c == '_' {
			b.WriteByte(c)
		} else {
			b.WriteByte('_')
		}
	}
	return b.String()
}

// WriteTierGrant writes a local admin tier grant file into <dataDir>/grants/ so
// a running `serve` process picks it up immediately without needing SQLite CGO.
func WriteTierGrant(dataDir, login, tier string) error {
	if login == "" {
		return errors.New("login is required")
	}
	switch tier {
	case "free", "pro", "team", "enterprise":
	default:
		return fmt.Errorf("invalid tier %q (expected free|pro|team|enterprise)", tier)
	}
	grantsDir := filepath.Join(dataDir, "grants")
	if err := os.MkdirAll(grantsDir, 0o700); err != nil {
		return err
	}
	name := sanitizeLoginFilename(login) + ".tier"
	tmp := filepath.Join(grantsDir, name+".tmp")
	dst := filepath.Join(grantsDir, name)
	if err := os.WriteFile(tmp, []byte(tier), 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, dst)
}

// ReadTierGrant returns the locally granted tier for login, or "" if unset.
func (s *Store) ReadTierGrant(login string) string {
	name := sanitizeLoginFilename(login) + ".tier"
	raw, err := os.ReadFile(filepath.Join(s.dataDir, "grants", name))
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(raw))
}

func (s *Store) UpsertSession(userID int64, login string) (string, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.state.Accounts[login]; !ok {
		s.state.Accounts[login] = &Account{UserID: userID, Login: login}
	}
	token := "wls_" + randomHex(24)
	s.state.Sessions[token] = login
	return token, s.saveLocked()
}

func (s *Store) LookupSession(token string) (string, bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	login, ok := s.state.Sessions[token]
	return login, ok
}

func (s *Store) RegisterDevice(login, name, kind, edPubB64 string) (*Device, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	id := "dev_" + randomHex(12)
	dev := &Device{
		DeviceID:      id,
		Login:         login,
		Name:          name,
		Kind:          kind,
		Ed25519PubB64: edPubB64,
	}
	s.state.Devices[id] = dev
	if err := s.saveLocked(); err != nil {
		return nil, err
	}
	cp := *dev
	return &cp, nil
}

func (s *Store) GetDevice(deviceID string) (*Device, bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	dev, ok := s.state.Devices[deviceID]
	if !ok {
		return nil, false
	}
	cp := *dev
	return &cp, true
}

func (s *Store) RevokeDevice(login, deviceID string) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	dev, ok := s.state.Devices[deviceID]
	if !ok || dev.Login != login {
		return false, nil
	}
	dev.Revoked = true
	return true, s.saveLocked()
}

func (s *Store) SetIdentity(login, deviceID, identityPubB64, certB64 string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	acc, ok := s.state.Accounts[login]
	if !ok {
		return errors.New("account not found")
	}
	acc.IdentityPubB64 = identityPubB64
	if dev, ok := s.state.Devices[deviceID]; ok {
		dev.CertificateB64 = certB64
	}
	return s.saveLocked()
}

func (s *Store) GetAccount(login string) (*Account, bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	acc, ok := s.state.Accounts[login]
	if !ok {
		return nil, false
	}
	cp := *acc
	return &cp, true
}

func (s *Store) SetDeviceEncKey(deviceID, x25519PubB64 string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	dev, ok := s.state.Devices[deviceID]
	if !ok {
		return errors.New("device not found")
	}
	dev.X25519PubB64 = x25519PubB64
	return s.saveLocked()
}

func (s *Store) CreateEnrolment(login, deviceID, x25519PubB64 string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.state.Enrolments[deviceID] = &Enrolment{
		DeviceID:     deviceID,
		Login:        login,
		X25519PubB64: x25519PubB64,
		Status:       "pending",
	}
	return s.saveLocked()
}

func (s *Store) ApproveEnrolment(login, targetDeviceID, certB64, payloadB64 string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	enr, ok := s.state.Enrolments[targetDeviceID]
	if !ok || enr.Login != login {
		return errors.New("enrolment not found")
	}
	enr.Status = "approved"
	enr.CertificateB64 = certB64
	enr.PayloadB64 = payloadB64
	if dev, ok := s.state.Devices[targetDeviceID]; ok {
		dev.CertificateB64 = certB64
	}
	return s.saveLocked()
}

func (s *Store) GetEnrolment(deviceID string) (*Enrolment, bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	enr, ok := s.state.Enrolments[deviceID]
	if !ok {
		return nil, false
	}
	cp := *enr
	return &cp, true
}

func (s *Store) SetRevocationList(login string, list *protocol.SignedRevocationList) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	acc, ok := s.state.Accounts[login]
	if !ok {
		return errors.New("account not found")
	}
	cp := *list
	cp.RevokedDeviceIDs = make([]string, len(list.RevokedDeviceIDs))
	copy(cp.RevokedDeviceIDs, list.RevokedDeviceIDs)
	acc.RevocationList = &cp
	if list.Version > acc.MinRevocationVer {
		acc.MinRevocationVer = list.Version
	}
	return s.saveLocked()
}

func (s *Store) GetRevocationList(login string) (*protocol.SignedRevocationList, uint64, bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	acc, ok := s.state.Accounts[login]
	if !ok || acc.RevocationList == nil {
		return nil, 0, false
	}
	cp := *acc.RevocationList
	cp.RevokedDeviceIDs = make([]string, len(acc.RevocationList.RevokedDeviceIDs))
	copy(cp.RevokedDeviceIDs, acc.RevocationList.RevokedDeviceIDs)
	return &cp, acc.MinRevocationVer, true
}

func (s *Store) ListAccountDeviceIDs(login string) []string {
	s.mu.RLock()
	defer s.mu.RUnlock()
	var ids []string
	for id, dev := range s.state.Devices {
		if dev.Login == login && !dev.Revoked {
			ids = append(ids, id)
		}
	}
	return ids
}
