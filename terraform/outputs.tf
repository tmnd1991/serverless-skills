output "function_url" {
  description = "Base Function URL. The MCP endpoint is <function_url>mcp."
  value       = aws_lambda_function_url.server.function_url
}

output "mcp_endpoint" {
  description = "Full MCP endpoint URL."
  value       = "${trimsuffix(aws_lambda_function_url.server.function_url, "/")}/mcp"
}

output "bearer_token" {
  description = "Bearer token for the Authorization header (null with Entra ID). Read with: terraform output -raw bearer_token"
  value       = one(random_password.bearer[*].result)
  sensitive   = true
}

output "function_name" {
  value = aws_lambda_function.server.function_name
}

output "lwa_layer_arn" {
  value = local.lwa_layer_arn
}

output "skills_s3_uri" {
  description = "S3 mode: where scripts/publish-skills.sh uploads the skills tarball (null when bundled)."
  value       = local.skills_s3 ? "s3://${local.skills_bucket}/${var.skills_key}" : null
}
