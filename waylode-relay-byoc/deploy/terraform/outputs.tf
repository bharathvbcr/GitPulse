output "namespace" {
  description = "Kubernetes namespace where waylode-relay-byoc is deployed."
  value       = kubernetes_namespace.relay.metadata[0].name
}

output "service_name" {
  description = "ClusterIP Service name for the BYOC relay."
  value       = "${var.release_name}-waylode-relay-byoc"
}
