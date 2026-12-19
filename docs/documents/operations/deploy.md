# Deploy

Prerequisites: Terraform (the minimum version is in `terraform/versions.tf`), the AWS CLI and AWS credentials. To deploy over a version that
kept its secrets in the state, read
[Upgrade from secrets in the state](#upgrade-from-secrets-in-the-state) first.

## State

State is in S3: `skills-server/terraform.tfstate`, encrypted and locked.
This module does not manage the bucket. Before the first `terraform init`, create a private,
versioned bucket, restrict read access to it, and copy `terraform/s3.tfbackend.example` to
`terraform/s3.tfbackend` with its name and region. Git ignores `s3.tfbackend`. The lock file `terraform/.terraform.lock.hcl` is committed. After changing a provider version,
run `terraform -chdir=terraform providers lock -platform=linux_amd64 -platform=linux_arm64 -platform=darwin_arm64 -platform=darwin_amd64`
and commit the result.

## Build and apply

1. The **arm64 LWA layer version** comes from the `lwa_layer_version` default in
   `terraform/variables.tf`. Renovate opens a pull request when the
   [LWA README](https://github.com/awslabs/aws-lambda-web-adapter#readme) lists a newer
   `arn:aws:lambda:<region>:753240598075:layer:LambdaAdapterLayerArm64:<version>`.
   Set `lwa_layer_version` in `terraform.tfvars` only to pin another version.
2. Configure and apply:

```bash
cd terraform
cp terraform.tfvars.example terraform.tfvars   # set region
terraform init -backend-config=s3.tfbackend   # see State
terraform plan
terraform apply
```

Afterwards, `./scripts/deploy.sh` builds and applies in one step: add `--no-skills` in S3 mode,
and put any `terraform apply` arguments after it. It never uploads skills to S3.
It also pins `allowed_hosts` to the API host, so run it once after the first apply
(see [Host allowlist](maintenance.md#host-allowlist)).

Terraform zips `dist/` with `archive_file`. `source_code_hash` makes any change to the binary
or the bundled skills redeploy the function.

What gets created:

```mermaid
flowchart LR
    c["MCP client"] --> d{"custom domain?"}
    d -->|"no (default)"| u["https://&lt;id&gt;.execute-api.&lt;region&gt;.amazonaws.com/v1"]
    d -->|"domain_name set"| cd["https://&lt;domain_name&gt;<br/>(ACM cert, base path mapping,<br/>optional Route 53 record)"]
    u --> g["REST API"]
    cd --> g
    g -->|"/mcp"| a["authorizer function<br/>reads the bearer token"]
    g -->|"all routes"| s["server function<br/>reads the bundle signing key"]
    a -.-> e["Entra ID JWKS"]
```

- the server Lambda function: `provided.al2023`, arm64, 256 MB, 10 s, with the LWA layer, an IAM
  role with `AWSLambdaBasicExecutionRole` and read access to the bundle signing key, and a log
  group with 90-day retention
- the authorizer function: the same zip run as `authorizer` (128 MB, 10 s, no LWA layer), with its
  own role that reads only the bearer token, and its own log group
- an API Gateway REST API on its default `execute-api` URL, with stage `v1` (`api_stage_name`).
  `/mcp` goes through the authorizer, which the gateway caches for `authorizer_cache_ttl_secs`
  (default 300). Every other route is open. Throttling is `api_rate_limit` and
  `api_burst_limit`. The two Lambda permissions let only this API invoke the functions. There is
  no Function URL. The URL is `terraform output api_url`; the stage is part of it.
- two Secrets Manager secrets with random 48-character values: `<function_name>/bearer-token` and
  `<function_name>/bundle-signing-key`. They cost about $0.80 per month together. The function gets
  their ARNs and version IDs, and loads the values at cold start
  (see [Configuration](configuration.md#secrets-on-lambda)). Destroying them is immediate: they have
  no recovery window.
- `bundle_url_ttl_secs` (default `300`), passed as `BUNDLE_URL_TTL_SECS`
- the `ENTRA_*` env vars, only for the `entra_*` variables you set (see [Entra ID](entra-id.md))

## Custom domain

By default the API is on its `execute-api` URL, and the stage (`v1`) is the first path segment of
every URL. A custom domain removes the prefix and gives clients a stable name. Everything is
optional and off until `domain_name` is set:

```hcl
# terraform.tfvars
domain_name     = "skills.example.com"
certificate_arn = "arn:aws:acm:eu-west-1:123456789012:certificate/..."  # same region as the API
route53_zone_id = "Z0123456789ABC"   # optional: Terraform creates the alias record
```

```mermaid
sequenceDiagram
    participant Y as You
    participant A as ACM
    participant T as terraform apply
    participant D as DNS
    participant C as MCP client
    Y->>A: request a certificate for the domain (same region), validate it
    Y->>T: set domain_name, certificate_arn (and route53_zone_id)
    T->>T: domain name, base path mapping at the root, MCP_BASE_PATH empty,<br/>MCP_ALLOWED_HOSTS = the domain, execute-api endpoint off
    alt route53_zone_id set
        T->>D: alias A record to the regional domain name
    else
        Y->>D: CNAME or alias to terraform output custom_domain_target
    end
    C->>D: skills.example.com
    D-->>C: API Gateway
```

- No Rust or Entra changes: the server's `MCP_BASE_PATH` becomes empty and `MCP_ALLOWED_HOSTS`
  is pinned to the domain (`allowed_hosts` is ignored).
- `disable_default_api_endpoint` (default `true` with a domain) turns off the `execute-api`
  URL, so only the domain reaches the API. Set it to `false` for a transition period.
- The `401` hint in `WWW-Authenticate` points at the domain.
- `terraform output mcp_endpoint` is the new URL: update the client configs. The Entra app
  registrations hold the clients' redirect URIs, not the server's URL, so they stay as they are.
- The deploy role of GitHub Actions needs `apigateway:GET` on the domain and, with
  `route53_zone_id`, read access to the zone; `terraform/bootstrap` grants both.

## Test the deployment

Use the `call` helper from [Local development](local-development.md):

```bash
cd terraform
export URL=$(terraform output -raw mcp_endpoint)
export TOKEN=$(aws secretsmanager get-secret-value --secret-id "$(terraform output -raw bearer_token_secret)" --query SecretString --output text)
call skills/list
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md
curl -i "$(terraform output -raw api_url)healthz"
curl "$(terraform output -raw api_url)version"   # git SHA the binary was built from
```

Reading the token needs `secretsmanager:GetSecretValue`. Add `--region` if your AWS CLI default is not
the region of the deployment.

MCP Inspector: run `npx @modelcontextprotocol/inspector`, choose the *Streamable HTTP*
transport, enter `$URL`, and add the header `Authorization: Bearer $TOKEN`.

## Upgrade from secrets in the state

Earlier versions kept the token and the signing key in the state and in the function environment. The
upgrade replaces both values: every static-token client needs the new token, and download links
issued before stop working. The `bearer_token` output is replaced by `bearer_token_secret`.

If you deploy from GitHub Actions, its role cannot create the secrets. Do these steps in order:

1. Leave the GitHub Actions deploy of the upgrade waiting for approval.
2. Apply `terraform/bootstrap/` with admin credentials. It lets the deploy role read the metadata
   of the secrets.
3. Run `./scripts/deploy.sh --no-skills` from a workstation with admin credentials and the same
   variables as the workflow.
   Cold starts fail for a short time, between the update of the function variables and of its code.
4. Give the new token to the static-token clients.
5. Approve the waiting deploy.

Without GitHub Actions, only steps 3 and 4 apply. Leave out `--no-skills` in bundled mode.

Old versions of the state object still hold the old values, which no longer work after step 3. A
rollback to an earlier version of this repository generates new secrets again.
