# Entra ID

`/mcp` can also accept Entra ID access tokens. Users then log in from the MCP client, and only
users who hold a configured app role get in. The static token keeps working when it is set.

MCP clients cannot log in to Entra directly, so the server advertises itself as the OAuth
authorization server and forwards the login to Entra without the `resource` parameter. See
[ADR 0001](../architecture/adr/0001-entra-id-auth-via-oauth-pass-through.md) and the
facts in [docs/facts/entra-id/](../../facts/entra-id/README.md) and
[docs/facts/claude-code/](../../facts/claude-code/README.md).

```mermaid
sequenceDiagram
    participant C as Claude Code
    participant G as API Gateway
    participant A as Authorizer Lambda
    participant S as skills-server (OAuth routes)
    participant E as Entra ID
    C->>G: POST /mcp (no token)
    G->>A: no Authorization header
    A-->>G: Unauthorized
    G-->>C: 401, resource_metadata=<base>/.well-known/oauth-protected-resource/mcp
    C->>G: GET /.well-known/oauth-protected-resource/mcp
    G->>S: open route
    C->>G: GET /.well-known/oauth-authorization-server
    G->>S: open route
    C->>G: GET /oauth/authorize?...&resource=...
    G->>S: open route
    S-->>C: 302 to Entra authorize URL, without resource
    C->>E: user logs in (browser)
    E-->>C: code on http://localhost:33418/callback
    C->>G: POST /oauth/token (code, resource)
    G->>S: open route
    S->>E: listed fields only, without resource
    E-->>S: access token
    S-->>C: Entra status, Content-Type and body
    C->>G: POST /mcp, Bearer <access token>
    G->>A: Authorization header (answer cached per token)
    A->>E: GET JWKS (first Entra token only, then cached)
    A-->>G: Allow (role checked)
    G->>S: /mcp request with the caller's identity
    S-->>C: 200
```

Where each part lives: the app registration and the role assignments are in Entra (by hand); the
authorizer checks the token and the role; the server only forwards the login.

```mermaid
flowchart LR
    subgraph entra["Entra ID (set up by hand)"]
        reg["API app registration<br/>scope, app role"]
        cli["client app registration<br/>(public client, redirect URIs)"]
        asg["role assignments<br/>(users and groups)"]
    end
    subgraph aws["AWS (Terraform)"]
        vars["entra_* variables"] --> auth["authorizer:<br/>iss, aud, signature, role"]
        vars --> srv["server:<br/>authorize and token URLs, scopes"]
    end
    reg -.->|"client ID = aud,<br/>role name"| vars
    asg -.->|"removing one revokes<br/>access for new tokens"| auth
```

## What `/oauth/token` forwards

- The server accepts only `grant_type` `authorization_code` or `refresh_token`.
- It forwards only `grant_type`, `code`, `code_verifier`, `refresh_token`, `client_id`,
  `redirect_uri` and `scope`. It drops every other field, such as `resource` or `client_secret`.
  So client authentication does not work through this route.
