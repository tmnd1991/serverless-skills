variable "subscription_id" {
  description = "Azure subscription to deploy into."
  type        = string
}

variable "location" {
  description = "Azure region to deploy into. It must offer the Flex Consumption plan."
  type        = string
  default     = "northeurope"
}

variable "name" {
  description = <<-EOT
    Base name for the resource group, plan, logs and the function app. The
    function app and storage account names get a random suffix, because they
    must be globally unique.
  EOT
  type        = string
  default     = "skills-server"
}

variable "dist_dir" {
  description = "Directory produced by scripts/build.sh azure (skills-server, host.json, plus skills/ in bundled mode)."
  type        = string
  default     = "../../dist/azure"
}

variable "entra_tenant_id" {
  description = "Microsoft Entra tenant ID of the existing app registration that protects the server."
  type        = string
}

variable "entra_client_id" {
  description = "Application (client) ID of the existing Entra app registration for the server."
  type        = string
}

variable "entra_allowed_client_ids" {
  description = <<-EOT
    Application (client) IDs of the MCP clients allowed to call the server.
    Entra has no Dynamic Client Registration, so each client needs a
    pre-configured client ID: list those IDs here.
  EOT
  type        = list(string)
  validation {
    condition     = length(var.entra_allowed_client_ids) > 0
    error_message = "entra_allowed_client_ids must list at least one MCP client application ID."
  }
}

variable "entra_scopes" {
  description = "Scopes published in the protected resource metadata. Default: api://<entra_client_id>/user_impersonation."
  type        = list(string)
  default     = null
}

variable "skills_source" {
  description = <<-EOT
    Where the server loads skills from:
    "bundled" — dist/azure/skills inside the zip package (redeploy to change them);
    "blob"    — a skills.tar.gz in a storage account created here, fetched on
                cold start and re-checked every skills_refresh_secs.
  EOT
  type        = string
  default     = "bundled"
  validation {
    condition     = contains(["bundled", "blob"], var.skills_source)
    error_message = "skills_source must be \"bundled\" or \"blob\"."
  }
}

variable "skills_blob_name" {
  description = "Blob mode: name of the skills tarball in the skills container."
  type        = string
  default     = "skills.tar.gz"
}

variable "skills_refresh_secs" {
  description = "Blob mode: minimum seconds between update checks (0 = cold start only)."
  type        = number
  default     = 60
}

variable "skills_refresh_wait_ms" {
  description = "Blob mode: how long a request waits for a running update before using the current skills."
  type        = number
  default     = 300
}

variable "instance_memory_mb" {
  description = "Flex Consumption instance memory in MB."
  type        = number
  default     = 512
  validation {
    condition     = contains([512, 2048, 4096], var.instance_memory_mb)
    error_message = "instance_memory_mb must be 512, 2048 or 4096."
  }
}

variable "log_retention_days" {
  description = "Log Analytics retention in days (30 is the minimum)."
  type        = number
  default     = 30
}

variable "allowed_hosts" {
  description = <<-EOT
    Value of MCP_ALLOWED_HOSTS: Host headers the MCP transport accepts.
    "*" accepts any host (the default hostname is only known after the
    function app exists, and Entra ID is the access control). After the
    first apply you can pin it to the function_url host.
  EOT
  type        = string
  default     = "*"
}

variable "log_level" {
  description = "RUST_LOG filter for the server."
  type        = string
  default     = "info,rmcp=warn"
}

variable "tags" {
  description = "Tags applied to all resources."
  type        = map(string)
  default = {
    project = "skills-server"
  }
}
