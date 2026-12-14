terraform {
  required_version = ">= 1.5.0"
  required_providers {
    kubernetes = {
      source  = "hashicorp/kubernetes"
      version = ">= 2.25.0"
    }
    helm = {
      source  = "hashicorp/helm"
      version = ">= 2.12.0"
    }
  }
}

resource "kubernetes_namespace" "relay" {
  metadata {
    name = var.namespace
  }
}

resource "kubernetes_secret" "mtls" {
  count = var.mtls_enabled ? 1 : 0

  metadata {
    name      = var.mtls_secret_name
    namespace = kubernetes_namespace.relay.metadata[0].name
  }

  data = {
    "tls.crt" = file(var.tls_cert_path)
    "tls.key" = file(var.tls_key_path)
    "ca.crt"  = file(var.tls_client_ca_path)
  }

  type = "Opaque"
}

resource "helm_release" "waylode_relay_byoc" {
  name       = var.release_name
  namespace  = kubernetes_namespace.relay.metadata[0].name
  chart      = "${path.module}/../helm/waylode-relay-byoc"

  set {
    name  = "image.repository"
    value = var.image_repository
  }
  set {
    name  = "image.tag"
    value = var.image_tag
  }
  set {
    name  = "mtls.enabled"
    value = tostring(var.mtls_enabled)
  }
  set {
    name  = "mtls.requireClientCert"
    value = tostring(var.require_mtls)
  }
  set {
    name  = "mtls.existingSecret"
    value = var.mtls_secret_name
  }

  depends_on = [kubernetes_secret.mtls]
}
