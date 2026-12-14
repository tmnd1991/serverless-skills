# Maintenance

## Host allowlist

rmcp checks the `Host` header, and by default it accepts only loopback hosts. The Function URL
hostname exists only after the function is created, so referencing it from the function's own
env would be a dependency cycle. For that reason `allowed_hosts` defaults to `*`, and the bearer
token is the access control. To pin it after the first apply:

```bash
terraform apply -var "allowed_hosts=$(terraform output -raw function_url | sed -E 's#https://([^/]+)/#\1#')"
```

## Rotate the token

```bash
terraform apply -replace=random_password.bearer
```

## Rotate the bundle signing key

Rotate the key with `terraform apply -replace=random_password.bundle_key`. Every URL issued
before that stops working.

## Usage logs

Each skill fetch logs one `skill used` line: a `skills/get` call, or a `resources/read` of a
`SKILL.md`. Listing skills and reading a skill's other files log nothing. Fields, under `fields`:

| Field | Value |
|---|---|
| `method` | `skills/get` or `resources/read` |
| `skill`, `uri` | Skill name and `SKILL.md` URI |
| `auth` | `static` or `entra` |
| `oid`, `user` | Entra only: the `oid` and `preferred_username` claims. `user` is usually an email, so the log group holds personal data. |

Count fetches per user and skill with CloudWatch Logs Insights on `/aws/lambda/<function_name>`:

```
filter fields.message = "skill used"
| stats count(*) as uses by fields.skill, fields.user, fields.auth
| sort uses desc
```
