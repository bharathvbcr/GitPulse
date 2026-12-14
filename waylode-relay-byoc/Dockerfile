# syntax=docker/dockerfile:1.7
# Reproducible, minimal multi-stage container image for waylode-relay-byoc.
# Zero third-party Go modules, zero CGO, zero Stripe/SaaS dependencies.

FROM golang:1.24-alpine AS builder
WORKDIR /src
COPY go.mod ./
COPY cmd ./cmd
COPY internal ./internal

ARG TARGETOS=linux
ARG TARGETARCH=amd64
RUN CGO_ENABLED=0 GOOS=${TARGETOS} GOARCH=${TARGETARCH} \
    go build -trimpath -ldflags="-s -w" -o /out/waylode-relay-byoc ./cmd/waylode-relay-byoc

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=builder /out/waylode-relay-byoc /usr/local/bin/waylode-relay-byoc

USER nonroot:nonroot
EXPOSE 8443
VOLUME ["/var/lib/waylode-relay"]

ENTRYPOINT ["/usr/local/bin/waylode-relay-byoc"]
CMD ["serve", "--addr", ":8443", "--data-dir", "/var/lib/waylode-relay", "--paywall-mode", "byoc"]
