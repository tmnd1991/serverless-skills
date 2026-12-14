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
- Schema first: a JSON Schema in this repository defines the format and is published on GitHub.
  The Rust types are generated from it at build time.
- The README tells publishers to start the manifest with a `yaml-language-server` schema comment.

## Decision

The server reads an optional `skillset.yaml` at the skills root, next to the skill folders:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/tmnd1991/serverless-skills/main/schemas/skillset.v1.schema.json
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
  `?skills=` chooses among the skills the manifest serves and cannot add a hidden one.
- **Validation.** Unknown fields, a `manifestVersion` other than `1`, a blank `name` or
  `version`, an empty `skills` list and an invalid glob make the manifest invalid. An empty list
  is refused because the pattern rules would read it as "every skill".
- **Failure.** An invalid manifest fails like any other bad skills root: a cold start does not
  start, and a refresh keeps the old skills and skill set. The manifest is read before the
  skills reload, so a bad manifest never pairs new skills with the old skill set.
- **Scope.** `name` and `version` are checked and then dropped. `manifestVersion` lets the format
  change later without guessing.
- **Schema.** `schemas/skillset.v1.schema.json` is the source of truth. Its `$id` is its raw URL
  on the `main` branch of the public GitHub repository. A new format gets a new file
  (`skillset.v2.schema.json`) and a new `manifestVersion`.
- **Generated types.** `build.rs` turns the schema into Rust types with `typify`. The generated
  code enforces unknown fields, `const: 1`, the required fields and the `\S` patterns. It ignores
  `minItems`, so Rust checks the non-empty `skills` list. Rust also checks the glob syntax, which
  a schema cannot express.
- **Parser.** `yaml_serde`, which rmcp already uses for `SKILL.md` frontmatter, wrapped in
  `serde_path_to_error` so an error names the field. The generated checks alone report only
  `invalid value`.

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

### Alternative 3: Hand-written Rust types plus a test against the schema

- Pros: no generator and no build-time dependencies.
- Cons: two definitions of the format; only the test keeps them in step.
- Why rejected: the user chose schema first with generated types.

### Alternative 4: Generate the schema from Rust types with `schemars`

- Pros: one definition, in Rust.
- Cons: the Rust code, not the published schema, would be the contract.
- Why rejected: the user chose schema first.

### Alternative 5: TOML or JSON

- Pros: no implicit typing of unquoted values. In YAML, `version: 1.10` stays text only because
  the parser fills a string field.
- Why rejected: the user chose YAML.

## Consequences

### Positive

- The publisher, not each client, decides which skills of a root are served.
- The format carries its own version, so it can evolve.
- Editors and CI validate manifests against the same schema the server is generated from.
- Roots without a manifest behave as before.

### Negative

- Build-time dependencies: `typify`, `schemars` 0.8, `syn`, `prettyplease`. `version-ranges`, a
  dependency of typify, is MPL-2.0; `deny.toml` allows that license for this crate only, because
  it is not linked into the binary.
- Runtime dependencies used only by the generated code: `regress` and `json-serde`.
  cargo-machete cannot see that use and ignores both.
- The generated code uses `LazyLock` and `unwrap()`, which the crate lints forbid. A scoped
  `#[expect]` on the generated module allows them. A schema without `pattern` would leave the
  expectation unfulfilled and fail the build, so the attribute must change with the schema.
- A skill outside the skill set still ships in the tarball and still counts toward
  `SKILLS_MAX_MB`.
- `/bundle/{name}` does not check the skill set, as it does not check `?skills=`: the server signs
  URLs only for visible skills.
- Between the skills reload and the skill set swap, a request can see the new skills with the
  old skill set. The skill set only narrows visibility, so this is accepted.

### Risks

- The schema URL works only after the change reaches `main`. Renaming the repository or the
  branch breaks the `$id` and every manifest that points to it.

- Text comparison orders `1.10.0` before `1.9.0`. Publishers must choose sortable versions,
  for example zero-padded numbers or dates.
- The skill set is not access control. Any valid token sees every skill set member.
