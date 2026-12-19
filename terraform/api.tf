# --- API Gateway ------------------------------------------------------------------
# A REST API in front of the server Lambda. /mcp goes through a Lambda authorizer
# (static bearer token or Entra ID token with the required role); the other routes,
# the OAuth login included, are open. The Function URL is gone: the only way in is
# this API. On its default execute-api URL the stage name is a path prefix of every URL
# (MCP_BASE_PATH tells the server). With domain_name set, a custom domain maps the stage
# to the root: no prefix, and the default endpoint can be switched off.

locals {
  custom_domain = var.domain_name != null
  api_host      = local.custom_domain ? var.domain_name : "${aws_api_gateway_rest_api.mcp.id}.execute-api.${var.region}.amazonaws.com"
  api_base_path = local.custom_domain ? "" : "/${var.api_stage_name}"
  api_base_url  = "https://${local.api_host}${local.api_base_path}"
}

resource "aws_api_gateway_rest_api" "mcp" {
  name        = var.function_name
  description = "MCP server for Agent Skills."
  # "*/*": the /bundle tarballs are binary, and Lambda Web Adapter base64-encodes them. The
  # gateway decodes the answer only for a listed media type, and encodes request bodies in
  # the same way for the adapter, which decodes them.
  binary_media_types = ["*/*"]
  # Behind a custom domain, only that domain reaches the API.
  disable_execute_api_endpoint = local.custom_domain && var.disable_default_api_endpoint

  endpoint_configuration {
    types = ["REGIONAL"]
  }
}

resource "aws_api_gateway_authorizer" "mcp" {
  name                             = "${var.function_name}-authorizer"
  rest_api_id                      = aws_api_gateway_rest_api.mcp.id
  type                             = "REQUEST"
  authorizer_uri                   = aws_lambda_function.authorizer.invoke_arn
  identity_source                  = "method.request.header.Authorization"
  authorizer_result_ttl_in_seconds = var.authorizer_cache_ttl_secs
}

# /mcp: authorized.
resource "aws_api_gateway_resource" "mcp" {
  rest_api_id = aws_api_gateway_rest_api.mcp.id
  parent_id   = aws_api_gateway_rest_api.mcp.root_resource_id
  path_part   = "mcp"
}

resource "aws_api_gateway_method" "mcp" {
  rest_api_id   = aws_api_gateway_rest_api.mcp.id
  resource_id   = aws_api_gateway_resource.mcp.id
  http_method   = "ANY"
  authorization = "CUSTOM"
  authorizer_id = aws_api_gateway_authorizer.mcp.id
}

resource "aws_api_gateway_integration" "mcp" {
  rest_api_id             = aws_api_gateway_rest_api.mcp.id
  resource_id             = aws_api_gateway_resource.mcp.id
  http_method             = aws_api_gateway_method.mcp.http_method
  type                    = "AWS_PROXY"
  integration_http_method = "POST"
  uri                     = aws_lambda_function.server.invoke_arn
}

# Everything else: /healthz, /version, /bundle/*, /.well-known/*, /oauth/*. Open on purpose.
resource "aws_api_gateway_resource" "open" {
  rest_api_id = aws_api_gateway_rest_api.mcp.id
  parent_id   = aws_api_gateway_rest_api.mcp.root_resource_id
  path_part   = "{proxy+}"
}

resource "aws_api_gateway_method" "open" {
  rest_api_id   = aws_api_gateway_rest_api.mcp.id
  resource_id   = aws_api_gateway_resource.open.id
  http_method   = "ANY"
  authorization = "NONE"
}

resource "aws_api_gateway_integration" "open" {
  rest_api_id             = aws_api_gateway_rest_api.mcp.id
  resource_id             = aws_api_gateway_resource.open.id
  http_method             = aws_api_gateway_method.open.http_method
  type                    = "AWS_PROXY"
  integration_http_method = "POST"
  uri                     = aws_lambda_function.server.invoke_arn
}

# MCP clients log in again on a 401 that points to the Protected Resource Metadata.
resource "aws_api_gateway_gateway_response" "unauthorized" {
  rest_api_id   = aws_api_gateway_rest_api.mcp.id
  response_type = "UNAUTHORIZED"
  status_code   = "401"
  response_parameters = {
    "gatewayresponse.header.WWW-Authenticate" = "'Bearer resource_metadata=\"${local.api_base_url}/.well-known/oauth-protected-resource/mcp\"'"
  }
  response_templates = {
    "application/json" = "{\"message\":\"unauthorized\"}"
  }
}

# A valid token without the required role.
resource "aws_api_gateway_gateway_response" "access_denied" {
  rest_api_id   = aws_api_gateway_rest_api.mcp.id
  response_type = "ACCESS_DENIED"
  status_code   = "403"
  response_parameters = {
    "gatewayresponse.header.WWW-Authenticate" = "'Bearer error=\"insufficient_scope\"'"
  }
  response_templates = {
    "application/json" = "{\"message\":\"forbidden\"}"
  }
}

