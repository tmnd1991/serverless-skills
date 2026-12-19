output "api_url" {
  description = "Base URL of the API with a trailing slash: the custom domain, or the default URL with the stage. The MCP endpoint is <api_url>mcp."
  value       = "${local.api_base_url}/"
}

output "custom_domain_target" {
  description = "With domain_name: the regional domain name to point a CNAME or alias record at (null otherwise, and unneeded with route53_zone_id)."
  value       = local.custom_domain ? aws_api_gateway_domain_name.custom[0].regional_domain_name : null
}

output "mcp_endpoint" {
  description = "Full MCP endpoint URL."
  value       = "${local.api_base_url}/mcp"
}

output "bearer_token_secret" {
  description = "Secrets Manager name of the bearer token for the Authorization header. Read the token with: aws secretsmanager get-secret-value --secret-id <name> --query SecretString --output text"
  value       = aws_secretsmanager_secret.bearer.name
}

output "function_name" {
  value = aws_lambda_function.server.function_name
}

output "authorizer_function_name" {
  value = aws_lambda_function.authorizer.function_name
}

output "lwa_layer_arn" {
  value = local.lwa_layer_arn
}

output "skills_s3_uri" {
  description = "S3 mode: where to upload the skills tarball, the first one with skills_keys (null when bundled or with skills_prefix)."
  value       = local.skills_s3 && !local.skills_discover ? local.skills_uris[0] : null
}

output "skills_s3_uris" {
  description = "S3 mode: where to upload each skills tarball (null when bundled or with skills_prefix)."
  value       = local.skills_s3 && !local.skills_discover ? local.skills_uris : null
}

output "skills_s3_prefix" {
  description = "S3 mode with skills_prefix: upload each skill set as <this><name>.tar.gz (null otherwise)."
  value       = local.skills_s3 ? local.skills_prefix_uri : null
}
