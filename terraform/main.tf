data "aws_caller_identity" "current" {}

locals {
  lwa_layer_arn = "arn:aws:lambda:${var.region}:753240598075:layer:LambdaAdapterLayerArm64:${var.lwa_layer_version}"
  skills_s3     = var.skills_source == "s3"
  skills_bucket = coalesce(var.skills_bucket, "${var.function_name}-skills-${data.aws_caller_identity.current.account_id}")
  # Every *.tar.gz under skills_prefix, listed by the server. Else one tarball
  # per skill set in skills_keys, else the single skills_key.
  skills_discover   = var.skills_prefix != null
  skills_multi      = length(var.skills_keys) > 0
  skills_keys       = local.skills_multi ? var.skills_keys : [var.skills_key]
  skills_uris       = [for key in local.skills_keys : "s3://${local.skills_bucket}/${key}"]
  skills_prefix_uri = local.skills_discover ? "s3://${local.skills_bucket}/${var.skills_prefix}" : null
  skills_uri_env = (
    local.skills_discover ? { SKILLS_S3_PREFIX = local.skills_prefix_uri } :
    local.skills_multi ? { SKILLS_S3_URIS = join(",", local.skills_uris) } :
    { SKILLS_S3_URI = local.skills_uris[0] }
  )
  skills_s3_env = merge(local.skills_uri_env, {
    SKILLS_REFRESH_SECS    = tostring(var.skills_refresh_secs)
    SKILLS_REFRESH_WAIT_MS = tostring(var.skills_refresh_wait_ms)
    # Leaves 2 s of the Lambda timeout for lambda/bootstrap to read the secrets, and
    # 2 s to answer the request that caused the cold start.
    SKILLS_START_TIMEOUT_SECS = tostring(max(1, var.timeout - 4))
  }, var.skills_max_mb == null ? {} : { SKILLS_MAX_MB = tostring(var.skills_max_mb) })
  # Unpacked-size limit, as the server computes it (30% of memory unless overridden).
  skills_limit_mb = coalesce(var.skills_max_mb, floor(var.memory_size * 3 / 10))
  # A refresh holds the old and the new tree in /tmp. The tarball is streamed, not stored.
  ephemeral_storage_mb = local.skills_s3 ? min(10240, max(512, 2 * ceil(local.skills_limit_mb) + 64)) : 512
  skills_env           = local.skills_s3 ? tomap(local.skills_s3_env) : tomap({ SKILLS_DIR = "/var/task/skills" })
  # Only the entra_* variables that are set; the server rejects a partial set.
  entra_env = { for k, v in {
    ENTRA_TENANT_ID     = var.entra_tenant_id
    ENTRA_CLIENT_ID     = var.entra_client_id
    ENTRA_REQUIRED_ROLE = var.entra_required_role
    ENTRA_SCOPE         = var.entra_scope
  } : k => v if v != null }
}

# --- Artifact -----------------------------------------------------------------

check "dist_built" {
  assert {
    condition     = fileexists("${var.dist_dir}/bootstrap") && fileexists("${var.dist_dir}/skills-server")
    error_message = "${var.dist_dir}/bootstrap or ${var.dist_dir}/skills-server not found: run scripts/build.sh first."
  }
}

data "archive_file" "lambda" {
  type        = "zip"
  source_dir  = var.dist_dir
  output_path = "${path.module}/build/${var.function_name}.zip"
}

# --- Secrets --------------------------------------------------------------------
# The values exist only in Secrets Manager: ephemeral resources and write-only
# arguments never reach the state or a plan file. Each run generates new values,
# but they are stored only when a secret version is created. To rotate, replace
# the version: terraform apply -replace=aws_secretsmanager_secret_version.bearer
# lambda/bootstrap reads only alphanumeric values. terraform/bootstrap/main.tf
# repeats the secret names.

ephemeral "random_password" "bearer" {
  length  = 48
  special = false
}

resource "aws_secretsmanager_secret" "bearer" {
  name                    = "${var.function_name}/bearer-token"
  description             = "Static bearer token of /mcp."
  recovery_window_in_days = 0 # a new value is as good as the old one
}

resource "aws_secretsmanager_secret_version" "bearer" {
  secret_id                = aws_secretsmanager_secret.bearer.id
  secret_string_wo         = ephemeral.random_password.bearer.result
  secret_string_wo_version = 1
}

# HMAC key that signs the /bundle download URLs.
ephemeral "random_password" "bundle_key" {
  length  = 48
  special = false
}

resource "aws_secretsmanager_secret" "bundle_key" {
  name                    = "${var.function_name}/bundle-signing-key"
  description             = "HMAC key that signs the /bundle download URLs."
  recovery_window_in_days = 0
}

resource "aws_secretsmanager_secret_version" "bundle_key" {
  secret_id                = aws_secretsmanager_secret.bundle_key.id
  secret_string_wo         = ephemeral.random_password.bundle_key.result
  secret_string_wo_version = 1
}

# --- IAM ------------------------------------------------------------------------

data "aws_iam_policy_document" "assume" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["lambda.amazonaws.com"]
    }
  }
}

resource "aws_iam_role" "lambda" {
  name               = "${var.function_name}-role"
  assume_role_policy = data.aws_iam_policy_document.assume.json
}

resource "aws_iam_role_policy_attachment" "basic" {
  role       = aws_iam_role.lambda.name
  policy_arn = "arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole"
}

