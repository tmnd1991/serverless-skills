# ADR-0003: Describe the skill set with an optional `skillset.yaml` manifest

**Date**: 2026-12-12
**Status**: accepted
**Deciders**: Antonio Murgia

## Context

The skills root (the bundled `skills/` folder or the S3 tarball) is one skill set. Nothing names
it, gives it a version, or says which of its skills to serve. Each client can narrow what it
sees with `?skills=`, but the publisher of the skills cannot.

Constraints from the user:

- The manifest is YAML.
- One manifest describes one skill set. A later step may publish each skill set as its own
  tarball. This ADR does not cover that step.
- The manifest has a version of its own format and a version of the skill set.
- The skill set version is free text. Publishers keep it comparable as text.
- Versions are not served, logged or compared yet.
- The manifest may list the skills of the skill set as globs. Without a list, every skill in the
  root is in the skill set.
- Without a manifest, the server works as before.

## Decision

The server reads an optional `skillset.yaml` at the skills root, next to the skill folders:

```yaml
manifestVersion: 1      # format of this file; only 1 is read
name: backend           # non-empty text
version: 2026.12.12     # non-empty text
skills:                 # optional globs; `!` excludes
  - git-*
  - aws-*
  - "!aws-legacy"
```

- **Membership.** `skills` uses the `?skills=` pattern rules, one pattern per list item. A skill
  outside the skill set is served as if it did not exist, on every MCP method. A request's
  `?skills=` narrows the skill set further.
- **Validation.** Unknown fields, a `manifestVersion` other than `1`, a blank `name` or
  `version`, an empty `skills` list and an invalid glob make the manifest invalid. An empty list
  is refused because the pattern rules would read it as "every skill".
- **Failure.** An invalid manifest fails like any other bad skills root: a cold start does not
  start, and a refresh keeps the old skills and skill set. The manifest is read before the
  skills reload, so a bad manifest never pairs new skills with the old skill set.
- **Scope.** `name` and `version` are checked and then dropped. `manifestVersion` lets the format
  change later without guessing.
- **Parser.** `yaml_serde`, which rmcp already uses for `SKILL.md` frontmatter. No new crate
  enters the dependency tree.

```mermaid
flowchart LR
    root["skills root"] --> m{"skillset.yaml?"}
    m -- no --> all["every skill"]
    m -- "yes, no skills" --> all
    m -- "yes, skills globs" --> some["matching skills"]
    all --> q["?skills= narrows"]
    some --> q
    q --> served["served skills"]
```

## Alternatives Considered

### Alternative 1: Several skill sets in one manifest, chosen with `?skills=@name`

- Pros: one root serves many curated sets; clients pick one by name.
- Cons: the user plans one tarball per skill set, so a multi-set format would change again.
- Why rejected: one manifest, one skill set matches the planned direction.

### Alternative 2: Skill set membership in each skill's frontmatter

- Pros: no extra file.
- Cons: no single place to review the set; depends on rmcp exposing extra frontmatter fields.
- Why rejected: the user chose a manifest.

### Alternative 3: TOML or JSON

- Pros: no implicit typing of unquoted values. In YAML, `version: 1.10` stays text only because
  the parser fills a string field.
- Why rejected: the user chose YAML.

## Consequences

### Positive

- The publisher, not each client, decides which skills of a root are served.
- The format carries its own version, so it can evolve.
- Roots without a manifest behave as before.

### Negative

- A skill outside the skill set still ships in the tarball and still counts toward
  `SKILLS_MAX_MB`.
- `/bundle/{name}` does not check the skill set, as it does not check `?skills=`: the server signs
  URLs only for visible skills.
- Between the skills reload and the skill set swap, a request can see the new skills with the
  old skill set. The skill set only narrows visibility, so this is accepted.

### Risks

- Text comparison orders `1.10.0` before `1.9.0`. Publishers must choose sortable versions,
  for example zero-padded numbers or dates.
- The skill set is not access control. Any valid token sees every skill set member.
