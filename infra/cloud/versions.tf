# The HiveMind Emulator in two clouds:
#   AWS   (eu-north-1):  the lecturer's system (Redis, Communication Control, map)
#                        and our cc-gateway, in Docker Compose on one EC2 server
#   Azure (germanywestcentral): the hives, in Azure Container Apps (azure.tf)
#
# The state file (terraform.tfstate) is kept on this machine and out of git:
# it holds the user data of the server, private keys included.
terraform {
  required_version = ">= 1.10"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.74"
    }
    azurerm = {
      source  = "hashicorp/azurerm"
      version = "~> 5.15"
    }
    http = {
      source  = "hashicorp/http"
      version = "~> 3.6"
    }
  }
}

# Credentials come from ~/.aws (aws configure).
provider "aws" {
  region = var.aws_region
  default_tags {
    tags = {
      Project = "hivemind"
    }
  }
}

# Credentials come from the Azure CLI (az login).
provider "azurerm" {
  features {}
  subscription_id = var.azure_subscription_id
}
