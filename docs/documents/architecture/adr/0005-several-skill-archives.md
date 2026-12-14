# ADR-0005: Serve several skill archives, each one skill set, with no skill in common

**Date**: 2026-12-12
**Status**: accepted
**Deciders**: Antonio Murgia

Issue: [#38](https://github.com/tmnd1991/serverless-skills/issues/38)

## Context

ADR-0003 made the skills root one skill set and said a later step may publish each skill set as
its own tarball. The server could load one archive. A team that owns several sets had to merge
them into one tarball.

Constraints from the user:

- Several archives, each one a different skill set.
- After the manifest filtering, no skill may be in more than one archive. A skill may be in an
  archive that its manifest filters out. Any overlap aborts the load.
- An archive that cannot be fetched at cold start does not stop the server. Its skills are
  served when it appears. A late archive that clashes with skills already served is handled
  without evicting them.
- A duplicate skill inside one archive aborts. A skill set without skills aborts.
- Clients select skill sets with `skills=@<skillset>`: exact skill set names, no patterns. Tokens
  are additive (issue #43): skill names and globs add skills from every skill set.
- `/version` lists the loaded and the pending archives.

## Decision

**Configuration.** `SKILLS_S3_URIS` (Terraform `skills_keys`) and `SKILLS_DIRS` take comma-separated
lists of at most 16 distinct entries. They exclude `SKILLS_S3_URI` and `SKILLS_DIR`, which keep
their meaning. The plural variables mean several-archive mode: every archive needs a
`skillset.yaml`, and its `name` is the skill set's identity.

**What overlaps.** After filtering, two member skills of different archives overlap when their
names are equal after NFKC and lowercasing (`NameKey`). rmcp requires a skill's name to equal
the last segment of its URI, so equal names cover equal URI paths. Member skill roots nested
across archives (`skill://a` and `skill://a/b`) also overlap: the bundle of `a` would carry
files that the URI `a/b` routes to another archive. Nesting inside one archive is unchanged.
Skills the manifest filters out are ignored, so one archive may hold a skill that another
serves. `?skills=` is per request and plays no part.

**Skill set names** are unique under the same key. In several-archive mode a name may not contain
whitespace or any of `, ! @ * ? [ ] { } \`, so `@name` selects it exactly.

**Snapshot.** The served state is one immutable `Snapshot`: the loaded `Skillset`s, the pending
archives, and a map from member skill roots to their skill set. A refresh builds the next snapshot
beside the current one and swaps it in once. A request takes one snapshot and reads only from it.
Each version is unpacked into its own directory (`/tmp/skills/<slot>-<n>`). The directory is
removed when the last holder of the snapshot is gone. This replaces the in-place
`SkillCatalog::reload` and the `remove_dir_all` plus `rename` of the root.

**Cold start.** All archives are fetched and loaded in parallel. A failure to fetch or unpack
(including a corrupt tarball or one over its share of the size limit) leaves the archive
pending. A content failure after the unpack (invalid or missing manifest, no skills, duplicate
inside), an overlap among the archives that loaded, or a total over the limit stops the start.
If nothing loads, the start fails, so the recovery by a fresh cold start still holds.
A refresh that times out does not cancel its fetches: an unpack runs on a blocking thread that
cannot be stopped, so each fetch finishes and then removes its directory.

**Refresh.** Each archive is fetched with its own ETag. Updates of served archives are checked
together: all apply or none. Archives that were not served are then admitted one at a time in
configuration order, each only if it fits with what is served. What is served is never evicted.
The ETag of a version is recorded only when it is served, so a refused version is fetched again.
A skill can move between archives in either publish order.

**Limits.** `SKILLS_MAX_MB` bounds the sum over all archives. Each fetch gets what the other
served archives leave, and the candidate's total is checked again before the swap.

**Client filter.** `RequestFilter` splits `?skills=` into `@name` tokens and patterns. Names select
skill sets (union, exact, case-insensitive). Patterns add skills by name from every skill set,
and `!` tokens subtract last: `@backend,!git-old` is all skills of `backend` minus `git-old`. A pattern character after `@`, an empty `@` or `!`, or an unknown
or pending skill set returns `-32602`. A plain skill name that no loaded skill has matches
nothing and is logged as a warning. The unknown
skill set message lists the loaded skill sets and counts the pending archives.

**`/version`.** The body stays the git SHA. With `Accept: application/json` it returns
`{"gitSha", "archives": [{slot, state, skillset, version, etag, skills} | {slot, state: "pending"}]}`.
The route is open, so it shows neither archive locations nor error text. Those are logged.

```mermaid
flowchart TD
    fetch["fetch every archive<br/>(own ETag, in parallel)"] --> load["load each new version"]
    load --> upd{"updates of served<br/>archives valid together?"}
    upd -- yes --> apply["use the new versions"]
    upd -- no --> keep["keep the served versions<br/>(ETags not recorded)"]
    apply --> late["admit pending archives<br/>one by one, in order"]
    keep --> late
    late --> fits{"fits with<br/>what is served?"}
    fits -- yes --> add["add it"]
    fits -- no --> pend["stays pending, logged"]
    add --> swap["swap the snapshot"]
    pend --> swap
```

## Alternatives Considered

### Alternative 1: Merge archives at publish time

- Pros: the server stays as it was.
- Why rejected: every team would need one tarball and one pipeline, and a clash would appear only
  when someone publishes.

### Alternative 2: Strict cold start

- Pros: a missing archive is loud; the served set is always the configured set.
- Cons: one missing archive takes every archive down.
- Why rejected: the user chose a lenient start. A pending archive is logged and visible on
  `/version`.

### Alternative 3: Evict a served skill when a late archive claims it

- Why rejected: a publish to one archive would silently remove a skill that clients use.

### Alternative 4: All-or-nothing refresh across served and new archives

- Pros: simpler rule.
- Cons: a clash in a new archive would block unrelated updates.
- Why rejected: the new archive is judged alone; updates of served archives stay one group.

### Alternative 5: A config label per archive instead of the manifest name

- Why rejected: two names to keep in sync. The manifest name is already required and versioned
  with the skills.

## Consequences

### Positive

- Teams publish their own tarball. Overlaps are found by the server before they are served.
- A refresh is atomic across archives, and `/bundle` always reads the files of the snapshot it
  matched. The earlier window between the file swap and the catalog reload (ARCHITECTURE R12)
  is gone.
- The error names every clash, the archives, and the manifest line that fixes it.

### Negative

- A cold start can serve fewer skills than configured until a pending archive appears.
- A refused archive is downloaded again every interval.
- Every version is a directory under `/tmp`, so the disk need is still about twice the limit.
- A skill set with no skills now fails the load in single-archive mode too, and so does a
  duplicate skill name inside one archive.
- In several-archive mode skill set names are restricted. A manifest that was valid alone may
  need a new name.
- The `BundleConfig::skills_root` field and the `SkillSource` trait changed: `root` is gone,
  `fetch` takes the destination, and `Refresher::new` became `Refresher::start`.

### Risks

- A name collision after NFKC may surprise a publisher. The message prints both spellings.
- Nothing serves two skill sets that want the same skill name. They must rename it or filter it
  out of one.
