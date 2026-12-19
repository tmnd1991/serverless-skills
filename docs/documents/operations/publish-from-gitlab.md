# Publish from GitLab

```mermaid
sequenceDiagram
    participant J as GitLab job (main branch)
    participant I as AWS STS (OIDC)
    participant S3 as Skills bucket
    participant F as Server Lambda
    J->>I: ID token, assume gitlab-skills-s3-upload
    I-->>J: short-lived credentials
    J->>S3: PutObject (tarball or prefix)
    Note over F: next authorized /mcp request after<br/>SKILLS_REFRESH_SECS refreshes from S3
```

`terraform/bootstrap/` can create the AWS side for a gitlab.com project: the OIDC provider and the
role `gitlab-skills-s3-upload`. Only the `main` branch of the project can use the role. It can only
write `skills.tar.gz` in the skills bucket, or, with `skills_prefix` set in `terraform/bootstrap`
too, put, delete and list the tarballs under that prefix. Protect `main` in GitLab, because
everyone who can push to it can publish skills.

1. Do the [bootstrap setup](deploy-from-github-actions.md), and set `gitlab_project` in
   `terraform/bootstrap/terraform.tfvars`.
2. If the provider or the role already exists, import it before you apply. Run in
   `terraform/bootstrap/`:

   ```bash
   terraform import 'aws_iam_openid_connect_provider.gitlab[0]' <provider ARN>
   terraform import 'aws_iam_role.gitlab_publish[0]' gitlab-skills-s3-upload
   terraform import 'aws_iam_role_policy.gitlab_publish[0]' gitlab-skills-s3-upload:skills-upload
   ```

3. Run `terraform plan`. After an import, continue only if it destroys and replaces nothing. Then
   run `terraform apply`.
4. In GitLab, set the CI/CD variables `AWS_ROLE_ARN` (output `gitlab_publish_role_arn`),
   `AWS_DEFAULT_REGION` and `S3_BUCKET`.
5. Add the job:

```yaml
skills:s3:
  stage: deploy
  image: alpine:3.22
  id_tokens:
    AWS_ID_TOKEN:
      aud: sts.amazonaws.com
  variables:
    AWS_WEB_IDENTITY_TOKEN_FILE: "$CI_PROJECT_DIR/.aws-id-token"
  before_script:
    - apk add --no-cache aws-cli
  script:
    - printf '%s' "$AWS_ID_TOKEN" > "$AWS_WEB_IDENTITY_TOKEN_FILE"
    - tar -czf skills.tar.gz -C skills .
    - aws s3 cp skills.tar.gz "s3://$S3_BUCKET/skills.tar.gz"
  rules:
    - if: '$CI_COMMIT_BRANCH == "main"'
```

With [skill sets found by prefix](../usage/several-skill-sets.md#skill-sets-found-by-prefix), the script builds one tarball per
folder under `skillsets/` and syncs them. `--delete` removes the tarball of a folder that is gone,
which removes that skill set from the server:

```yaml
  script:
    - printf '%s' "$AWS_ID_TOKEN" > "$AWS_WEB_IDENTITY_TOKEN_FILE"
    - mkdir out
    - for dir in skillsets/*/; do name=$(basename "$dir"); tar -czf "out/$name.tar.gz" -C "$dir" .; done
    - aws s3 sync out/ "s3://$S3_BUCKET/skillsets/" --delete --exclude '*' --include '*.tar.gz'
```

`terraform destroy` in `terraform/bootstrap/` also removes the GitLab provider and role.
