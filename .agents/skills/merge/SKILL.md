---
name: merge
description: >-
  Merge the current change into main of the serverless-skills repository (tmnd1991/serverless-skills) through a squash-merged pull request. Invoke only when the user has explicitly requested merging or landing the change, for example via /merge or Merge Change. Do not invoke for review, preparation, passing checks or skill installation.
disable-model-invocation: true
metadata:
  delta-action: land
---

# Merge

Land the current change on `main` of this repository. Invocation is the merge request: do not ask again whether to merge. Stop only for genuine blockers. If blocked, report that the changes have **not merged** and why.

Policy source: `agent-instructions/VERSION_CONTROL.md`, `agent-instructions/CODING_GUIDELINES.md` (§ Project Commands, § Definition of Done), `.github/pull_request_template.md`.

## 1. Preflight

- `gh auth status` must succeed (`gh` is the required tool for all GitHub interaction; source: VERSION_CONTROL.md § Tools).
- `git status` and `git branch --show-current`.
- If on `main`, create a topic branch `<type>/<short-topic>` (kebab-case; types `feat`, `fix`, `refactor`, `test`, `docs`, `chore`, `build`, `ci`) before committing. Never commit to `main`.
- Never create or push to `renovate/` branches by hand.
- Commit uncommitted work that belongs to the change. Leave unrelated files out. Commit subject: plain imperative sentence, capitalised, no trailing period, no Conventional Commits prefix. Body explains why. Use `git commit -m`, never an interactive editor.

## 2. Sync with main

- `git fetch origin`, then `git rebase origin/main` (non-interactive).
- Conflicts: resolve automatically when the intended result is clear, preserving unrelated work from both sides. Pause and report on ambiguous intent, unsafe changes or anything that would drop someone else's work. After resolving, `git rebase --continue` with `GIT_EDITOR=true`.

## 3. Local verification

Source: CODING_GUIDELINES.md § Project Commands; `scripts/check-full.sh`.

- Run `nix-shell --run scripts/check-full.sh`, or `scripts/check-full.sh` directly when `IN_NIX_SHELL` is set.
- Skip it when no changed file is under the paths the gates read: `src tests skills schemas scripts terraform lambda build.rs shell.nix *.toml Cargo.lock .github/workflows/check.yml` (source: `.github/workflows/check.yml`, `changes` step). Example: docs-only change.
- A failure caused by the change: fix it, re-run. A failure with unclear cause: stop and report.
- Re-run after any conflict resolution that touched gated paths.
- A local pass does not replace the remote checks in step 5.

## 4. Definition of Done

Source: CODING_GUIDELINES.md § Definition of Done.

- `README.md`, `CONTRIBUTING.md`, `AGENTS.md`, `docs/` and sample skills in `skills/` must describe the repository as it is after the merge. Update them if the change makes them stale.
- An architectural decision taken or changed must be recorded as an ADR in `docs/documents/architecture/adr/` (new, updated or superseded).

## 5. Publish and wait for checks

- `git push --force-with-lease -u origin HEAD` (force only after a rebase of your own topic branch).
- Reuse an existing PR for the branch (`gh pr view`), otherwise create one:
  `gh pr create --base main --title "<subject>" --body-file <file>`.
  - Title: plain imperative sentence, same rules as commit subjects. No task prefix, no issue number. It becomes the squash commit subject.
  - Body: follow `.github/pull_request_template.md`. Delete sections that do not apply and the HTML comments. List the commands run and their results under "How this feature was tested". Include `Closes #<issue>` only when an issue exists, otherwise delete "Related issue". Link the plan under `backlog/done/` only if one exists.
  - Write the body file in the session scratch space, not in the repository.
- Required checks: `gh pr checks <number> --watch`. Then confirm every check, including `check-full`, passed against the PR's current head SHA (`gh pr view <number> --json headRefOid,statusCheckRollup`). Pending, failing, missing, skipped-by-error or stale (older SHA) checks are not success. Never merge on them.
- `check-full` passes without running the gates on PRs that change no gated file; that is a pass.
- On a failing check: read the log (`gh run view --log-failed`), fix a clear cause, push, and wait again. Otherwise stop and report.
- Re-fetch and check whether `origin/main` moved. If so, rebase, push and wait again.

## 6. Merge

- Only squash merge is allowed: `gh pr merge <number> --squash --delete-branch`.
- `main` has no classic branch protection; verify rulesets or reviews at run time via the merge result. If GitHub rejects the merge (required reviews, rulesets, failing checks), report that nothing merged. Never use `--admin` or bypass protections.

## 7. Verify result

- `gh pr view <number> --json state,mergeCommit` shows `MERGED`.
- `git fetch origin`, then confirm `origin/main` contains the squash commit `<title> (#<number>)` (`git log origin/main -3 --oneline`).
- Remove the local topic branch if possible (switch to `main`, `git pull --ff-only`, `git branch -D <branch>`). If a worktree holds `main`, skip this and say so.
- Report the merged PR number and commit.
