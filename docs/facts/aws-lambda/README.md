# AWS Lambda

Verified behaviour of AWS Lambda and its Function URL as the host of the serverless-skills.

Belongs here: how the Function URL, the Lambda Web Adapter or the runtime change requests and responses, what the runtime image contains, and who can read the secrets of the function.
Does not belong here: MCP client behaviour (`../claude-code/`), Entra ID behaviour (`../entra-id/`), deploy steps (`../../documents/operations/deploy.md`).

## Notes

- [api-gateway-jwt-authorizer-401-sends-www-authenticate-without-resource-metadata.md](api-gateway-jwt-authorizer-401-sends-www-authenticate-without-resource-metadata.md) — what clients see on `/mcp` before login
- [function-url-remaps-www-authenticate-header.md](function-url-remaps-www-authenticate-header.md) — why clients never saw `resource_metadata` or `insufficient_scope` behind the former Function URL
- [readonlyaccess-policy-can-read-ssm-securestring-parameters.md](readonlyaccess-policy-can-read-ssm-securestring-parameters.md) — SSM or Secrets Manager
- [provided-al2023-image-has-curl-with-aws-sigv4.md](provided-al2023-image-has-curl-with-aws-sigv4.md) — signed AWS calls without an SDK
- [lambda-sandbox-has-no-dev-fd.md](lambda-sandbox-has-no-dev-fd.md) — a script works in the Docker image but not on Lambda
