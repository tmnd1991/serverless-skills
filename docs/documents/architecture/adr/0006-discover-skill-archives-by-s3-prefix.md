# ADR-0006: Discover skill archives by listing an S3 prefix

**Date**: 2026-12-13
**Status**: accepted
**Deciders**: Antonio Murgia

Issue: [#40](https://github.com/tmnd1991/serverless-skills/issues/40)

## Context

ADR-0005 lets one server serve several archives, named in `SKILLS_S3_URIS` (Terraform
`skills_keys`). Adding a skill set then means editing three lists that must agree:

1. the keys the GitLab upload role in `terraform/bootstrap` may write;
2. `skills_keys` in `terraform/`, which becomes `SKILLS_S3_URIS`;
3. the publisher pipeline, which must know which folder becomes which key.

The user wants the skill sets listed in one place: the publisher repository.

## Decision

**Settings.** `SKILLS_S3_PREFIX=s3://bucket/prefix/` (Terraform `skills_prefix`) serves every
`<prefix><name>.tar.gz` directly under the prefix. At most one of `SKILLS_S3_URI`,
`SKILLS_S3_URIS` and `SKILLS_S3_PREFIX` may be set; with more than one the server does not start.
`SKILLS_S3_URI` keeps its single-archive meaning, and `SKILLS_S3_URIS` stays for pinned lists.

**Listing.** The server calls `ListObjectsV2` with the prefix and delimiter `/` at cold start and
before each refresh. Keys that do not end in `.tar.gz`, or lie in a sub-folder, are ignored. Each
listed key is then an archive exactly like an entry of `SKILLS_S3_URIS`: same validation, own
ETag, same late-admission and no-eviction rules (ADR-0005).

**Slots.** At cold start the keys are sorted and numbered from 0. A key that appears later gets
the next unused number. A slot is never reused while the process runs, so a key that is deleted
and published again is a new archive.

**Deletion.** A key that is no longer listed leaves the catalog at that refresh. Its skills stop
being served and its directory is removed once no request holds it. Its skills are free for
other archives in the same round.

**Listing failures.** At cold start, a failed listing, an empty one, or one over 16 archives stops
the start. On a refresh, each of them keeps the current archives, which are still refreshed,
and logs a warning. An empty prefix during a refresh is far more likely a wrong permission or a
publishing mistake than an intent to serve nothing.

**Publisher.** The pipeline builds one tarball per skill set folder and syncs them to the prefix,
deleting tarballs whose folder is gone. The bootstrap role, given the same `skills_prefix`, may
put, delete and list `<prefix>*.tar.gz` and nothing else.

## Alternatives Considered

### Alternative 1: A wildcard upload role only

- Pros: no server change.
- Why rejected: `skills_keys` and the pipeline would still have to match.

### Alternative 2: A manifest of manifests (one index object naming the tarballs)

- Pros: one `GetObject` instead of a `ListObjectsV2`; a deliberate publish step.
- Why rejected: the index is one more list, now in S3, and must be kept consistent with the
  tarballs by the pipeline.

### Alternative 3: Keep serving a deleted key until a restart

- Why rejected: deleting the folder in the publisher repo should remove the skill set. Rollback
  is a restore of the object version.

## Consequences

### Positive

- Adding or removing a skill set is a change in the publisher repository only.
- No Terraform apply or redeploy to add a skill set.

### Negative

- The function needs `s3:ListBucket` on the prefix, and each refresh makes one more S3 call.
- Any `.tar.gz` someone uploads under the prefix becomes a skill set candidate. The validation of
  ADR-0005 still applies: it never evicts a served skill, and a broken one stays pending.
- Deleting a tarball by mistake removes its skills at the next refresh, until its version is
  restored.
- Slot numbers on `/version` depend on the order keys appeared since the cold start.
