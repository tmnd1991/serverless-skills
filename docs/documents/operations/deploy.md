# Deploy

## State

State is in S3 and contains the token and the bundle signing key: `skills-server/terraform.tfstate`, encrypted and locked.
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

Terraform zips `dist/` with `archive_file`. `source_code_hash` makes any change to the binary
or the bundled skills redeploy the function.

What gets created:
- the Lambda function: `provided.al2023`, arm64, 256 MB, 10 s, with the LWA layer
- an IAM role with only `AWSLambdaBasicExecutionRole`
- a log group with 14-day retention
- a Function URL (`NONE`, `BUFFERED`) and the two resource-policy statements that a public
  Function URL needs (`lambda:InvokeFunctionUrl` and `lambda:InvokeFunction` via the URL).
  Terraform does not add these automatically the way the console does. Without them every
  request gets a 403.
- a random 48-character bearer token, passed to the function as `MCP_BEARER_TOKEN`
- a random 48-character signing key, passed as `BUNDLE_SIGNING_KEY`, and `bundle_url_ttl_secs`
  (default `300`) as `BUNDLE_URL_TTL_SECS`
- the `ENTRA_*` env vars, only for the `entra_*` variables you set (see [Entra ID](entra-id.md))

## Test the deployment

Use the `call` helper from [Local development](local-development.md):

```bash
cd terraform
export URL=$(terraform output -raw mcp_endpoint)
export TOKEN=$(terraform output -raw bearer_token)
call skills/list
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md
curl -i "$(terraform output -raw function_url)healthz"
curl "$(terraform output -raw function_url)version"   # git SHA the binary was built from
```

MCP Inspector: run `npx @modelcontextprotocol/inspector`, choose the *Streamable HTTP*
transport, enter `$URL`, and add the header `Authorization: Bearer $TOKEN`.
