# Skills from S3

```mermaid
sequenceDiagram
    participant P as Publisher (you or CI)
    participant S3 as S3 bucket (versioned)
    participant C as MCP client
    participant G as API Gateway
    participant F as Server Lambda
    P->>S3: upload skills.tar.gz
    C->>G: POST /mcp (authorized by the authorizer)
    G->>F: request
    alt SKILLS_REFRESH_SECS have passed
        F->>S3: GetObject, If-None-Match
        S3-->>F: 304, or the new tarball
        F->>F: unpack, validate, swap the catalog
    end
    F-->>C: answer from the current catalog
```

To change skills without redeploying, apply with `skills_source = "s3"`. Terraform then creates
a private bucket with versioning, grants the function `s3:GetObject` on the tarball, and sets
`SKILLS_S3_URI`. Publish the skills after the first apply. Until you do, cold starts fail
because there is nothing to fetch.

```bash
./scripts/build.sh --no-skills
terraform -chdir=terraform apply -var skills_source=s3
tar -czf skills.tar.gz -C skills . && aws s3 cp skills.tar.gz "$(terraform -chdir=terraform output -raw skills_s3_uri)"
rm -f skills.tar.gz
```

## How updates reach the function

How updates reach the function:
- **Cold start:** the function streams the tarball from S3 and unpacks it to
  `/tmp/skills`. The catalog is held in memory. A tarball that is not loaded within
  `SKILLS_START_TIMEOUT_SECS` counts as not fetched. If a large tarball needs longer, raise the
  Terraform variable `timeout`.
- **Warm:** there is no timer, because Lambda freezes between invocations, and an idle function
  makes no S3 calls. On an authenticated `/mcp` request, if `SKILLS_REFRESH_SECS` have passed
  since the last check, the function starts a background task. The task does a conditional
  `GetObject` (`If-None-Match`, so an unchanged tarball costs one `304`). If the tarball
  changed, the task unpacks it and swaps the catalog in.
- **Bounded wait:** the request waits up to `SKILLS_REFRESH_WAIT_MS` for the task. If the task
  finishes in time, this request already sees the new skills. If not, the request is served
  with the old skills, the task keeps running, and the next requests wait on that same task
  instead of starting another.
- **Failures:** S3 errors, timeouts and bad archives are logged, and the old skills keep
  serving. The next check is one interval later. With several tarballs, see
  [Several skill sets](../usage/several-skill-sets.md).
- **Unpacking:** only regular files and the directories that hold them are extracted. Symlinks, hardlinks and paths
  that escape the root are skipped.
- **Size limit:** a tarball whose files add up to more than `SKILLS_MAX_MB` is refused. On a warm
  instance the old skills keep serving and the refusal is logged as `skills refresh failed`. At
  cold start with one tarball the function does not start. With several, the tarball is left
  pending, like one that cannot be fetched. See [Skill set size](#skill-set-size).
- **Rollback:** restore a previous version of the object in S3. The bucket keeps versions.

## Publish from CI

To publish from a separate skills repo, run the same upload in CI. For example, in GitHub
Actions, with credentials allowed to `s3:PutObject`:

```yaml
- run: tar -czf skills.tar.gz -C skills . && aws s3 cp skills.tar.gz "$SKILLS_S3_URI"
```

Do not stream `tar` into `aws s3 cp`: if `tar` fails midway, a truncated tarball can replace the
good one.

For GitLab, see [Publish from GitLab](publish-from-gitlab.md).

## Skill set size

The catalog holds every skill file in memory. A refresh builds the new catalog while the old one
still serves, so for a moment memory holds both. Measured with the rmcp release current when this was written (see `Cargo.lock`):

| Skill set | Files | Catalog in memory | Peak during a refresh |
|---|---|---|---|
| 1,000 skills of 25 KB | 25 MB | 32 MB | 63 MB |
| 100 skills of 1 MB | 100 MB | 98 MB | 195 MB |

The server, the runtime and the Lambda Web Adapter add about 40 MB. So the peak is about
2.6 × the file size + 40 MB. The default `SKILLS_MAX_MB` (30% of memory) keeps that peak under
`memory_size`: 256 MB gives 76, and 1024 MB gives 307.

If a publish is refused, raise `memory_size`. The limit follows it. Set `skills_max_mb` only to
override the 30% rule. rmcp also skips any single skill over 16 MB or 512 files.

The tarball is unpacked straight from the S3 stream, so `/tmp` holds only the old and the new
tree during a refresh: about 2 × the limit. Terraform sets the function's ephemeral storage to
`max(512, 2 × limit + 64)` MB (capped at Lambda's 10240 MB), so the limit always fits.
