# Add a skill

```mermaid
flowchart LR
    f["skills/&lt;name&gt;/SKILL.md<br/>+ supporting files"] --> m{"skills source"}
    m -->|"bundled"| b["scripts/build.sh<br/>+ terraform apply"]
    m -->|"S3"| s3["upload tarball<br/>(warm functions refresh)"]
    b --> srv["skills-server<br/>catalog in memory"]
    s3 --> srv
    srv -->|"/mcp, after the gateway authorizer"| c["clients see skill://&lt;name&gt;/..."]
```

1. Create `skills/<name>/SKILL.md` with frontmatter:
   ```markdown
   ---
   name: <name>            # must equal the folder name, otherwise the skill is rejected
   description: What it does and when to use it.   # 1–1024 characters
   ---
   ```
2. Add any supporting files in the same folder. Each one is served as `skill://<name>/<file>`.
3. Check it locally (`cargo run`, then `call skills/list`, see [Local development](../operations/local-development.md)). Then:
   - **bundled:** `./scripts/build.sh` and `terraform apply`. Bundled skills load once per cold
     start.
   - **S3:** upload the tarball (see [Skills from S3](../operations/skills-from-s3.md)). Warm functions pick it up within
     `SKILLS_REFRESH_SECS`.
