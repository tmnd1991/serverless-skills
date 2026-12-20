---
name: The Lambda Function URL renames the WWW-Authenticate response header to x-amzn-Remapped-www-authenticate
description: Explains why MCP clients never see the resource_metadata hint and fall back to /.well-known discovery.
type: gotcha
verified: 2026-11-29
---

## The fact

Behind a Lambda Function URL (`BUFFERED`, auth `NONE`, Lambda Web Adapter), the server's
`WWW-Authenticate` response header reaches the client as `x-amzn-Remapped-www-authenticate`.
Clients get no `WWW-Authenticate` header at all, so:

- the `401` hint `resource_metadata="<base>/.well-known/oauth-protected-resource/mcp"` is not seen;
- the `403` `error="insufficient_scope"` is not seen.

MCP clients then discover the login through the `/.well-known` URLs. VS Code logs
`Could not fetch resource metadata` and then `Discovered authorization server metadata at
<base>/.well-known/oauth-authorization-server`. The Claude Code and VS Code logins still complete.

The deployment no longer uses a Function URL: an API Gateway HTTP API replaced it, so this describes the earlier setup and explains why clients today find the login through `/.well-known`. The gateway does not remap `WWW-Authenticate` but sends no `resource_metadata`: see [api-gateway-jwt-authorizer-401-sends-www-authenticate-without-resource-metadata.md](api-gateway-jwt-authorizer-401-sends-www-authenticate-without-resource-metadata.md).

## Why it matters

Debugging a `401` from the deployed function by its `WWW-Authenticate` header finds nothing.
Local runs (`cargo run`) and the integration tests do see the header, so they cannot show this.

## How this was verified

2026-11-29, against the deployed function:

```bash
curl -s -o /dev/null -D - -X POST "${URL}mcp?skills=lab-*" | grep -i "^HTTP\|www-auth"
```

returned `HTTP/1.1 401 Unauthorized` and
`x-amzn-Remapped-www-authenticate: Bearer resource_metadata="https://<url-id>.lambda-url.eu-west-1.on.aws/.well-known/oauth-protected-resource/mcp"`,
with no `WWW-Authenticate` header. The VS Code MCP log lines above come from
`~/Library/Application Support/Code/logs/<session>/window1/mcpServer.workspace-dot-mcp.0.skills.log`.
