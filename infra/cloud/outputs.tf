output "server_ip" {
  value = local.server_ip
}

output "map_url" {
  description = "The lecturer's map, through Caddy (HTTPS)."
  value       = "https://${local.domain}/"
}

output "cc_api_url" {
  description = "Client API of Communication Control (HTTPS)."
  value       = "https://${local.domain}/api/v1/client"
}

output "gateway_url" {
  description = "HiveLink for the hives; check the certificate as \"cc-gateway\"."
  value       = "https://${local.server_ip}:50051"
}

output "ssh" {
  value = "ssh -i ~/.ssh/bms-cloud/bms-cloud ubuntu@${local.server_ip}"
}

output "admin_cidr" {
  value = local.admin_cidr
}

output "hive_3_url" {
  description = "Hive 3 (direct HTTP mode) behind the Container Apps ingress."
  value       = "https://${local.hive3_fqdn}"
}
