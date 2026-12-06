variable "aws_region" {
  description = "The only region this AWS account may use."
  type        = string
  default     = "eu-north-1"
}

variable "aws_instance_type" {
  description = "2 vCPU / 2 GB, free plan eligible."
  type        = string
  default     = "t3.small"
}

variable "ssh_public_key_path" {
  description = "Public SSH key installed on the server."
  type        = string
  default     = "~/.ssh/bms-cloud/bms-cloud.pub"
}

variable "admin_cidr" {
  description = <<-EOT
    Who may use SSH, e.g. "203.0.113.7/32".
    Empty: the current public IP of this machine.
  EOT
  type        = string
  default     = ""
}

variable "image_owner" {
  description = "Owner of the images on ghcr.io (hivemind-emulator, cc-gateway)."
  type        = string
  default     = "xairaven"
}

variable "image_tag" {
  description = "Tag of our images: latest, or sha-<commit> to pin a build."
  type        = string
  default     = "latest"
}

variable "certs_dir" {
  description = "Certificates made by `just certs` (the CA, the gateway, the hives)."
  type        = string
  default     = "../../certs"
}

variable "azure_subscription_id" {
  description = "Azure subscription (az account show --query id -o tsv)."
  type        = string
}

variable "azure_location" {
  description = <<-EOT
    Allowed by the Azure for Students policy and offers Container Apps
    (denmarkeast does not).
  EOT
  type        = string
  default     = "germanywestcentral"
}
