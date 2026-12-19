# Architecture Decision Records

| ADR | Title | Status | Date |
|-----|-------|--------|------|
| [0001](0001-entra-id-auth-via-oauth-pass-through.md) | Entra ID auth via a stateless OAuth pass-through that strips `resource` | accepted | 2026-11-29 |
| [0002](0002-skill-files-via-signed-bundle-url.md) | Materialize skill files locally through a signed bundle URL | accepted | 2026-12-07 |
| [0003](0003-skill-set-manifest.md) | Describe the skill set with an optional `skillset.yaml` manifest | accepted | 2026-12-12 |
| [0004](0004-keep-oauth-pass-through-for-entra-refresh.md) | Keep the OAuth pass-through and advertise `offline_access` in both metadata documents | accepted | 2026-12-11 |
| [0005](0005-several-skill-archives.md) | Serve several skill archives, each one skill set, with no skill in common | accepted | 2026-12-12 |
| [0006](0006-discover-skill-archives-by-s3-prefix.md) | Discover skill archives by listing an S3 prefix | accepted | 2026-12-13 |
| [0007](0007-secrets-in-secrets-manager.md) | Keep secrets in Secrets Manager and load them with a launcher script | accepted | 2026-12-14 |
| [0008](0008-authenticate-mcp-with-an-api-gateway-jwt-authorizer.md) | Authenticate `/mcp` with an API Gateway HTTP API and its JWT authorizer | accepted | 2026-12-19 |
