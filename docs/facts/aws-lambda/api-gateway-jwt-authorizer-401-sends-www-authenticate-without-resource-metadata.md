---
name: The API Gateway JWT authorizer answers 401 with a bare WWW-Authenticate and 404 for unlisted paths
description: What clients see from the gateway in front of /mcp, and why they still find the login through /.well-known.
type: gotcha
verified: 2026-12-20
---

## The fact

The HTTP API's JWT authorizer writes the `401` itself. The Lambda is not invoked.

- No token: `401`, `www-authenticate: Bearer`, body `{"message":"Unauthorized"}`.
- Malformed token: `401`, `www-authenticate: Bearer scope="skills.read" error="invalid_token" error_description="..."`, same body.
- Neither carries `resource_metadata`. The header is not remapped, unlike behind the former Function URL.
- A path with no route: `404`, `{"message":"Not Found"}`, from the gateway.
- An unsigned `GET /bundle/<name>` reaches the app and gets an empty `403`.

Claude Code, Copilot CLI and VS Code Copilot still log in, because they discover the login through
`/.well-known/oauth-protected-resource`.

## Why it matters

A `401` on `/mcp` is the gateway's, not the app's. The app log shows nothing for it. The `403` for a
missing scope was not reproduced here: it needs a valid token without the scope.

## How this was verified

2026-12-20, against the deployed API, without a token:

```bash
curl -s -D - -X POST "$API/mcp"
curl -s -D - -X POST "$API/mcp" -H "Authorization: Bearer abc.def.ghi"
curl -s -D - "$API/nope"
```

A signed `/bundle` download was done by hand and worked. Its headers were not captured.
