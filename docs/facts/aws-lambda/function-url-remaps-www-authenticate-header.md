---
name: The Lambda Function URL renames the WWW-Authenticate response header to x-amzn-Remapped-www-authenticate
description: Explains why MCP clients never see the resource_metadata hint and fall back to /.well-known discovery.
type: gotcha
verified: 2026-11-29
---

> Since 2026-12-19 the deployment uses an API Gateway REST API (ADR 0008), not a Function URL. This
> fact describes the Function URL only. Whether API Gateway passes `WWW-Authenticate` on its
> `401` gateway response is still to be checked on a deployment (ARCHITECTURE R13).

## The fact

Behind a Lambda Function URL (`BUFFERED`, auth `NONE`, Lambda Web Adapter), the server's
`WWW-Authenticate` response header reaches the client as `x-amzn-Remapped-www-authenticate`.
Clients get no `WWW-Authenticate` header at all, so:

- the `401` hint `resource_metadata="<base>/.well-known/oauth-protected-resource/mcp"` is not seen;
- the `403` `error="insufficient_scope"` is not seen.

MCP clients then discover the login through the `/.well-known` URLs. VS Code logs
`Could not fetch resource metadata` and then `Discovered authorization server metadata at
<base>/.well-known/oauth-authorization-server`. The Claude Code and VS Code logins still complete.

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
