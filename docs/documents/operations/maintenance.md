# Maintenance

```mermaid
flowchart TD
    r["request reaches the server"] --> h{"Host valid and in<br/>MCP_ALLOWED_HOSTS?"}
    h -->|"malformed"| e400["400"]
    h -->|"not allowed"| e403["403"]
    h -->|"yes"| ok["served; the public URL =<br/>scheme + Host + MCP_BASE_PATH"]
    t["role removed in Entra"] --> w["cached authorizer answers<br/>live up to authorizer_cache_ttl_secs"]
    w --> d["then the authorizer denies (403)"]
```

## Authorizer cache and revocation

API Gateway caches the authorizer's answer per `Authorization` header for
`authorizer_cache_ttl_secs` (default 300, at most 3600). Removing a user's role assignment in
Entra, or rotating the static token, takes effect for requests with a cached token only after
that time, which can be up to that long after the token's own expiry. Lower it, down to 0 for no cache, if that window is too long; every request then calls
the authorizer.

## Host allowlist

The server builds its public URL from the `X-Forwarded-Proto` and `Host` headers. It puts that URL in the
bundle download command, the OAuth metadata and the `401` challenge. `/mcp` and the OAuth metadata
refuse a request, and log a warning, in these cases:

| Case | Answer |
|---|---|
| `Host` is missing, or is not a plain host name or IP address with an optional port | `400` |
| `X-Forwarded-Proto` is present and is not exactly `http` or `https` (a list such as `https,http` is refused) | `400` |
| `Host` is not in `MCP_ALLOWED_HOSTS` | `403` |

`scripts/deploy.sh` pins `allowed_hosts` to the API host, which it reads from the Terraform
state. The host does not exist before the first apply, so that deploy uses the default `*`. Deploy again
to pin it. To accept other hosts, for example a custom domain, set the full list in
`terraform.tfvars`. It overrides the value from the script:

```hcl
allowed_hosts = "abc123.execute-api.eu-west-1.amazonaws.com,skills.example.com"
```

A plain `terraform apply`, for example to rotate a secret, does not run the script. Without
`allowed_hosts` in `terraform.tfvars` it sets `*` again until the next deploy.

If the API is recreated, its host changes and clients get `403`. Run `scripts/deploy.sh` again.

## Rotate the token

```bash
terraform apply -replace=aws_secretsmanager_secret_version.bearer
```

Run it from a workstation with admin credentials: the GitHub Actions deploy role cannot write
secrets. Terraform stores a new token in Secrets Manager. The old token stops working when the apply
ends, so give the new one to every client (see [Connect a client](../usage/connect-a-client.md)).

## Rotate the bundle signing key

Rotate the key with `terraform apply -replace=aws_secretsmanager_secret_version.bundle_key`, also from a
workstation with admin credentials. Every URL issued before that stops working.

## Usage logs

Each skill fetch logs one `skill used` line: a `skills/get` call, or a `resources/read` of a
`SKILL.md`. Listing skills and reading a skill's other files log nothing. Fields, under `fields`:

| Field | Value |
|---|---|
| `method` | `skills/get` or `resources/read` |
| `skill`, `uri` | Skill name and `SKILL.md` URI |
| `auth` | `static` or `entra` |
| `oid`, `user` | Entra only: the `oid` and `preferred_username` claims. `user` is usually an email, so the log group holds personal data. |

The log group keeps 90 days (`log_retention_days`), so a ranking looks back that far. The lines hold users' emails; lower the variable if that is too long.

Count fetches per user and skill with CloudWatch Logs Insights on `/aws/lambda/<function_name>`:

```
filter fields.message = "skill used"
| stats count(*) as uses by fields.skill, fields.user, fields.auth
| sort uses desc
```
