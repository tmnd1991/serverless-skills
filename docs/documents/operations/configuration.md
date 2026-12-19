# Configuration

The server reads its configuration from environment variables.

| Var | Default | Meaning |
|---|---|---|
| `ENTRA_TENANT_ID` | unset | Entra ID tenant GUID. The server derives the authorize and token URLs of the login routes from it. It does not validate tokens: the API Gateway JWT authorizer does ([Entra ID](entra-id.md)). |
| `ENTRA_SCOPE` | unset | Scope advertised to clients, e.g. `api://<client id>/skills.read`. The server also advertises `offline_access`, so clients get a refresh token. |
| `MCP_AUTH_DISABLED` | unset | `1` or `true` turns off authentication for a local run. `/mcp` then accepts every request. The server starts only on loopback with `MCP_ALLOWED_HOSTS` unset, and refuses to start on Lambda. Without it, the server starts only on Lambda, behind the gateway. See [Local development](local-development.md). |
| `BUNDLE_SIGNING_KEY` | required | HMAC key for the skill download URLs (see [Skills with files](../usage/skills-with-files.md)). At least 32 bytes. Unset, empty or too short: the server refuses to start and names the variable. |
| `BUNDLE_URL_TTL_SECS` | `300` | Seconds a signed download URL stays valid. Must be above 0. |
| `SKILLS_DIR` | `./skills` | Bundled mode: skills root. It is `/var/task/skills` on Lambda. |
| `SKILLS_DIRS` | unset | Bundled mode with several skill sets: comma-separated skills roots, each with a `skillset.yaml` that names it. Not together with `SKILLS_DIR`. See [Several skill sets](../usage/several-skill-sets.md). |
| `SKILLS_S3_URI` | unset | `s3://bucket/key` of a skills `.tar.gz`. When set, it replaces `SKILLS_DIR` (S3 mode). |
| `SKILLS_S3_URIS` | unset | S3 mode with several skill sets: comma-separated `s3://bucket/key` list (at most 16, no duplicates), one `.tar.gz` per skill set. Not together with `SKILLS_S3_URI` or `SKILLS_S3_PREFIX`. See [Several skill sets](../usage/several-skill-sets.md). |
| `SKILLS_S3_PREFIX` | unset | S3 mode with several skill sets, listed by the server: every `s3://bucket/prefix/<name>.tar.gz` (at most 16) is one skill set, and the prefix is listed again on each refresh. Not together with `SKILLS_S3_URI` or `SKILLS_S3_URIS`. See [Skill sets found by prefix](../usage/several-skill-sets.md#skill-sets-found-by-prefix). |
| `SKILLS_REFRESH_SECS` | `60` | S3 mode: minimum seconds between update checks. `0` means cold start only. |
| `SKILLS_REFRESH_WAIT_MS` | `300` | S3 mode: how long a request waits for a running update before it is served with the current skills. |
| `SKILLS_FETCH_TIMEOUT_SECS` | `5` | S3 mode: S3 connect/read timeout. A whole refresh is capped at twice this. |
| `SKILLS_START_TIMEOUT_SECS` | `8` | S3 mode: how long a cold start waits for the tarballs. Keep it below the Lambda timeout: Terraform sets it to `timeout` - 4. See [Skills from S3](skills-from-s3.md). |
| `SKILLS_MAX_MB` | 30% of memory | S3 mode: most MB of files all skills tarballs together may unpack to. Unset, it is 30% of `AWS_LAMBDA_FUNCTION_MEMORY_SIZE` (76 at 256 MB), or no limit outside Lambda. Must be above 0. See [Skill set size](skills-from-s3.md#skill-set-size). |
| `PORT` | `8080` | Listen port. |
| `MCP_ALLOWED_HOSTS` | loopback | `Host` header allowlist for `/mcp` and the OAuth metadata. Unset means `localhost`/`127.0.0.1`/`::1`, `*` means any well-formed host, or give a comma-separated list. An entry without a port matches every port. See [Host allowlist](maintenance.md#host-allowlist). |
| `RUST_LOG` | `info,rmcp=warn` | Log filter. Logs are JSON on stdout. |

Set both `ENTRA_*` vars or none. With only one set, the server refuses to start and names the
missing one. With none, it mounts no OAuth routes. The Terraform variables `entra_tenant_id` and
`entra_scope` set them on Lambda, and `entra_client_id` is the audience of the gateway's JWT
authorizer, so the server does not read it.

## Secrets on Lambda

On Lambda, the launcher script `lambda/bootstrap` sets `BUNDLE_SIGNING_KEY`. It reads it from
Secrets Manager at cold start, then starts the server. Terraform sets the variables that the
launcher reads. Both are required. The server does not read them.

| Var | Meaning |
|---|---|
| `BUNDLE_SIGNING_KEY_SECRET_ARN`, `BUNDLE_SIGNING_KEY_SECRET_VERSION` | ARN and version ID of the secret that holds `BUNDLE_SIGNING_KEY` |

The secrets must be alphanumeric. If a variable is missing, or a secret cannot be read within 2 s, the
launcher names it in the function log and the cold start fails.

## Terraform variables

The authentication and API variables of the deployment. The other variables are in
`terraform/variables.tf`.

| Variable | Default | Meaning |
|---|---|---|
| `entra_tenant_id` | required | Entra tenant GUID. It sets `ENTRA_TENANT_ID` and the issuer `https://login.microsoftonline.com/<tenant>/v2.0` of the JWT authorizer. |
| `entra_client_id` | required | Client ID of the API app registration. It is the audience (`aud`) that the JWT authorizer requires. |
| `entra_scope` | required | Full scope, e.g. `api://<client id>/skills.read`. It sets `ENTRA_SCOPE`. Terraform derives the short name (`skills.read`) that `/mcp` requires in the `scp` claim. |
| `domain_name`, `certificate_arn`, `route53_zone_id` | unset | Optional custom domain. Needs an ACM certificate in the deployment region. With `route53_zone_id` Terraform creates the DNS record. |
| `disable_default_api_endpoint` | `true` | With `domain_name`, turn off the default `execute-api` URL. |
| `api_rate_limit`, `api_burst_limit` | `50`, `100` | Requests per second and burst, stage-wide for every route. |

The outputs are `api_url` (base URL, no trailing slash) and `mcp_endpoint` (`<api_url>/mcp`).
