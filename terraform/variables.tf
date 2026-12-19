variable "region" {
  description = "AWS region to deploy into."
  type        = string
  default     = "eu-west-1"
}

variable "function_name" {
  description = "Name of the Lambda function (also used for the IAM role and log group)."
  type        = string
  default     = "skills-server"
}

variable "lwa_layer_version" {
  description = <<-EOT
    Version of the AWS Lambda Web Adapter arm64 layer
    (arn:aws:lambda:<region>:753240598075:layer:LambdaAdapterLayerArm64:<version>).
    Renovate keeps the default at the version in
    https://github.com/awslabs/aws-lambda-web-adapter#readme (see renovate.json).
  EOT
  type        = number
  # renovate: datasource=custom.lwa-layer depName=LambdaAdapterLayerArm64
  default = 30
}

variable "dist_dir" {
  description = "Directory produced by scripts/build.sh (bootstrap and skills-server, plus skills/ in bundled mode)."
  type        = string
  default     = "../dist"
}

variable "skills_source" {
  description = <<-EOT
    Where the server loads skills from:
    "bundled" — dist/skills inside the Lambda zip (redeploy to change them);
    "s3"      — a skills.tar.gz in an S3 bucket created here, fetched on cold
                start and re-checked every skills_refresh_secs.
  EOT
  type        = string
  default     = "bundled"
  validation {
    condition     = contains(["bundled", "s3"], var.skills_source)
    error_message = "skills_source must be \"bundled\" or \"s3\"."
  }
}

variable "skills_bucket" {
  description = "S3 mode: bucket name. Default: <function_name>-skills-<account id>."
  type        = string
  default     = null
}

variable "skills_key" {
  description = "S3 mode: object key of the skills tarball."
  type        = string
  default     = "skills.tar.gz"
}

variable "skills_keys" {
  description = <<-EOT
    S3 mode: object keys of several skills tarballs, one skill set each. Every
    tarball needs a skillset.yaml that names it, and no skill may be served by
    more than one of them. Empty (default): the single tarball at skills_key.
    skills_max_mb then bounds all of them together.
  EOT
  type        = list(string)
  default     = []
  validation {
    condition = (
      length(var.skills_keys) <= 16 &&
      length(distinct(var.skills_keys)) == length(var.skills_keys) &&
      alltrue([for key in var.skills_keys : length(key) > 0 && key == trimspace(key) && !strcontains(key, ",")])
    )
    error_message = "skills_keys must hold at most 16 distinct, non-empty keys without commas or surrounding spaces."
  }
}

variable "skills_prefix" {
  description = <<-EOT
    S3 mode: serve every <prefix><name>.tar.gz in the bucket, one skill set
    each, listed again on every refresh, so adding or deleting a tarball adds
    or removes its skill set without a redeploy. Rules as for skills_keys, which
    must stay empty. Use the same value in terraform/bootstrap, whose GitLab
    role may then upload any tarball under it. Null (default): skills_keys or
    skills_key. Suggested: "skillsets/".
  EOT
  type        = string
  default     = null
  validation {
    # try: the functions fail on null, and || does not short-circuit.
    condition = var.skills_prefix == null || try(
      endswith(var.skills_prefix, "/") && length(var.skills_prefix) > 1 &&
      !startswith(var.skills_prefix, "/") && var.skills_prefix == trimspace(var.skills_prefix),
      false
    )
    error_message = "skills_prefix must be null or a key prefix such as \"skillsets/\": ending in /, not starting with /, without surrounding spaces."
  }
  validation {
    condition     = var.skills_prefix == null || length(var.skills_keys) == 0
    error_message = "Set only one of skills_prefix and skills_keys."
  }
}

variable "skills_refresh_secs" {
  description = "S3 mode: minimum seconds between update checks (0 = cold start only)."
  type        = number
  default     = 60

  validation {
    condition     = var.skills_refresh_secs >= 0 && var.skills_refresh_secs == floor(var.skills_refresh_secs)
    error_message = "skills_refresh_secs must be a whole number, 0 or above."
  }
}

variable "skills_refresh_wait_ms" {
  description = "S3 mode: how long a request waits for a running update before using the current skills."
  type        = number
  default     = 300

  validation {
    condition     = var.skills_refresh_wait_ms >= 0 && var.skills_refresh_wait_ms == floor(var.skills_refresh_wait_ms)
    error_message = "skills_refresh_wait_ms must be a whole number, 0 or above."
  }
}

variable "skills_max_mb" {
  description = "S3 mode: most MB of files a skills tarball may unpack to. Default (null): 30% of memory_size."
  type        = number
  default     = null

  validation {
    # Not `||`: before Terraform 1.12 it evaluates both sides, and null > 0 is an error.
    condition     = var.skills_max_mb == null ? true : (var.skills_max_mb > 0 && var.skills_max_mb == floor(var.skills_max_mb))
    error_message = "skills_max_mb must be null or a whole number above 0."
  }
}

