locals {
  suffix = random_string.suffix.result
  # Storage account names: 3-24 lowercase letters and digits, globally unique.
  storage_prefix = substr(replace(lower(var.name), "/[^a-z0-9]/", ""), 0, 14)
  skills_blob    = var.skills_source == "blob"
  entra_scopes   = coalesce(var.entra_scopes, ["api://${var.entra_client_id}/user_impersonation"])
  skills_env = local.skills_blob ? tomap({
    SKILLS_BLOB_URL        = "${azurerm_storage_account.skills[0].primary_blob_endpoint}${azurerm_storage_container.skills[0].name}/${var.skills_blob_name}"
    SKILLS_REFRESH_SECS    = tostring(var.skills_refresh_secs)
    SKILLS_REFRESH_WAIT_MS = tostring(var.skills_refresh_wait_ms)
    }) : tomap({
    # The zip package is mounted here.
    SKILLS_DIR = "/home/site/wwwroot/skills"
  })
}

resource "random_string" "suffix" {
  length  = 8
  special = false
  upper   = false
}

resource "azurerm_resource_group" "main" {
  name     = var.name
  location = var.location
  tags     = var.tags
}

# --- Package -------------------------------------------------------------------

check "dist_built" {
  assert {
    condition     = fileexists("${var.dist_dir}/skills-server") && fileexists("${var.dist_dir}/host.json")
    error_message = "${var.dist_dir}/skills-server or host.json not found: run scripts/build.sh azure first."
  }
}

# Uploaded by scripts/deploy.sh with `az functionapp deployment source config-zip`.
data "archive_file" "package" {
  type        = "zip"
  source_dir  = var.dist_dir
  output_path = "${path.module}/build/${var.name}.zip"
  # The Functions host executes skills-server, so keep it executable.
  output_file_mode = "0755"
}

# --- Host storage (runtime state and deployment package) ------------------------

resource "azurerm_storage_account" "host" {
  name                            = "${local.storage_prefix}${local.suffix}"
  resource_group_name             = azurerm_resource_group.main.name
  location                        = azurerm_resource_group.main.location
  account_tier                    = "Standard"
  account_replication_type        = "LRS"
  min_tls_version                 = "TLS1_2"
  shared_access_key_enabled       = false
  allow_nested_items_to_be_public = false
  tags                            = var.tags
}

resource "azurerm_storage_container" "deployment" {
  name                  = "deployment"
  storage_account_id    = azurerm_storage_account.host.id
  container_access_type = "private"
}

resource "azurerm_role_assignment" "host_storage" {
  scope                = azurerm_storage_account.host.id
  role_definition_name = "Storage Blob Data Owner"
  principal_id         = azurerm_function_app_flex_consumption.server.identity[0].principal_id
}

# --- Skills storage (skills_source = "blob") ------------------------------------

resource "azurerm_storage_account" "skills" {
  count                           = local.skills_blob ? 1 : 0
  name                            = "${local.storage_prefix}sk${local.suffix}"
  resource_group_name             = azurerm_resource_group.main.name
  location                        = azurerm_resource_group.main.location
  account_tier                    = "Standard"
  account_replication_type        = "LRS"
  min_tls_version                 = "TLS1_2"
  shared_access_key_enabled       = false
  allow_nested_items_to_be_public = false
  tags                            = var.tags

  blob_properties {
    # Rollback = restore an older version of the tarball.
    versioning_enabled = true
  }
}

resource "azurerm_storage_container" "skills" {
  count                 = local.skills_blob ? 1 : 0
  name                  = "skills"
  storage_account_id    = azurerm_storage_account.skills[0].id
  container_access_type = "private"
}

resource "azurerm_role_assignment" "skills_read" {
  count                = local.skills_blob ? 1 : 0
  scope                = "${azurerm_storage_account.skills[0].id}/blobServices/default/containers/${azurerm_storage_container.skills[0].name}"
  role_definition_name = "Storage Blob Data Reader"
  principal_id         = azurerm_function_app_flex_consumption.server.identity[0].principal_id
}

# --- Logs -----------------------------------------------------------------------

resource "azurerm_log_analytics_workspace" "main" {
  name                = var.name
  resource_group_name = azurerm_resource_group.main.name
  location            = azurerm_resource_group.main.location
  sku                 = "PerGB2018"
  retention_in_days   = var.log_retention_days
  tags                = var.tags
}

resource "azurerm_application_insights" "main" {
  name                = var.name
  resource_group_name = azurerm_resource_group.main.name
  location            = azurerm_resource_group.main.location
  workspace_id        = azurerm_log_analytics_workspace.main.id
  application_type    = "other"
  tags                = var.tags
}

# --- Function app ---------------------------------------------------------------

resource "azurerm_service_plan" "main" {
  name                = var.name
  resource_group_name = azurerm_resource_group.main.name
  location            = azurerm_resource_group.main.location
  os_type             = "Linux"
  sku_name            = "FC1"
  tags                = var.tags
}

resource "azurerm_function_app_flex_consumption" "server" {
  name                = "${var.name}-${local.suffix}"
  resource_group_name = azurerm_resource_group.main.name
  location            = azurerm_resource_group.main.location
  service_plan_id     = azurerm_service_plan.main.id
  tags                = var.tags

  # Custom handler: the Functions host starts skills-server (azure/host.json).
  runtime_name          = "custom"
  runtime_version       = "1.0"
  instance_memory_in_mb = var.instance_memory_mb

  storage_container_type      = "blobContainer"
  storage_container_endpoint  = "${azurerm_storage_account.host.primary_blob_endpoint}${azurerm_storage_container.deployment.name}"
  storage_authentication_type = "SystemAssignedIdentity"

  https_only = true
  # Deploys authenticate with Entra ID (az login), not publishing credentials.
  webdeploy_publish_basic_authentication_enabled = false

  identity {
    type = "SystemAssigned"
  }

  site_config {
    application_insights_connection_string = azurerm_application_insights.main.connection_string
  }

  app_settings = merge(local.skills_env, {
    AzureWebJobsStorage__accountName = azurerm_storage_account.host.name
    # host.json sends requests to this port.
    PORT = "8080"
    # Entra ID built-in auth (below) authenticates /mcp; the app checks no token.
    MCP_AUTH          = "platform"
    MCP_ALLOWED_HOSTS = var.allowed_hosts
    RUST_LOG          = var.log_level
    # Protected resource metadata, so MCP clients can discover the Entra scopes.
    WEBSITE_AUTH_PRM_DEFAULT_WITH_SCOPES = join(",", local.entra_scopes)
  })

  # Always on, with no toggle: MCP_AUTH=platform relies on it.
  auth_settings_v2 {
    auth_enabled           = true
    require_authentication = true
    unauthenticated_action = "Return401"
    excluded_paths         = ["/healthz", "/version"]

    active_directory_v2 {
      client_id            = var.entra_client_id
      tenant_auth_endpoint = "https://login.microsoftonline.com/${var.entra_tenant_id}/v2.0"
      allowed_applications = var.entra_allowed_client_ids
      allowed_audiences    = [var.entra_client_id, "api://${var.entra_client_id}"]
    }

    login {}
  }
}
