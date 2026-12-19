# --- API Gateway ------------------------------------------------------------------
# An HTTP API in front of the server Lambda. Its native JWT authorizer checks the Entra ID
# token of every /mcp call (signature, iss, aud, exp, nbf) and requires one of the scopes in
# the scp claim, before the Lambda runs. The other routes, the OAuth login included, are
# open. There is no $default route: a path that is not listed gets 404 from the gateway and
# never reaches the Lambda. The only way in is this API, because the Lambda has no Function URL.
# On the $default stage the URLs have no path prefix. A custom domain is optional.

locals {
  custom_domain = var.domain_name != null
  api_host      = local.custom_domain ? var.domain_name : "${aws_apigatewayv2_api.mcp.id}.execute-api.${var.region}.amazonaws.com"
  api_base_url  = "https://${local.api_host}"

  # Entra puts the short name ("skills.read") in scp, not "api://<client id>/skills.read".
  mcp_scopes = [
    for scope in split(" ", var.entra_scope) :
    element(split("/", scope), length(split("/", scope)) - 1)
    if scope != "" && !contains(["offline_access", "openid", "profile", "email"], scope)
  ]

  # Routes without an authorizer: all of them are served by the same Lambda.
  open_routes = [
    "GET /bundle/{name}",
    "GET /.well-known/{proxy+}",
    "GET /oauth/authorize",
    "POST /oauth/token",
    "GET /healthz",
    "GET /version",
  ]
}

resource "aws_apigatewayv2_api" "mcp" {
  name          = var.function_name
  description   = "MCP server for Agent Skills."
  protocol_type = "HTTP"
  # Behind a custom domain, only that domain reaches the API.
  disable_execute_api_endpoint = local.custom_domain && var.disable_default_api_endpoint
}

resource "aws_apigatewayv2_stage" "default" {
  api_id      = aws_apigatewayv2_api.mcp.id
  name        = "$default"
  auto_deploy = true

  default_route_settings {
    throttling_rate_limit  = var.api_rate_limit
    throttling_burst_limit = var.api_burst_limit
  }
}

resource "aws_apigatewayv2_integration" "server" {
  api_id                 = aws_apigatewayv2_api.mcp.id
  integration_type       = "AWS_PROXY"
  integration_method     = "POST"
  integration_uri        = aws_lambda_function.server.invoke_arn
  payload_format_version = "2.0"
  # The HTTP API limit is 30 s.
  timeout_milliseconds = min(30000, var.timeout * 1000)
}

resource "aws_apigatewayv2_authorizer" "entra" {
  api_id           = aws_apigatewayv2_api.mcp.id
  name             = "${var.function_name}-entra"
  authorizer_type  = "JWT"
  identity_sources = ["$request.header.Authorization"]

  jwt_configuration {
    issuer   = "https://login.microsoftonline.com/${var.entra_tenant_id}/v2.0"
    audience = [var.entra_client_id]
  }
}

# /mcp: valid token with one of the scopes, else 401 or 403 from the gateway.
resource "aws_apigatewayv2_route" "mcp" {
  api_id               = aws_apigatewayv2_api.mcp.id
  route_key            = "ANY /mcp"
  target               = "integrations/${aws_apigatewayv2_integration.server.id}"
  authorization_type   = "JWT"
  authorizer_id        = aws_apigatewayv2_authorizer.entra.id
  authorization_scopes = local.mcp_scopes

  lifecycle {
    precondition {
      condition     = length(local.mcp_scopes) > 0
      error_message = "entra_scope holds no scope for the JWT authorizer: set e.g. \"api://<client id>/skills.read\"."
    }
  }
}

# /bundle, /.well-known, /oauth, /healthz and /version: open on purpose.
resource "aws_apigatewayv2_route" "open" {
  for_each           = toset(local.open_routes)
  api_id             = aws_apigatewayv2_api.mcp.id
  route_key          = each.value
  target             = "integrations/${aws_apigatewayv2_integration.server.id}"
  authorization_type = "NONE"
}

resource "aws_lambda_permission" "api_invokes_server" {
  statement_id  = "AllowApiGatewayInvoke"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.server.function_name
  principal     = "apigateway.amazonaws.com"
  source_arn    = "${aws_apigatewayv2_api.mcp.execution_arn}/*/*"
}

# --- Custom domain (optional) --------------------------------------------------------
# Regional domain with an ACM certificate from this region. The DNS record is created only
# with route53_zone_id; otherwise point a CNAME or alias at the custom_domain_target output.

resource "aws_apigatewayv2_domain_name" "custom" {
  count       = local.custom_domain ? 1 : 0
  domain_name = var.domain_name

  domain_name_configuration {
    certificate_arn = var.certificate_arn
    endpoint_type   = "REGIONAL"
    security_policy = "TLS_1_2"
  }
}

resource "aws_apigatewayv2_api_mapping" "custom" {
  count       = local.custom_domain ? 1 : 0
  api_id      = aws_apigatewayv2_api.mcp.id
  domain_name = aws_apigatewayv2_domain_name.custom[0].id
  stage       = aws_apigatewayv2_stage.default.id
}

resource "aws_route53_record" "custom" {
  count   = local.custom_domain && var.route53_zone_id != null ? 1 : 0
  zone_id = var.route53_zone_id
  name    = var.domain_name
  type    = "A"

  alias {
    name                   = aws_apigatewayv2_domain_name.custom[0].domain_name_configuration[0].target_domain_name
    zone_id                = aws_apigatewayv2_domain_name.custom[0].domain_name_configuration[0].hosted_zone_id
    evaluate_target_health = false
  }
}