variable "memory_size" {
  description = "Lambda memory in MB."
  type        = number
  default     = 256
}

variable "timeout" {
  description = "Lambda timeout in seconds."
  type        = number
  default     = 10
}

variable "reserved_concurrency" {
  description = "Maximum concurrent Lambda executions. Requests above it get HTTP 429 from the API Gateway. The account needs at least this much unreserved concurrency left."
  type        = number
  default     = 10
}

variable "log_retention_days" {
  description = "CloudWatch log retention in days."
  type        = number
  default     = 90
}

variable "allowed_hosts" {
  description = <<-EOT
    Value of MCP_ALLOWED_HOSTS: Host headers /mcp and the OAuth metadata accept,
    comma-separated. "*" accepts any host (the API hostname is only known after
    the API exists). scripts/deploy.sh pins it to that host,
    e.g. "abc123.execute-api.eu-west-1.amazonaws.com", unless it is set explicitly.
  EOT
  type        = string
  default     = "*"
}

variable "api_stage_name" {
  description = "API Gateway stage name. On the default execute-api URL it is the first path segment of every URL: https://<id>.execute-api.<region>.amazonaws.com/<stage>/mcp."
  type        = string
  default     = "v1"

  validation {
    condition     = can(regex("^[A-Za-z0-9_-]+$", var.api_stage_name))
    error_message = "api_stage_name may hold only letters, digits, - and _."
  }
}

variable "domain_name" {
  description = <<-EOT
    Custom domain for the API, e.g. "skills.example.com". Null keeps the default execute-api URL
    (with the stage as a path prefix). With it, URLs have no prefix, MCP_ALLOWED_HOSTS is pinned
    to this name (allowed_hosts is ignored) and certificate_arn is required.
  EOT
  type        = string
  default     = null
}

variable "certificate_arn" {
  description = "ACM certificate ARN for domain_name, issued in var.region (regional endpoint)."
  type        = string
  default     = null

  validation {
    condition     = var.domain_name == null || var.certificate_arn != null
    error_message = "domain_name needs certificate_arn."
  }
}

variable "route53_zone_id" {
  description = "Route 53 hosted zone ID of domain_name. Set it to create the DNS record; null leaves the record to you (see the custom_domain_target output)."
  type        = string
  default     = null
}

variable "disable_default_api_endpoint" {
  description = "With domain_name set, turn off the default execute-api endpoint so that only the custom domain reaches the API. Ignored without domain_name."
  type        = bool
  default     = true
}

variable "api_rate_limit" {
  description = "API Gateway steady-state requests per second, for all routes together."
  type        = number
  default     = 50
}

variable "api_burst_limit" {
  description = "API Gateway burst of requests, for all routes together."
  type        = number
  default     = 100
}

variable "authorizer_cache_ttl_secs" {
  description = "Seconds API Gateway caches the authorizer's answer per Authorization header, from 0 (no cache) to 3600. A removed role assignment stays effective that long."
  type        = number
  default     = 300

  validation {
    condition     = var.authorizer_cache_ttl_secs >= 0 && var.authorizer_cache_ttl_secs <= 3600 && floor(var.authorizer_cache_ttl_secs) == var.authorizer_cache_ttl_secs
    error_message = "authorizer_cache_ttl_secs must be an integer from 0 to 3600."
  }
}

variable "entra_tenant_id" {
  description = <<-EOT
    Entra ID: tenant GUID. Set all four entra_* variables to accept Entra
    access tokens on /mcp in addition to the bearer token (the authorizer checks both); leave all null to
    disable. The app registration is created outside Terraform
    (docs/documents/operations/entra-id.md).
  EOT
  type        = string
  default     = null
}

variable "entra_client_id" {
  description = "Entra ID: client ID of the API app registration (expected token audience)."
  type        = string
  default     = null
}

variable "entra_required_role" {
  description = "Entra ID: app role value a user must hold, e.g. \"Skills.Reader\"."
  type        = string
  default     = null
}

variable "entra_scope" {
  description = "Entra ID: scope advertised to clients, e.g. \"api://<client id>/skills.read\"."
  type        = string
  default     = null
}

variable "bundle_url_ttl_secs" {
  description = "Seconds a signed /bundle download URL stays valid."
  type        = number
  default     = 300

  validation {
    condition     = var.bundle_url_ttl_secs > 0 && floor(var.bundle_url_ttl_secs) == var.bundle_url_ttl_secs
    error_message = "bundle_url_ttl_secs must be a positive integer."
  }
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
