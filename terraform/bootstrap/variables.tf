variable "region" {
  description = "AWS region the main module deploys into."
  type        = string
  default     = "eu-west-1"
}

variable "function_name" {
  description = "function_name of the main module."
  type        = string
  default     = "skills-server"
}

variable "github_subject_prefix" {
  description = <<-EOT
    Start of the OIDC subject GitHub issues for the repository. Read it with:
    gh api repos/<owner>/<repo>/actions/oidc/customization/sub --jq .sub_claim_prefix
  EOT
  type        = string
}

variable "state_bucket" {
  description = "Bucket of the main module's Terraform state (terraform/s3.tfbackend)."
  type        = string
}

variable "skills_bucket" {
  description = "skills_bucket of the main module. Default: <function_name>-skills-<account id>."
  type        = string
  default     = null
}

variable "skills_prefix" {
  description = <<-EOT
    skills_prefix of the main module, such as "skillsets/". Set, the GitLab role
    may upload, list and delete any tarball under it, so the pipeline needs no
    list of skill sets. Null (default): it may only upload skills.tar.gz.
  EOT
  type        = string
  default     = null
  validation {
    # try: the functions fail on null, and || does not short-circuit.
    condition = var.skills_prefix == null || try(
      endswith(var.skills_prefix, "/") && length(var.skills_prefix) > 1 &&
      !startswith(var.skills_prefix, "/"),
      false
    )
    error_message = "skills_prefix must be null or a key prefix such as \"skillsets/\": ending in /, not starting with /."
  }
}

variable "gitlab_project" {
  description = <<-EOT
    Full path (group/project) of the gitlab.com project whose main branch may
    publish the skills tarball. Null: no GitLab resources.
  EOT
  type        = string
  default     = null
}