resource "aws_api_gateway_deployment" "mcp" {
  rest_api_id = aws_api_gateway_rest_api.mcp.id

  # A new deployment whenever the API definition changes.
  triggers = {
    redeploy = sha1(jsonencode([
      aws_api_gateway_rest_api.mcp.binary_media_types,
      aws_api_gateway_authorizer.mcp,
      aws_api_gateway_resource.mcp,
      aws_api_gateway_method.mcp,
      aws_api_gateway_integration.mcp,
      aws_api_gateway_resource.open,
      aws_api_gateway_method.open,
      aws_api_gateway_integration.open,
      aws_api_gateway_gateway_response.unauthorized,
      aws_api_gateway_gateway_response.access_denied,
    ]))
  }

  lifecycle {
    create_before_destroy = true
  }
}

resource "aws_api_gateway_stage" "mcp" {
  rest_api_id   = aws_api_gateway_rest_api.mcp.id
  deployment_id = aws_api_gateway_deployment.mcp.id
  stage_name    = var.api_stage_name
}

resource "aws_api_gateway_method_settings" "all" {
  rest_api_id = aws_api_gateway_rest_api.mcp.id
  stage_name  = aws_api_gateway_stage.mcp.stage_name
  method_path = "*/*"

  settings {
    throttling_rate_limit  = var.api_rate_limit
    throttling_burst_limit = var.api_burst_limit
  }
}

# --- Custom domain (optional) --------------------------------------------------------
# Regional domain with an ACM certificate from this region. The DNS record is created only
# with route53_zone_id; otherwise point a CNAME or alias at the custom_domain_target output.

resource "aws_api_gateway_domain_name" "custom" {
  count                    = local.custom_domain ? 1 : 0
  domain_name              = var.domain_name
  regional_certificate_arn = var.certificate_arn
  security_policy          = "TLS_1_2"

  endpoint_configuration {
    types = ["REGIONAL"]
  }
}

resource "aws_api_gateway_base_path_mapping" "custom" {
  count       = local.custom_domain ? 1 : 0
  api_id      = aws_api_gateway_rest_api.mcp.id
  stage_name  = aws_api_gateway_stage.mcp.stage_name
  domain_name = aws_api_gateway_domain_name.custom[0].domain_name
}

resource "aws_route53_record" "custom" {
  count   = local.custom_domain && var.route53_zone_id != null ? 1 : 0
  zone_id = var.route53_zone_id
  name    = var.domain_name
  type    = "A"

  alias {
    name                   = aws_api_gateway_domain_name.custom[0].regional_domain_name
    zone_id                = aws_api_gateway_domain_name.custom[0].regional_zone_id
    evaluate_target_health = false
  }
}

resource "aws_lambda_permission" "api_invokes_server" {
  statement_id  = "AllowApiGatewayInvoke"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.server.function_name
  principal     = "apigateway.amazonaws.com"
  source_arn    = "${aws_api_gateway_rest_api.mcp.execution_arn}/*/*"
}

# --- Authorizer function ------------------------------------------------------------
# The same zip, run as the authorizer binary through lambda/bootstrap. It reads only the
# bearer token secret and has no Lambda Web Adapter layer.

resource "aws_cloudwatch_log_group" "authorizer" {
  name              = "/aws/lambda/${var.function_name}-authorizer"
  retention_in_days = var.log_retention_days
}

resource "aws_iam_role" "authorizer" {
  name               = "${var.function_name}-authorizer-role"
  assume_role_policy = data.aws_iam_policy_document.assume.json
}

resource "aws_iam_role_policy_attachment" "authorizer_basic" {
  role       = aws_iam_role.authorizer.name
  policy_arn = "arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole"
}

data "aws_iam_policy_document" "authorizer_secrets_read" {
  statement {
    actions   = ["secretsmanager:GetSecretValue"]
    resources = [aws_secretsmanager_secret.bearer.arn]
  }
}

resource "aws_iam_role_policy" "authorizer_secrets_read" {
  name   = "secrets-read"
  role   = aws_iam_role.authorizer.id
  policy = data.aws_iam_policy_document.authorizer_secrets_read.json
}

resource "aws_lambda_function" "authorizer" {
  function_name    = "${var.function_name}-authorizer"
  role             = aws_iam_role.authorizer.arn
  runtime          = "provided.al2023"
  architectures    = ["arm64"]
  handler          = "bootstrap"
  filename         = data.archive_file.lambda.output_path
  source_code_hash = data.archive_file.lambda.output_base64sha256
  memory_size      = 128
  # Covers the secret read (2 s) and a JWKS fetch (5 s) on a cold start.
  timeout = 10

  environment {
    variables = merge(local.entra_env, {
      LAMBDA_BINARY                   = "authorizer"
      MCP_BEARER_TOKEN_SECRET_ARN     = aws_secretsmanager_secret.bearer.arn
      MCP_BEARER_TOKEN_SECRET_VERSION = aws_secretsmanager_secret_version.bearer.version_id
      RUST_LOG                        = var.log_level
    })
  }

  logging_config {
    log_format = "Text"
    log_group  = aws_cloudwatch_log_group.authorizer.name
  }

  depends_on = [
    aws_iam_role_policy_attachment.authorizer_basic,
    aws_iam_role_policy.authorizer_secrets_read,
    aws_cloudwatch_log_group.authorizer,
  ]
}

resource "aws_lambda_permission" "api_invokes_authorizer" {
  statement_id  = "AllowApiGatewayAuthorize"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.authorizer.function_name
  principal     = "apigateway.amazonaws.com"
  source_arn    = "${aws_api_gateway_rest_api.mcp.execution_arn}/authorizers/${aws_api_gateway_authorizer.mcp.id}"
}
