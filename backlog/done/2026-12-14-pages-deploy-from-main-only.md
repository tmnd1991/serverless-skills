# Deploy Pages only from main and pin workflow actions

Issue: #57

## Goal

Only code merged to `main` may publish to GitHub Pages. Every action in the workflows must be pinned
to a commit SHA, so a moved tag cannot run new code in our jobs.

## Current state

- `.github/workflows/pages.yml` runs on `pull_request` and `workflow_dispatch`. All seven recorded
  `github-pages` deployments came from topic branches. Nothing deploys on a push to `main`.
- The `github-pages` environment allows "protected branches" only. `main` is protected by a ruleset,
  not by classic branch protection. GitHub documents that this option lets all branches deploy when no
  branch protection rule exists, so it may not block anything here. This is not tested. The
  `production` environment uses custom branch policies instead.
- `pages.yml` and `check.yml` use floating tags. `deploy.yml` already pins SHAs with a `# vN` comment.
- `agent-instructions/DOCS_GUIDELINES.md` already says that Pages publishes on push to `main`. This
  change makes that true.
- The knowledge base has no fact or document about Pages deployment rules.

## Approach

Change the trigger, restrict the environment to `main`, and pin the actions.

The issue offers the trigger change or the environment restriction. Do both: a branch in this
repository can edit `pages.yml` and restore the `pull_request` trigger, so only the environment rule
enforces the limit. The trigger change is still needed, because otherwise no merge publishes the site.

Rejected: trigger change only (bypassed as above); environment change only (the site never updates
automatically, and pull requests that touch `site/` get a failed run).

## Impact

| Component | Impact | Files |
|---|---|---|
| Pages workflow | Trigger is push to `main`; four actions pinned; "Temporary" header comment removed | `.github/workflows/pages.yml` |
| Check workflow | Three actions pinned; behaviour unchanged | `.github/workflows/check.yml` |
| Repository settings | `github-pages` environment accepts only `main` | none (GitHub API) |

Pull requests no longer publish the site before merge. This is the purpose of the issue.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| The push trigger or environment rule blocks the first deploy from `main` | Low | Low | The merge changes `pages.yml`, so it starts a run. Check it (AC-1). The live site stays up on failure. |
| Pinned actions miss security fixes | Low | Low | Renovate covers GitHub Actions and reads the `# vN` comment. |

## Acceptance criteria

### AC-1: A merge to main publishes
**Given** a push to `main` that changes `site/**` or `.github/workflows/pages.yml`
**When** the push lands
**Then** the `Pages` workflow runs with event `push` and succeeds

### AC-2: A pull request does not publish
**Given** a pull request that changes `.github/workflows/pages.yml`
**When** it is opened
**Then** no `Pages` run starts and no `github-pages` deployment is created for its branch

### AC-3: The environment rejects other branches
**Given** the `github-pages` environment with `main` as its only branch policy
**When** `gh workflow run pages.yml --ref <topic-branch>` runs
**Then** the deploy job fails on the environment protection rule and nothing is published

### AC-4: All actions are pinned
**Given** the files in `.github/workflows/`
**When** `grep -nE 'uses:' .github/workflows/*.yml | grep -vE '@[0-9a-f]{40} # v'` runs
**Then** it prints nothing

### AC-5: The gates still pass
**Given** the pull request for this change
**When** the `Check` workflow runs with the pinned actions
**Then** `check-full` succeeds and the gates are not skipped

## Tasks

- [x] T1: In `pages.yml`, replace `pull_request` with `push` on `branches: [main]`. Keep the `paths`
  filter and `workflow_dispatch`. Remove the "Temporary" comment line. Satisfies AC-1, AC-2.
- [x] T2: Pin the actions in `pages.yml` and `check.yml`. Satisfies AC-4, AC-5. SHAs resolved on
  2026-12-14:
  - `actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7`
  - `actions/configure-pages@45bfe0192ca1faeb007ade9deae92b16b8254a0d # v6`
  - `actions/upload-pages-artifact@fc324d3547104276b827a68afc52ff2a11cc49c9 # v5`
  - `actions/deploy-pages@368f82528645a54fb793d4d04e342629a3f51346 # v5`
  - `cachix/install-nix-action@382a9ed9481c7c1f94f68b72ef105b3417c73877 # v32`
  - `hashicorp/setup-terraform@dfe3c3f87815947d99a8997f908cb6525fc44e9e # v4`
- [x] T3: Through `gh api`, switch the `github-pages` environment to custom branch policies and add
  `main` as the only one. Satisfies AC-3.
- [ ] T4: Open the pull request with `Closes #57` and check AC-2, AC-3 and AC-5 on its branch
  (depends on T1 to T3). Check AC-1 after the merge.

## Out of scope

- Preview deployments for pull requests.
- The repository setting that requires SHA pinning, and a Renovate preset that enforces it.
- The outdated note in `VERSION_CONTROL.md` that says `main` has no branch protection.
