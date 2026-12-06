# This machine's public IP, as seen from the internet: SSH is allowed from it only.
data "http" "my_ip" {
  url = "https://checkip.amazonaws.com"
}

locals {
  admin_cidr     = var.admin_cidr != "" ? var.admin_cidr : "${chomp(data.http.my_ip.response_body)}/32"
  ssh_public_key = trimspace(file(pathexpand(var.ssh_public_key_path)))

  server_ip = aws_eip.server.public_ip
  # sslip.io resolves "1-2-3-4.sslip.io" to 1.2.3.4: a DNS name for the HTTPS
  # certificate without owning a domain.
  domain = "${replace(local.server_ip, ".", "-")}.sslip.io"

  certs = { for name in ["ca.pem", "gateway.pem", "gateway.key"] :
    name => file("${var.certs_dir}/${name}")
  }
}
