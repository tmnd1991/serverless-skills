# Deploy

Prerequisites: Terraform (the minimum version is in `terraform/versions.tf`), the AWS CLI, AWS
credentials and an Entra ID tenant with the API app registration ([Entra ID](entra-id.md)). To
deploy over a version that used a Function URL or kept its secrets in the state, read
[Upgrade from the Function URL](#upgrade-from-the-function-url) and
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
cp terraform.tfvars.example terraform.tfvars   # set region and the three entra_* variables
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
- the Lambda function: `provided.al2023`, arm64, 256 MB, 10 s, with the LWA layer
- an IAM role with `AWSLambdaBasicExecutionRole` and read access to the secret below
- a log group with 90-day retention
- an API Gateway HTTP API with a `$default` stage and no path prefix. Its JWT authorizer checks
  the Entra token on `ANY /mcp` and requires the scope from `entra_scope`. Every route is listed,
  so a path with no route gets `404` from the gateway: `GET /bundle/{name}`,
  `GET /.well-known/{proxy+}`, `GET /oauth/authorize`, `POST /oauth/token`, `GET /healthz` and
  `GET /version` need no token. The Lambda accepts invocations only from this API.
- stage-wide throttling from `api_rate_limit` and `api_burst_limit`
- optionally a custom domain (`domain_name`, `certificate_arn`, `route53_zone_id`)
- one Secrets Manager secret with a random 48-character value: `<function_name>/bundle-signing-key`.
  It costs about $0.40 per month. The function gets its ARN and version ID, and loads the value at
  cold start (see [Configuration](configuration.md#secrets-on-lambda)). Destroying it is
  immediate: it has no recovery window.
- `bundle_url_ttl_secs` (default `300`), passed as `BUNDLE_URL_TTL_SECS`
- the `ENTRA_TENANT_ID` and `ENTRA_SCOPE` env vars for the login routes (see [Entra ID](entra-id.md))

## Test the deployment

Use the `call` helper from [Local development](local-development.md). `/mcp` needs an Entra access
token:

```bash
cd terraform
export URL=$(terraform output -raw mcp_endpoint)
export TOKEN=<an Entra v2 access token for entra_scope>
call skills/list
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md
curl -i "$(terraform output -raw api_url)/healthz"
curl "$(terraform output -raw api_url)/version"   # git SHA the binary was built from
curl -i -X POST "$URL"   # 401 from the gateway: no token
```

The gateway answers a missing or invalid token with `401` and a token without the scope with
`403`, without invoking the function. The bodies and headers of these responses are the gateway's
own. The spike T1 of
[the plan](../../../backlog/2026-12-19-api-gateway-auth.md) verifies them, so this page does not
describe them. Add `--region` to AWS CLI calls if your default is not the region of the deployment.

MCP Inspector: run `npx @modelcontextprotocol/inspector`, choose the *Streamable HTTP*
transport, enter `$URL`, and add the header `Authorization: Bearer $TOKEN`.

## Upgrade from the Function URL

Earlier versions served the function from a Lambda Function URL and accepted a static bearer
token. The API Gateway version changes these things:

- The Function URL is removed, and the API URL replaces it. Every client needs the new URL
  (`terraform output -raw mcp_endpoint`). The old URL stops working.
- The static token and its secret are removed, and so are the `bearer_token_secret` and
  `function_url` outputs. Clients that sent `Authorization: Bearer <static token>` must log in
  through Entra. See [Connect a client](../usage/connect-a-client.md#with-entra-id).
- `entra_tenant_id`, `entra_client_id` and `entra_scope` are required. `entra_required_role`,
  `api_stage_name` and `authorizer_cache_ttl_secs` no longer exist.
- Access is no longer an app role. Turn on "Assignment required" on the enterprise application and
  assign the users and groups **before** you apply, or every tenant user who consents can log in.
  The `Skills.Reader` role is unused and can be deleted afterwards
  ([Entra ID](entra-id.md#register-the-apps-in-entra)).
- Run the upgrade as an admin deploy first, not through the GitHub Actions deploy. The new code has no
  application-level authentication, and the old public Function URL stays until the same apply
  destroys it. Delete it before the new code goes live: `aws lambda delete-function-url-config
  --function-name <name>`, or `terraform apply -target` on the Function URL resources.
- The default API URL has no path prefix, so the clients' `/mcp` path stays `/mcp`. `allowed_hosts`
  is pinned to the new host by `scripts/deploy.sh` from the second deploy on.

## Upgrade from secrets in the state

Earlier versions kept the bearer token and the signing key in the state and in the function
environment. The upgrade replaces the signing key: download links issued before stop working.
The static token is gone (see [Upgrade from the Function URL](#upgrade-from-the-function-url)).

If you deploy from GitHub Actions, its role cannot create the secrets. Do these steps in order:

1. Leave the GitHub Actions deploy of the upgrade waiting for approval.
2. Apply `terraform/bootstrap/` with admin credentials. It lets the deploy role read the metadata
   of the secrets.
3. Run `./scripts/deploy.sh --no-skills` from a workstation with admin credentials and the same
   variables as the workflow.
   Cold starts fail for a short time, between the update of the function variables and of its code.
4. Give the clients the new API URL.
5. Approve the waiting deploy.

Without GitHub Actions, only steps 3 and 4 apply. Leave out `--no-skills` in bundled mode.

Old versions of the state object still hold the old values, which no longer work after step 3. A
rollback to an earlier version of this repository generates new secrets again.
