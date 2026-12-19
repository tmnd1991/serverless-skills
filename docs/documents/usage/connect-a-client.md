# Connect a client

The server has no static token. Every client logs in through Entra ID, and the API Gateway JWT
authorizer checks the token. Your administrator must assign you to the enterprise application
([Entra ID](../operations/entra-id.md)); without that, the login fails. Replace the URL below with
`terraform output -raw mcp_endpoint`.

## With Entra ID

Add the server with the client app ID and the callback port of the redirect URI:

```bash
claude mcp add --transport http --client-id <client app id> --callback-port 33418 skills "$URL"
```

Or, in `.mcp.json`, with no `headers` and no token. A `?skills=` filter on the URL still works
([fact](../../facts/claude-code/claude-code-mcp-json-oauth-block-completes-entra-login.md)).
Claude Code reads `oauth`. VS Code GitHub Copilot also reads `oauth`, but marks it deprecated and
suggests `oauthClientId` and `auth.redirectPort`
([fact](../../facts/github-copilot/copilot-mcp-json-deprecates-oauth-block.md)). Set both, so one
file works in both clients:

```json
{
  "mcpServers": {
    "skills": {
      "type": "http",
      "url": "https://<api-id>.execute-api.<region>.amazonaws.com/mcp",
      "oauth": {
        "clientId": "<client app id>",
        "callbackPort": 33418
      },
      "oauthClientId": "<client app id>",
      "auth": {
        "redirectPort": 33418
      }
    }
  }
}
```

Claude Code opens the browser for the Entra login on first use. The gateway answers a call
without a token with `401`; the client finds the login through `/.well-known/oauth-protected-resource`. After a failed login attempt,
it can keep the old OAuth endpoints for the same server name. Re-add the server under a new name
to test metadata changes
([fact](../../facts/claude-code/claude-code-caches-oauth-endpoints-per-server-name.md)).

The metadata lists `offline_access`, so the client gets a refresh token and renews the access
token without a browser login
([fact](../../facts/entra-id/entra-issues-refresh-token-only-with-offline-access.md)).
A client logged in before the server advertised `offline_access` holds no refresh token: it logs
in once more when its access token expires. A Conditional Access sign-in frequency policy can
still force a new login; the server cannot change that.
