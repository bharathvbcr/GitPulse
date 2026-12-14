// Command waylode-relay-byoc runs the open-source, zero-knowledge Bring-Your-Own-Cloud
// relay server for Waylode enterprise self-hosting.
package main

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"flag"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/server"
	"github.com/bharathvbcr/gitpulse/waylode-relay-byoc/internal/store"
)

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintf(os.Stderr, "usage: waylode-relay-byoc <serve|grant> [flags]\n")
		os.Exit(2)
	}
	switch os.Args[1] {
	case "serve":
		if err := runServe(os.Args[2:]); err != nil {
			fmt.Fprintf(os.Stderr, "waylode-relay-byoc serve: %v\n", err)
			os.Exit(1)
		}
	case "grant":
		if err := runGrant(os.Args[2:]); err != nil {
			fmt.Fprintf(os.Stderr, "waylode-relay-byoc grant: %v\n", err)
			os.Exit(1)
		}
	default:
		fmt.Fprintf(os.Stderr, "unknown subcommand %q (expected serve or grant)\n", os.Args[1])
		os.Exit(2)
	}
}

func runServe(args []string) error {
	fs := flag.NewFlagSet("serve", flag.ContinueOnError)
	addr := fs.String("addr", ":8080", "listen address (e.g. :8443 or 127.0.0.1:0)")
	dataDir := fs.String("data-dir", "./data", "directory for relay state")
	_ = fs.String("store-backend", "file", "store backend (file or sqlite-compat)")
	githubAPIBase := fs.String("github-api-base", "https://api.github.com", "GitHub API base URL")
	paywallMode := fs.String("paywall-mode", "byoc", "access mode: byoc (default) or enforced")
	tlsCert := fs.String("tls-cert", "", "path to server PEM certificate for TLS/mTLS")
	tlsKey := fs.String("tls-key", "", "path to server PEM private key for TLS/mTLS")
	tlsClientCA := fs.String("tls-client-ca", "", "path to internal CA PEM bundle for mTLS client verification")
	requireMTLS := fs.Bool("require-mtls", true, "require verified client certificates when --tls-client-ca is set")
	if err := fs.Parse(args); err != nil {
		return err
	}

	logger := slog.New(slog.NewTextHandler(os.Stderr, &slog.HandlerOptions{Level: slog.LevelInfo}))
	st, err := store.Open(*dataDir)
	if err != nil {
		return err
	}
	srv := server.New(st, server.Config{
		GitHubAPIBase: *githubAPIBase,
		PaywallMode:   *paywallMode,
		Logger:        logger,
	})

	tlsCfg, err := buildTLSConfig(*tlsCert, *tlsKey, *tlsClientCA, *requireMTLS)
	if err != nil {
		return err
	}

	ln, err := net.Listen("tcp", *addr)
	if err != nil {
		return fmt.Errorf("listen %s: %w", *addr, err)
	}
	if tlsCfg != nil {
		ln = tls.NewListener(ln, tlsCfg)
	}

	httpSrv := &http.Server{
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 10 * time.Second,
	}

	logger.Info("listening", "addr", ln.Addr().String(), "tls", tlsCfg != nil, "mtls", tlsCfg != nil && *tlsClientCA != "")

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	errCh := make(chan error, 1)
	go func() {
		if err := httpSrv.Serve(ln); err != nil && !errors.Is(err, http.ErrServerClosed) {
			errCh <- err
		}
		close(errCh)
	}()

	select {
	case <-ctx.Done():
		shutCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		return httpSrv.Shutdown(shutCtx)
	case err := <-errCh:
		return err
	}
}

func buildTLSConfig(certPath, keyPath, clientCAPath string, requireMTLS bool) (*tls.Config, error) {
	if certPath == "" && keyPath == "" && clientCAPath == "" {
		return nil, nil
	}
	if certPath == "" || keyPath == "" {
		return nil, errors.New("both --tls-cert and --tls-key are required when TLS is enabled")
	}
	cert, err := tls.LoadX509KeyPair(certPath, keyPath)
	if err != nil {
		return nil, fmt.Errorf("load server TLS keypair: %w", err)
	}
	cfg := &tls.Config{
		MinVersion:   tls.VersionTLS12,
		Certificates: []tls.Certificate{cert},
	}
	if clientCAPath != "" {
		caPEM, err := os.ReadFile(clientCAPath)
		if err != nil {
			return nil, fmt.Errorf("read --tls-client-ca: %w", err)
		}
		pool := x509.NewCertPool()
		if !pool.AppendCertsFromPEM(caPEM) {
			return nil, errors.New("no valid PEM certificates found in --tls-client-ca")
		}
		cfg.ClientCAs = pool
		if requireMTLS {
			cfg.ClientAuth = tls.RequireAndVerifyClientCert
		} else {
			cfg.ClientAuth = tls.VerifyClientCertIfGiven
		}
	}
	return cfg, nil
}

func runGrant(args []string) error {
	fs := flag.NewFlagSet("grant", flag.ContinueOnError)
	login := fs.String("login", "", "GitHub login to grant a local tier")
	tier := fs.String("tier", "", "tier (free|pro|team|enterprise)")
	dataDir := fs.String("data-dir", "./data", "directory for relay state")
	_ = fs.String("store-backend", "file", "store backend (file or sqlite-compat)")
	if err := fs.Parse(args); err != nil {
		return err
	}
	return store.WriteTierGrant(*dataDir, *login, *tier)
}
