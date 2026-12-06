# Azure: the hives, in Azure Container Apps (managed containers, no servers).
#
#   hive-1, hive-2   through cc-gateway on AWS: HiveLink gRPC with mutual TLS.
#                    No ingress: they only connect out, nothing can call them.
#   hive-3           directly to Communication Control over HTTPS; CC calls it
#                    back through the app's HTTPS ingress.

resource "azurerm_resource_group" "hives" {
  name     = "hivemind"
  location = var.azure_location
}

# Container Apps send the containers' stdout here (Azure Monitor logs).
resource "azurerm_log_analytics_workspace" "hives" {
  name                = "hivemind-logs"
  resource_group_name = azurerm_resource_group.hives.name
  location            = azurerm_resource_group.hives.location
  sku                 = "PerGB2018"
  retention_in_days   = 30
}

# The shared environment of the apps: network, logs, a common DNS suffix.
resource "azurerm_container_app_environment" "hives" {
  name                       = "hivemind"
  resource_group_name        = azurerm_resource_group.hives.name
  location                   = azurerm_resource_group.hives.location
  log_analytics_workspace_id = azurerm_log_analytics_workspace.hives.id
}

locals {
  image = "ghcr.io/${var.image_owner}/hivemind-emulator:${var.image_tag}"

  # Hives through the gateway, with their start points.
  grpc_hives = {
    "1" = { latitude = 48.7195, longitude = 38.0927 }
    "2" = { latitude = 48.68, longitude = 38.04 }
  }

  # Settings every hive shares.
  common_env = {
    RUST_LOG                               = "info"
    HIVEMIND_OVERRIDES__TELEMETRY_INTERVAL = "5s"
  }

  # The public name of hive-3: <app>.<environment's default domain>.
  hive3_fqdn = "hive-3.${azurerm_container_app_environment.hives.default_domain}"
}

resource "azurerm_container_app" "grpc_hive" {
  for_each = local.grpc_hives

  name                         = "hive-${each.key}"
  resource_group_name          = azurerm_resource_group.hives.name
  container_app_environment_id = azurerm_container_app_environment.hives.id
  revision_mode                = "Single"

  # The certificates as secrets, mounted as files in /certs (the file name is
  # the secret name). Secret names allow lowercase letters, digits and "-".
  secret {
    name  = "ca-pem"
    value = file("${var.certs_dir}/ca.pem")
  }
  secret {
    name  = "hive-pem"
    value = file("${var.certs_dir}/hive-${each.key}.pem")
  }
  secret {
    name  = "hive-key"
    value = file("${var.certs_dir}/hive-${each.key}.key")
  }

  template {
    # A hive is a running simulation: exactly one replica, never zero.
    min_replicas = 1
    max_replicas = 1

    volume {
      name         = "certs"
      storage_type = "Secret"
    }

    container {
      name   = "hivemind"
      image  = local.image
      cpu    = 0.25
      memory = "0.5Gi"

      volume_mounts {
        name = "certs"
        path = "/certs"
      }

      dynamic "env" {
        for_each = merge(local.common_env, {
          HIVEMIND_HIVE__ID                          = each.key
          HIVEMIND_HIVE__INITIAL_LOCATION__LATITUDE  = tostring(each.value.latitude)
          HIVEMIND_HIVE__INITIAL_LOCATION__LONGITUDE = tostring(each.value.longitude)
          HIVEMIND_LINK__TRANSPORT                   = "grpc"
          HIVEMIND_LINK__GATEWAY__URL                = "https://${local.server_ip}:50051"
          # The URL holds an IP; the gateway's certificate says "cc-gateway".
          HIVEMIND_LINK__GATEWAY__TLS__DOMAIN = "cc-gateway"
          HIVEMIND_LINK__GATEWAY__TLS__CA     = "/certs/ca-pem"
          HIVEMIND_LINK__GATEWAY__TLS__CERT   = "/certs/hive-pem"
          HIVEMIND_LINK__GATEWAY__TLS__KEY    = "/certs/hive-key"
        })
        content {
          name  = env.key
          value = env.value
        }
      }
    }
  }

  # The server must be up before the hives start dialing it (they would retry
  # anyway, HM-1, but the logs stay clean).
  depends_on = [aws_eip_association.server]
}

resource "azurerm_container_app" "http_hive" {
  name                         = "hive-3"
  resource_group_name          = azurerm_resource_group.hives.name
  container_app_environment_id = azurerm_container_app_environment.hives.id
  revision_mode                = "Single"

  # HTTPS on 443 with a certificate managed by Azure, forwarded to the hive's
  # API on 5149. CC calls POST /api/v1/command here.
  ingress {
    external_enabled = true
    target_port      = 5149
    transport        = "http"
    traffic_weight {
      latest_revision = true
      percentage      = 100
    }
  }

  template {
    min_replicas = 1
    max_replicas = 1

    container {
      name   = "hivemind"
      image  = local.image
      cpu    = 0.25
      memory = "0.5Gi"

      dynamic "env" {
        for_each = merge(local.common_env, {
          HIVEMIND_HIVE__ID                          = "3"
          HIVEMIND_HIVE__INITIAL_LOCATION__LATITUDE  = "48.71"
          HIVEMIND_HIVE__INITIAL_LOCATION__LONGITUDE = "38.03"
          HIVEMIND_LINK__TRANSPORT                   = "http"
          # CC through Caddy, over HTTPS.
          HIVEMIND_LINK__CC__URL = "https://${local.domain}"
          # How CC calls the hive back: the app's public HTTPS address.
          HIVEMIND_LINK__CC__CALLBACK_SCHEME = "https"
          HIVEMIND_LINK__CC__CALLBACK_HOST   = local.hive3_fqdn
          HIVEMIND_LINK__CC__CALLBACK_PORT   = "443"
        })
        content {
          name  = env.key
          value = env.value
        }
      }
    }
  }

  depends_on = [aws_eip_association.server]
}
