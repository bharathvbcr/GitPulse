#!/usr/bin/env bash
# Generates a self-contained internal CA, server TLS certificate, and client
# mTLS certificate for testing or bootstrapping waylode-relay-byoc.
set -euo pipefail

OUT_DIR="${1:-./certs}"
RELAY_HOST="${2:-relay.internal.example.com}"
mkdir -p "${OUT_DIR}"

# 1. Internal Root CA
openssl ecparam -name prime256v1 -genkey -noout -out "${OUT_DIR}/ca.key"
openssl req -x509 -new -key "${OUT_DIR}/ca.key" -sha256 -days 3650 \
  -subj "/CN=Waylode Internal BYOC CA" \
  -out "${OUT_DIR}/ca.crt"

# 2. Relay Server Certificate (SAN includes DNS + loopback for local testing)
openssl ecparam -name prime256v1 -genkey -noout -out "${OUT_DIR}/tls.key"
openssl req -new -key "${OUT_DIR}/tls.key" \
  -subj "/CN=${RELAY_HOST}" \
  -out "${OUT_DIR}/tls.csr"
cat > "${OUT_DIR}/server.ext" <<EOF
basicConstraints=CA:FALSE
keyUsage=digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:${RELAY_HOST},DNS:localhost,IP:127.0.0.1
EOF
openssl x509 -req -in "${OUT_DIR}/tls.csr" \
  -CA "${OUT_DIR}/ca.crt" -CAkey "${OUT_DIR}/ca.key" -CAcreateserial \
  -out "${OUT_DIR}/tls.crt" -days 365 -sha256 -extfile "${OUT_DIR}/server.ext"

# 3. Endpoint Client mTLS Certificate
openssl ecparam -name prime256v1 -genkey -noout -out "${OUT_DIR}/client.key"
openssl req -new -key "${OUT_DIR}/client.key" \
  -subj "/CN=wayloded-endpoint" \
  -out "${OUT_DIR}/client.csr"
cat > "${OUT_DIR}/client.ext" <<EOF
basicConstraints=CA:FALSE
keyUsage=digitalSignature
extendedKeyUsage=clientAuth
EOF
openssl x509 -req -in "${OUT_DIR}/client.csr" \
  -CA "${OUT_DIR}/ca.crt" -CAkey "${OUT_DIR}/ca.key" -CAcreateserial \
  -out "${OUT_DIR}/client.crt" -days 365 -sha256 -extfile "${OUT_DIR}/client.ext"

chmod 600 "${OUT_DIR}/ca.key" "${OUT_DIR}/tls.key" "${OUT_DIR}/client.key"
rm -f "${OUT_DIR}/tls.csr" "${OUT_DIR}/client.csr" "${OUT_DIR}/server.ext" "${OUT_DIR}/client.ext"
echo "Generated mTLS PKI bundle in ${OUT_DIR}"
