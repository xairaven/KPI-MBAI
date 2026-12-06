# AWS: one EC2 server with the lecturer's system and our cc-gateway.

# Latest Ubuntu 26.04 LTS image published by Canonical.
data "aws_ami" "ubuntu" {
  most_recent = true
  owners      = ["099720109477"] # Canonical

  filter {
    name   = "name"
    values = ["ubuntu/images/hvm-ssd-gp3/ubuntu-resolute-26.04-amd64-server-*"]
  }
}

# The network every AWS account has in each region; enough for one server.
data "aws_vpc" "default" {
  default = true
}

resource "aws_key_pair" "admin" {
  key_name   = "hivemind-cloud"
  public_key = local.ssh_public_key
}

# The firewall of the server. Everything not allowed here is dropped.
# Communication Control (8080) and Redis are not exposed: CC is reached through
# Caddy (HTTPS) and the gateway, Redis only inside Docker.
resource "aws_security_group" "server" {
  name        = "hivemind-server"
  description = "HiveMind Emulator: Communication Control and cc-gateway"
  vpc_id      = data.aws_vpc.default.id
}

resource "aws_vpc_security_group_ingress_rule" "ssh" {
  security_group_id = aws_security_group.server.id
  description       = "SSH from the admin"
  cidr_ipv4         = local.admin_cidr
  ip_protocol       = "tcp"
  from_port         = 22
  to_port           = 22
}

# Open to everyone: hives in Azure Container Apps have no fixed outgoing
# addresses. Only clients with a certificate signed by our CA get through (mTLS).
resource "aws_vpc_security_group_ingress_rule" "hivelink" {
  security_group_id = aws_security_group.server.id
  description       = "HiveLink gRPC with mutual TLS"
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "tcp"
  from_port         = 50051
  to_port           = 50051
}

# Caddy: HTTPS for the map and the Communication Control API; port 80 for the
# Let's Encrypt challenge and the redirect to HTTPS.
resource "aws_vpc_security_group_ingress_rule" "web" {
  for_each = { http = 80, https = 443 }

  security_group_id = aws_security_group.server.id
  description       = "Caddy (${each.key})"
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "tcp"
  from_port         = each.value
  to_port           = each.value
}

resource "aws_vpc_security_group_egress_rule" "all" {
  security_group_id = aws_security_group.server.id
  description       = "Outgoing traffic (images, packages, certificates)"
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "-1"
}

# Static public address. Separate from the server: known before the server
# exists (its DNS name goes into the server's configuration).
resource "aws_eip" "server" {
  domain = "vpc"

  tags = {
    Name = "hivemind-server"
  }
}

resource "aws_instance" "server" {
  ami                    = data.aws_ami.ubuntu.id
  instance_type          = var.aws_instance_type
  key_name               = aws_key_pair.admin.key_name
  vpc_security_group_ids = [aws_security_group.server.id]

  # cloud-init runs this once, on the first boot: installs Docker, writes the
  # configuration and the gateway's certificates, starts everything.
  user_data = templatefile("${path.module}/cloud-init/server.yaml.tftpl", {
    domain      = local.domain
    image_owner = var.image_owner
    image_tag   = var.image_tag
    certs       = local.certs
  })
  # A changed cloud-init only applies to a new server.
  user_data_replace_on_change = true

  root_block_device {
    volume_type = "gp3"
    volume_size = 20
  }

  # Token-only instance metadata (IMDSv2): protects the server's AWS
  # credentials endpoint from request forgery.
  metadata_options {
    http_tokens = "required"
  }

  tags = {
    Name = "hivemind-server"
  }

  lifecycle {
    # The image is chosen once, when the server is created: a new Ubuntu build
    # must not make "tofu apply" replace the running server.
    ignore_changes = [ami]
  }
}

resource "aws_eip_association" "server" {
  instance_id   = aws_instance.server.id
  allocation_id = aws_eip.server.id
}