- A missing `grant_type` gets `400` `{"error":"invalid_request"}`.
- Any other grant gets `400` `{"error":"unsupported_grant_type"}`.
- A `400` from these checks does not call Entra.
- The route has no rate limit. A flood of well-formed requests with fake codes can make Entra
  throttle the Lambda's IP address. Logins and refreshes then fail; the static token keeps
  working ([ARCHITECTURE R12](../../ARCHITECTURE.md#8-risks-and-technical-debt)).

## Register the apps in Entra

Create the app registrations by hand. Terraform does not manage them. The steps below follow the
setup verified with Claude Code 2.1.332
([fact](../../facts/entra-id/entra-login-works-through-resource-stripping-pass-through.md)).

1. Register the **API** app (single tenant). Its client ID is `ENTRA_CLIENT_ID`.
2. In its manifest, set `requestedAccessTokenVersion` to `2`. The server accepts only v2 tokens.
3. Under *Expose an API*, set the App ID URI `api://<api client id>` and add a scope, e.g.
   `skills.read`. `api://<api client id>/skills.read` is `ENTRA_SCOPE`.
4. Under *App roles*, add a role for users, e.g. `Skills.Reader`. This value is
   `ENTRA_REQUIRED_ROLE`. The role value must differ from the scope value, ignoring case: `Skills.Read` next to scope `skills.read` fails with "It contains duplicate value"
   ([fact](../../facts/entra-id/entra-app-role-value-cannot-equal-scope-value.md)).
5. In *Enterprise applications*, open the API app and assign the role to each user or group that
   may use the skills. Users without the role get `403`.
6. Register the **client** app as a public client with the redirect URI
   `http://localhost:33418/callback`. Its client ID goes into the MCP client configuration.
   The verified setup uses a client app separate from the API app.
   <!-- TODO(owner): confirm whether the client app must be granted the API scope under API permissions; no fact records it. -->
7. For GitHub Copilot, also add the redirect URI `http://127.0.0.1/` to the client app. Copilot
   uses `http://127.0.0.1:<random port>/`, and Entra ignores the port of loopback redirect URIs
   ([fact](../../facts/entra-id/entra-ignores-port-of-127-0-0-1-loopback-redirect-uri.md)).
   The portal can reject `http` loopback URIs, so use the Azure CLI. The flag replaces the whole
   list, so pass every redirect URI:

   ```bash
   az login --tenant <tenant id>
   az ad app update --id <client app id> \
     --public-client-redirect-uris "http://localhost:33418/callback" "http://127.0.0.1/"
   az ad app show --id <client app id> --query publicClient.redirectUris
   ```

   Without this entry, Copilot fails with `AADSTS50011: The redirect URI 'http://127.0.0.1:<port>/' ... does not match the redirect URIs configured for the application`.

## Configure the server

Set the four `entra_*` Terraform variables (all or none), then apply:

```hcl
entra_tenant_id     = "<tenant id>"
entra_client_id     = "<api client id>"
entra_required_role = "Skills.Reader"
entra_scope         = "api://<api client id>/skills.read"
```

Terraform still generates the static token, and the function still accepts it. Locally, set the
`ENTRA_*` env vars instead.

Then connect the client: see [Connect a client](../usage/connect-a-client.md#with-entra-id).

## How `/mcp` checks a token

The API Gateway authorizer does this, before the server runs. The server only logs the caller.

- A token equal to the static token (constant-time compare) passes.
- Otherwise the token must be an RS256 JWT signed by a key from the tenant JWKS, with exact
  `iss` and `aud`, valid `exp` and `nbf` (60 s leeway), and the required role in `roles`.
- No token or an invalid token gives `401`. The gateway response adds
  `WWW-Authenticate: Bearer resource_metadata="<api url>/.well-known/oauth-protected-resource/mcp"`.
- A valid token without the role gives `403` with `error="insufficient_scope"`.
- The gateway caches the answer per `Authorization` header for `authorizer_cache_ttl_secs`
  (default 300): a removed role assignment keeps working that long.
- The authorizer fetches the JWKS on the first Entra token and caches the keys per instance.
- A token with a cached `kid` never waits for a fetch.
- An unknown `kid` causes a refetch. Only one fetch runs at a time. Waiting requests reuse its result.
- A successful refetch starts a 5-minute wait: unknown `kid`s get `401`. The first successful
  fetch starts no wait.
- A failed fetch keeps the cached keys and logs a warning. It starts a 30 s wait: uncached `kid`s
  make the authorizer fail, and the gateway answers `500`.
- `<base>` is `X-Forwarded-Proto` (default `http`) plus `://` plus the `Host` header plus `MCP_BASE_PATH`
  (the stage, e.g. `/v1`). In the server a malformed value
  gives `400` and a host outside `MCP_ALLOWED_HOSTS` gives `403`
  ([Host allowlist](maintenance.md#host-allowlist)).
