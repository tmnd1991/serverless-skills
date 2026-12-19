# Skill set manifest

```mermaid
flowchart LR
    root["skills root:<br/>skill folders + skillset.yaml"] --> g["skills globs<br/>(! excludes)"]
    g --> members["member skills<br/>= what this set serves"]
    members --> q["client ?skills= chooses<br/>among the members"]
    q --> seen["skills the client sees<br/>(after the gateway authorizer)"]
```

The skills root (the `skills/` folder, or the root of the S3 tarball) is one skill set. An
optional `skillset.yaml` next to the skill folders names it, versions it and can narrow which
of its skills are served. Start the file with the `yaml-language-server` comment, so editors
validate and complete it against the schema:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/tmnd1991/serverless-skills/main/schemas/skillset.v1.schema.json
manifestVersion: 1      # format of this file; the server reads only 1
name: backend           # required, non-empty
version: 2026.12.12     # required, non-empty free text
skills:                 # optional; omit it to serve every skill in the root
  - git-*
  - aws-*
  - "!aws-legacy"
```

- The JSON Schema [`schemas/skillset.v1.schema.json`](../../../schemas/skillset.v1.schema.json) defines
  the format. It is published at `https://raw.githubusercontent.com/tmnd1991/serverless-skills/main/schemas/skillset.v1.schema.json`. Validate manifests against it in CI too. The
  server generates its types from it at build time (`build.rs`), so both apply the same rules.
- `skills` uses the same globs as `?skills=`, one per list item, with `!` to exclude. Skills
  outside the skill set are served as if they did not exist. A client's `?skills=` can only choose
  among the skills the skill set serves.
- Without `skillset.yaml`, every skill in the root is served.
- `name` identifies the skill set when [several are served](several-skill-sets.md); `version` is
  reported by `/version` and the logs.
- A skill set without any skill, such as an empty root or a `skills` list that matches nothing,
  is refused like an invalid manifest.
- Versions compare as text: `1.10.0` sorts before `1.9.0`. Use sortable versions, for example
  zero-padded numbers or dates.
- An invalid manifest is refused: unknown fields, a `manifestVersion` other than `1`, a blank
  `name` or `version`, `skills: []`, a blank pattern in `skills`, or an invalid glob. The schema checks all of these except
  the glob syntax. The error names the field, for example `manifestVersion: invalid value`. At cold start the function does not
  start. On a refresh the old skills and skill set keep serving, and the error is logged as
  `skills refresh failed`.
- Like `?skills=`, the skill set is not access control.
