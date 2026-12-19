# Maintenance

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
| `sub`, `oid`, `user` | The `sub`, `oid` and `preferred_username` claims that the API Gateway JWT authorizer verified, read from the request context. `user` is usually an email, so the log group holds personal data. They are empty for a local run with `MCP_AUTH_DISABLED`. |

The log group keeps 90 days (`log_retention_days`), so a ranking looks back that far. The lines hold users' emails; lower the variable if that is too long.

Count fetches per user and skill with CloudWatch Logs Insights on `/aws/lambda/<function_name>`:

```
filter fields.message = "skill used"
| stats count(*) as uses by fields.skill, fields.user
| sort uses desc
```
