variable "namespace" {
  description = "Kubernetes namespace for waylode-relay-byoc."
  type        = string
  default     = "waylode-relay"
}

variable "release_name" {
  description = "Helm release name."
  type        = string
  default     = "waylode-relay-byoc"
}

variable "image_repository" {
  description = "Container image repository built from waylode-relay-byoc/Dockerfile."
  type        = string
  default     = "ghcr.io/bharathvbcr/waylode-relay-byoc"
}

variable "image_tag" {
  description = "Container image tag."
  type        = string
  default     = "0.2.0"
}

variable "mtls_enabled" {
  description = "Enable TLS + mTLS with custom internal CA."
  type        = bool
  default     = true
}

variable "require_mtls" {
  description = "Require verified client certificates on every connection."
  type        = bool
  default     = true
}

variable "mtls_secret_name" {
  description = "Kubernetes Secret name storing tls.crt, tls.key, and ca.crt."
  type        = string
  default     = "waylode-relay-mtls"
}

variable "tls_cert_path" {
  description = "Path to server PEM certificate."
  type        = string
  default     = ""
}

variable "tls_key_path" {
  description = "Path to server PEM private key."
  type        = string
  default     = ""
}

variable "tls_client_ca_path" {
  description = "Path to internal CA PEM bundle for mTLS client verification."
  type        = string
  default     = ""
}
