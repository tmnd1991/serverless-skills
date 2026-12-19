# Entra ID

`/mcp` accepts only Entra ID access tokens. Users log in from the MCP client. The API Gateway JWT
authorizer checks the token before the Lambda runs, and the server itself validates nothing
([ADR 0008](../architecture/adr/0008-authenticate-mcp-with-an-api-gateway-jwt-authorizer.md)).
Only users assigned to the enterprise application get a token.

MCP clients cannot log in to Entra directly, so the server advertises itself as the OAuth
authorization server and forwards the login to Entra without the `resource` parameter. See
[ADR 0001](../architecture/adr/0001-entra-id-auth-via-oauth-pass-through.md) and the
facts in [docs/facts/entra-id/](../../facts/entra-id/README.md) and
[docs/facts/claude-code/](../../facts/claude-code/README.md).

```mermaid
sequenceDiagram
    participant C as Claude Code
    participant G as API Gateway
    participant S as skills-server
    participant E as Entra ID
    C->>G: POST /mcp (no token)
    G-->>C: 401 from the gateway
    C->>S: GET /.well-known/oauth-protected-resource/mcp
    C->>S: GET /.well-known/oauth-authorization-server
    C->>S: GET /oauth/authorize?...&resource=...
    S-->>C: 302 to Entra authorize URL, without resource
    C->>E: user logs in (browser)
    E-->>C: code on http://localhost:33418/callback
    C->>S: POST /oauth/token (code, resource)
    S->>E: listed fields only, without resource
    E-->>S: access token
    S-->>C: Entra status, Content-Type and body
    C->>G: POST /mcp, Bearer <access token>
    G->>E: GET signing keys (OIDC metadata)
    G->>S: request, after iss, aud, exp, nbf, signature and scp pass
    S-->>C: 200
```

## What `/oauth/token` forwards

- The server accepts only `grant_type` `authorization_code` or `refresh_token`.
- It forwards only `grant_type`, `code`, `code_verifier`, `refresh_token`, `client_id`,
  `redirect_uri` and `scope`. It drops every other field, such as `resource` or `client_secret`.
  So client authentication does not work through this route.
- A missing `grant_type` gets `400` `{"error":"invalid_request"}`.
- Any other grant gets `400` `{"error":"unsupported_grant_type"}`.
- A `400` from these checks does not call Entra.
- The route has no rate limit of its own. A flood of well-formed requests with fake codes can make Entra
  throttle the Lambda's IP address. Logins and refreshes then fail. Stage-wide throttling
  (`api_rate_limit`, `api_burst_limit`) caps the rate and closes part of the risk
  ([ARCHITECTURE R12](../../ARCHITECTURE.md#8-risks-and-technical-debt)).

## Register the apps in Entra

Create the app registrations by hand. Terraform does not manage them. The steps below follow the
setup verified with Claude Code 2.1.332
([fact](../../facts/entra-id/entra-login-works-through-resource-stripping-pass-through.md)).

1. Register the **API** app (single tenant). Its client ID is `entra_client_id`, the audience of
   the JWT authorizer.
2. In its manifest, set `accessTokenAcceptedVersion` to `2`. The authorizer accepts only v2
   tokens, whose issuer is `https://login.microsoftonline.com/<tenant>/v2.0`. (Older notes call
   this `requestedAccessTokenVersion`.)
3. Under *Expose an API*, set the App ID URI `api://<api client id>` and add a scope, e.g.
   `skills.read`. `api://<api client id>/skills.read` is `entra_scope`. Entra puts only the short
   name (`skills.read`) in the `scp` claim, and the gateway requires it there.
4. Create no app role. The `roles` claim is not checked.
5. In *Enterprise applications*, open the API app. Under *Properties*, set **Assignment required?**
   to *Yes*. Under *Users and groups*, assign each user or group that may use the skills. Entra then
   issues no token to anyone else and the login fails with `AADSTS50105`. This setting is not in
   Terraform. If it is off, any tenant user who consents to the scope gets in, so keep it on.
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

Set the three `entra_*` Terraform variables and apply. All three are required and have no default:

```hcl
entra_tenant_id = "<tenant id>"
entra_client_id = "<api client id>"
entra_scope     = "api://<api client id>/skills.read"
```

Terraform wires the issuer, the audience and the required scope into the JWT authorizer, and passes
`ENTRA_TENANT_ID` and `ENTRA_SCOPE` to the login routes
([Configuration](configuration.md#terraform-variables)). Locally there is no gateway: see
[Local development](local-development.md).

Then connect the client: see [Connect a client](../usage/connect-a-client.md#with-entra-id).

## How `/mcp` checks a token

The API Gateway JWT authorizer does the check. The server has no token validation code.

- The authorizer reads `Authorization`, fetches the signing keys from the issuer's OIDC metadata
  and checks the signature, `iss`, `aud`, `exp` and `nbf`.
- The `/mcp` route needs at least one scope of `entra_scope` in the `scp` claim.
- No token or an invalid token gives `401`. A valid token without the scope gives `403`. The
  gateway writes both responses and does not invoke the Lambda. Their bodies and headers are the
  gateway's own: the spike T1 of
  [the plan](../../../backlog/2026-12-19-api-gateway-auth.md) verifies them, and the page does not
  describe them. The gateway cannot add `resource_metadata`, so clients find the login through
  `/.well-known/oauth-protected-resource`
  ([fact](../../facts/aws-lambda/function-url-remaps-www-authenticate-header.md) on the same
  behaviour behind the former Function URL).
- The routes `/.well-known/*`, `/oauth/*`, `/bundle/{name}`, `/healthz` and `/version` need no token.
- An unlisted path gets `404` from the gateway.
- The server reads the verified claims (`sub`, `oid`, `preferred_username`) from the request context
  for the usage logs ([Usage logs](maintenance.md#usage-logs)).
- `<base>` in the login metadata is `X-Forwarded-Proto` (default `http`) plus `://` plus the `Host`
  header. A malformed value gives `400` and a host outside `MCP_ALLOWED_HOSTS` gives `403`
  ([Host allowlist](maintenance.md#host-allowlist)).
