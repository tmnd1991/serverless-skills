# Deploy from GitHub Actions

```mermaid
sequenceDiagram
    participant G as GitHub push to main
    participant R as production environment (reviewer)
    participant I as AWS STS (OIDC)
    participant T as terraform apply
    participant A as AWS
    G->>R: wait for approval
    R->>I: ID token, assume the deploy role
    I-->>R: short-lived credentials
    R->>T: scripts/deploy.sh --no-skills
    T->>A: update both Lambda functions (same zip)
    Note over T,A: the role cannot create resources or change the API:<br/>that needs admin credentials from a workstation
```

`.github/workflows/deploy.yml` runs `scripts/deploy.sh --no-skills` for every push to `main`, or
when you start it by hand. The job waits for approval. It then gets short-lived AWS credentials
through OIDC, so GitHub stores no AWS keys. It deploys in S3 mode to `eu-west-1`, with
`skills_prefix = "skills/"` (see [Skill sets found by prefix](../usage/several-skill-sets.md#skill-sets-found-by-prefix)).

Set it up before the first run:

1. In GitHub, create the environment `production`. Add a required reviewer, and allow deployments
   only from `main`. The workflow does not ask for approval without the required reviewer.
2. Deploy the main module once from your workstation (see [Deploy](deploy.md)), with
   `skills_source = "s3"` and `skills_prefix = "skills/"`. The deploy role updates resources. It
   does not create them.
3. Create the OIDC provider and the deploy role with admin credentials:

   ```bash
   cd terraform/bootstrap
   cp terraform.tfvars.example terraform.tfvars   # set the subject prefix and the state bucket
   terraform init -backend-config=../s3.tfbackend
   terraform apply
   ```

   An AWS account holds one OIDC provider per URL. If it already has the GitHub provider, import
   it before you apply:
   `terraform import aws_iam_openid_connect_provider.github <provider ARN>`.

4. Set these variables in the `production` environment:

| Variable | Value |
|---|---|
| `AWS_DEPLOY_ROLE_ARN` | `terraform -chdir=terraform/bootstrap output -raw deploy_role_arn` |
| `TF_STATE_BUCKET`, `TF_STATE_REGION` | Same values as in `terraform/s3.tfbackend` |
| `SKILLS_BUCKET` | `skills_bucket`; leave unset for the default name |
| `ENTRA_TENANT_ID`, `ENTRA_CLIENT_ID`, `ENTRA_REQUIRED_ROLE`, `ENTRA_SCOPE` | The `entra_*` Terraform variables |

`allowed_hosts` needs no variable: the script pins it to the API host from the state
(see [Host allowlist](maintenance.md#host-allowlist)).

The deploy role cannot change IAM, change the skills bucket, or create and delete resources. A
deploy that needs this fails with `AccessDenied`. Run `./scripts/deploy.sh --no-skills` from your
workstation instead. The same applies to a secret rotation. The role cannot read
the bearer token or the bundle signing key: the Terraform refresh needs only their metadata.
