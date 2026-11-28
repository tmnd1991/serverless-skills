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
    Check the current one in https://github.com/awslabs/aws-lambda-web-adapter#readme.
  EOT
  type        = number
}

variable "dist_dir" {
  description = "Directory produced by scripts/build.sh (bootstrap + skills/)."
  type        = string
  default     = "../dist"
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

variable "log_retention_days" {
  description = "CloudWatch log retention in days."
  type        = number
  default     = 14
}

variable "allowed_hosts" {
  description = <<-EOT
    Value of MCP_ALLOWED_HOSTS: Host headers the MCP transport accepts.
    "*" accepts any host (the Function URL hostname is only known after the
    function exists, and the bearer token is the access control). After the
    first apply you can pin it to the Function URL host, e.g.
    "abc123.lambda-url.eu-west-1.on.aws".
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
