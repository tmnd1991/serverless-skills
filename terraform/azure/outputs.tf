output "function_url" {
  description = "Base URL of the function app. The MCP endpoint is <function_url>mcp."
  value       = "https://${azurerm_function_app_flex_consumption.server.default_hostname}/"
}

output "mcp_endpoint" {
  description = "Full MCP endpoint URL."
  value       = "https://${azurerm_function_app_flex_consumption.server.default_hostname}/mcp"
}

output "resource_group" {
  value = azurerm_resource_group.main.name
}

output "function_app_name" {
  value = azurerm_function_app_flex_consumption.server.name
}

output "package_zip" {
  description = "Zip package that scripts/deploy.sh azure uploads."
  value       = abspath(data.archive_file.package.output_path)
}

output "entra_scopes" {
  description = "Scopes an MCP client requests to call the server."
  value       = local.entra_scopes
}

output "skills_blob_url" {
  description = "Blob mode: where to upload the skills tarball (null when bundled)."
  value       = local.skills_blob ? local.skills_env["SKILLS_BLOB_URL"] : null
}
