# Connect a client

Two ways to prove who you are. The API Gateway authorizer checks either one before the server
sees the request:

```mermaid
flowchart TD
    c["MCP client"] --> q{"How does the client authenticate?"}
    q -->|"static token<br/>(header in .mcp.json)"| t["Authorization: Bearer ${SKILLS_MCP_TOKEN}<br/>on every request"]
    q -->|"Entra ID<br/>(oauth block, no header)"| l["First 401 starts a browser login;<br/>the client then sends and refreshes<br/>its own access token"]
    t --> g["API Gateway authorizer:<br/>token matches the static token"]
    l --> g2["API Gateway authorizer:<br/>valid Entra token with the required role"]
    g --> ok["skills/list, skills/get, resources/read"]
    g2 --> ok
```

## With the static token

To connect Claude Code (or any client that reads `.mcp.json`) to the server, put this file at
the root of the project. Replace the URL with `terraform output -raw mcp_endpoint`, and change
or remove `?skills=` to choose which skills the project sees:

```json
{
  "mcpServers": {
    "skills": {
      "type": "http",
      "url": "https://<api-id>.execute-api.<region>.amazonaws.com/v1/mcp?skills=git-*,aws-*,!aws-legacy",
      "headers": {
        "Authorization": "Bearer ${SKILLS_MCP_TOKEN}"
      }
    }
  }
}
```

`${SKILLS_MCP_TOKEN}` is expanded from the environment when the client starts, so the file can
be committed without the token. Each user sets it once:

```bash
export SKILLS_MCP_TOKEN=$(aws secretsmanager get-secret-value --secret-id "$(terraform -chdir=terraform output -raw bearer_token_secret)" --query SecretString --output text)
```

This needs `secretsmanager:GetSecretValue` on the secret and access to the Terraform state. Add
`--region` if your AWS CLI default is not the region of the deployment.

## With Entra ID

Set up the login first: see [Entra ID](../operations/entra-id.md).

Add the server with the client app ID and the callback port of the redirect URI:

```bash
claude mcp add --transport http --client-id <client app id> --callback-port 33418 skills "$URL"
```

Or, in `.mcp.json`, without a token header. A `?skills=` filter on the URL still works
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
      "url": "https://<api-id>.execute-api.<region>.amazonaws.com/v1/mcp",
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

Claude Code opens the browser for the Entra login on first use. After a failed login attempt,
it can keep the old OAuth endpoints for the same server name. Re-add the server under a new name
to test metadata changes
([fact](../../facts/claude-code/claude-code-caches-oauth-endpoints-per-server-name.md)).

The metadata lists `offline_access`, so the client gets a refresh token and renews the access
token without a browser login
([fact](../../facts/entra-id/entra-issues-refresh-token-only-with-offline-access.md)).
A client logged in before the server advertised `offline_access` holds no refresh token: it logs
in once more when its access token expires. A Conditional Access sign-in frequency policy can
still force a new login; the server cannot change that.