data "aws_iam_policy_document" "secrets_read" {
  statement {
    actions = ["secretsmanager:GetSecretValue"]
    resources = [
      aws_secretsmanager_secret.bearer.arn,
      aws_secretsmanager_secret.bundle_key.arn,
    ]
  }
}

resource "aws_iam_role_policy" "secrets_read" {
  name   = "secrets-read"
  role   = aws_iam_role.lambda.id
  policy = data.aws_iam_policy_document.secrets_read.json
}

# --- Skills bucket (skills_source = "s3") ---------------------------------------

resource "aws_s3_bucket" "skills" {
  count  = local.skills_s3 ? 1 : 0
  bucket = local.skills_bucket
}

resource "aws_s3_bucket_versioning" "skills" {
  count  = local.skills_s3 ? 1 : 0
  bucket = aws_s3_bucket.skills[0].id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_public_access_block" "skills" {
  count                   = local.skills_s3 ? 1 : 0
  bucket                  = aws_s3_bucket.skills[0].id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

data "aws_iam_policy_document" "skills_read" {
  count = local.skills_s3 ? 1 : 0
  statement {
    actions = ["s3:GetObject"]
    resources = local.skills_discover ? ["${aws_s3_bucket.skills[0].arn}/${var.skills_prefix}*"] : [
      for key in local.skills_keys : "${aws_s3_bucket.skills[0].arn}/${key}"
    ]
  }
  # The server lists exactly the prefix, one level deep.
  dynamic "statement" {
    for_each = local.skills_discover ? [1] : []
    content {
      actions   = ["s3:ListBucket"]
      resources = [aws_s3_bucket.skills[0].arn]
      condition {
        test     = "StringEquals"
        variable = "s3:prefix"
        values   = [var.skills_prefix]
      }
    }
  }
}

resource "aws_iam_role_policy" "skills_read" {
  count  = local.skills_s3 ? 1 : 0
  name   = "skills-read"
  role   = aws_iam_role.lambda.id
  policy = data.aws_iam_policy_document.skills_read[0].json
}

# --- Logs -----------------------------------------------------------------------

resource "aws_cloudwatch_log_group" "lambda" {
  name              = "/aws/lambda/${var.function_name}"
  retention_in_days = var.log_retention_days
}

# --- Function -------------------------------------------------------------------

resource "aws_lambda_function" "server" {
  function_name                  = var.function_name
  role                           = aws_iam_role.lambda.arn
  runtime                        = "provided.al2023"
  architectures                  = ["arm64"]
  handler                        = "bootstrap"
  filename                       = data.archive_file.lambda.output_path
  source_code_hash               = data.archive_file.lambda.output_base64sha256
  memory_size                    = var.memory_size
  timeout                        = var.timeout
  reserved_concurrent_executions = var.reserved_concurrency
  layers                         = [local.lwa_layer_arn]

  ephemeral_storage {
    size = local.ephemeral_storage_mb
  }

  environment {
    variables = merge(local.skills_env, local.entra_env, {
      # LWA: the app (skills-server) listens on this port; LWA proxies to it.
      AWS_LWA_PORT                 = "8080"
      PORT                         = "8080"
      AWS_LWA_READINESS_CHECK_PATH = "/healthz"
      # lambda/bootstrap reads these versions and exports MCP_BEARER_TOKEN and
      # BUNDLE_SIGNING_KEY. A new version replaces every warm instance.
      MCP_BEARER_TOKEN_SECRET_ARN       = aws_secretsmanager_secret.bearer.arn
      MCP_BEARER_TOKEN_SECRET_VERSION   = aws_secretsmanager_secret_version.bearer.version_id
      BUNDLE_SIGNING_KEY_SECRET_ARN     = aws_secretsmanager_secret.bundle_key.arn
      BUNDLE_SIGNING_KEY_SECRET_VERSION = aws_secretsmanager_secret_version.bundle_key.version_id
      BUNDLE_URL_TTL_SECS               = tostring(var.bundle_url_ttl_secs)
      MCP_ALLOWED_HOSTS                 = var.allowed_hosts
      RUST_LOG                          = var.log_level
    })
  }

  logging_config {
    log_format = "Text"
    log_group  = aws_cloudwatch_log_group.lambda.name
  }

  depends_on = [
    aws_iam_role_policy_attachment.basic,
    aws_iam_role_policy.skills_read,
    aws_iam_role_policy.secrets_read,
    aws_cloudwatch_log_group.lambda,
  ]
}

# --- Function URL ---------------------------------------------------------------

resource "aws_lambda_function_url" "server" {
  function_name      = aws_lambda_function.server.function_name
  authorization_type = "NONE" # protected by the bearer token in the app
  invoke_mode        = "BUFFERED"
}

# Terraform (unlike the console) does not add the resource policy that a public
# Function URL needs. AWS requires both permissions for authorization_type NONE.
resource "aws_lambda_permission" "url_invoke_url" {
  statement_id           = "FunctionURLAllowPublicAccess"
  action                 = "lambda:InvokeFunctionUrl"
  function_name          = aws_lambda_function.server.function_name
  principal              = "*"
  function_url_auth_type = "NONE"
}

resource "aws_lambda_permission" "url_invoke_function" {
  statement_id             = "FunctionURLAllowInvokeAction"
  action                   = "lambda:InvokeFunction"
  function_name            = aws_lambda_function.server.function_name
  principal                = "*"
  invoked_via_function_url = true
}
