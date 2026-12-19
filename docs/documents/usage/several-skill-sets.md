# Several skill sets

```mermaid
flowchart LR
    a1["backend.tar.gz<br/>skillset.yaml: backend"] --> snap
    a2["ops.tar.gz<br/>skillset.yaml: ops"] --> snap
    snap["one snapshot:<br/>rules checked, swapped whole"] --> srv["server"]
    c["client /mcp?skills=@ops<br/>(authorized by the gateway)"] --> srv
    srv --> r["skills of the set ops"]
```

To serve several skill sets from one server, give each its own archive: set `SKILLS_S3_URIS`
(Terraform: `skills_keys`), or `SKILLS_DIRS` in bundled mode. Each archive is one skill set. Each
needs a `skillset.yaml`, because the manifest `name` is what tells the sets apart. The single
`SKILLS_S3_URI` and `SKILLS_DIR` work as before, with or without a manifest.

```bash
terraform -chdir=terraform apply -var skills_source=s3 -var 'skills_keys=["backend.tar.gz","ops.tar.gz"]'
terraform -chdir=terraform output -json skills_s3_uris   # one upload target per skill set
tar -czf backend.tar.gz -C backend-skills . && aws s3 cp backend.tar.gz s3://<bucket>/backend.tar.gz
```

Clients select skill sets with `?skills=@<skillset>`, see [Filtering skills per
client](filter-skills.md).

## Rules

The server checks these rules at cold start and on every refresh:

- **No skill in two archives.** After each manifest has filtered its archive, a skill name may
  be served by one archive only. A skill may stay in a tarball if its manifest filters it out
  (`"!git-commit"`). Names are compared after Unicode NFKC and lowercasing, so `Git-Commit` and
  `git-commit` collide: bundles unpack to `.tmp-skills/skills/<name>`, which may be
  case-insensitive. A skill directory inside the directory of another archive's skill is refused
  too. Two skills with the same name inside one archive are refused in every mode.
- **Skill set names are unique** (also by case), and in this mode may not contain whitespace or
  any of `, ! @ * ? [ ] { } \`, so clients can select them exactly.
- **A skill set must have at least one skill** after its manifest has filtered it.
- **`SKILLS_MAX_MB` is a total** over all tarballs. Raise `memory_size` when you add archives.
- The error lists every problem, sorted, up to 20, and names the archives. For a skill served
  twice it also gives the `skillset.yaml` line that fixes it, for example
  `skill "git-commit" is in more than one skillset: skillset "backend" (s3://acme/backend.tar.gz), skillset "ops" (s3://acme/ops.tar.gz). Filter it out of all but one with "!git-commit" in skillset.yaml`.

## What happens when

- **Cold start:** all archives are fetched and loaded in parallel. An archive that cannot be
  fetched or unpacked (key missing, S3 error, timeout, corrupt tarball, over its share of the
  size limit) is left **pending**. The function starts with the others and retries the pending
  one at each refresh. If no archive can be fetched, the function does not start, as with one
  archive. An archive that unpacks but is invalid (bad or missing manifest, no skills, a
  duplicate inside it), archives that overlap, or archives over the size limit together stop
  the start.
- **Refresh:** each archive is checked with its own `ETag`. New versions of served archives
  apply together, and only if the result is valid. If not, nothing changes and the old skills
  keep serving. A pending archive that appears is added if it fits with what is served. If
  it overlaps, it stays pending and is retried each interval: served skills are never evicted.
  A rejected version is not remembered, so it is fetched again.
- **Moving a skill** from one archive to another works in either publish order. If the
  receiving archive is published first, it waits as pending (or keeps its old version) until the
  other one has dropped the skill.
- **Atomic swap:** a refresh builds the whole next state, then swaps it in once. A request
  sees one state from start to end. Each version is unpacked to its own directory under
  `/tmp/skills`, removed when the last request that uses it is done.
- **`/version`:** `curl -H 'Accept: application/json' "$URL/version"` returns the build SHA and
  one entry per archive: `loaded` with skill set name, version, ETag and skill count, or
  `pending`. It never shows the archive's location or an error text. Those are in the logs
  (`skill archive not loaded yet`, `skills refresh failed`).

With `SKILLS_REFRESH_SECS=0` no archive is retried, so the function refuses to start if any
archive is pending.

## Skill sets found by prefix

With `skills_keys`, a new skill set means a change in Terraform, in the upload role and in the
publisher. With `skills_prefix` the server finds them itself: every `<prefix><name>.tar.gz`
directly under the prefix is one skill set. Set the same prefix in both Terraform roots:

```bash
terraform -chdir=terraform apply -var skills_source=s3 -var skills_prefix=skillsets/
terraform -chdir=terraform/bootstrap apply -var skills_prefix=skillsets/   # GitLab role, see Publish from GitLab
terraform -chdir=terraform output -raw skills_s3_prefix   # s3://<bucket>/skillsets/
```

Terraform sets `SKILLS_S3_PREFIX` and grants the function `s3:GetObject` under the prefix and
`s3:ListBucket` for exactly that prefix. The [rules](#rules) all apply. In addition:

- **Listing:** the server lists the prefix at cold start and before each refresh. Other objects,
  and tarballs in sub-folders, are ignored. Name each tarball after its skill set; the manifest
  name is still what identifies it.
- **New tarball:** admitted at the next refresh like a pending archive. If it clashes, it stays
  pending and never evicts a served skill.
- **Deleted tarball:** its skill set is no longer served from the next refresh on. Restore the
  object version to bring it back.
- **Listing problems:** at cold start, a listing that fails, is empty or holds more than 16
  tarballs stops the start. On a refresh it keeps the current skill sets and logs a warning.
- **`/version`:** slots are numbered in key order at cold start; a tarball added later gets the
  next number, and numbers are not reused until the next cold start.
