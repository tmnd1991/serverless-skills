# Version Control

The repository is hosted on GitHub. It follows trunk-based development on `main`.

## Branches

- `main` is the default and only long-lived branch.
- Every change starts on a short-lived topic branch from `main`.
- Name topic branches `<type>/<short-topic>`, in kebab-case. Examples: `feat/skill-filter`, `feat/entra-auth`.
- Types: `feat`, `fix`, `refactor`, `test`, `docs`, `chore`, `build`, `ci`.
- Renovate owns branches under `renovate/`. Do not create or push to them by hand.
- The repository has no release branches and no tags.

## Commits

- Write the subject as a plain imperative sentence. Capitalise the first word. No trailing period.
- Do not use Conventional Commits prefixes (`feat:`, `fix:`).
- Examples from history: `Serve build git SHA at /version, add deploy.sh, drop publish-skills.sh`, `Use nix for builds`.
- The body explains why, not what. The diff shows what.
- Topic-branch commits are squashed on merge. Their messages do not reach `main`.

## Pull requests

- Every change reaches `main` through a pull request against `main`.
- Only squash merge is allowed. Each pull request becomes one commit on `main`.
- GitHub uses the pull request title as the commit subject and appends ` (#<number>)`. Example: `Filter skills per client with ?skills= glob patterns (#2)`.
- GitHub uses the pull request body as the commit body.
- So the pull request title follows the commit subject rules above. Do not add a task prefix or a past-tense action prefix. This rule overrides the title format in lab-complete-a-task.
- Pull requests follow the template in [.github/pull_request_template.md](../.github/pull_request_template.md).
- GitHub does not delete merged branches automatically. Merge with `gh pr merge <number> --squash --delete-branch`.

<!-- TODO(owner): `main` has no branch protection and no required reviews. State who may merge, and whether agents may merge. -->

## Task reference

- Task reference: optional.
- Format: a GitHub issue, referenced as `Closes #<issue>` in the pull request body. GitHub closes the issue on merge.
- Do not put the issue number in the pull request title or branch name.
- When no issue exists, delete the "Related issue" section of the template. There is no fallback prefix.

## Tools

- Use the `gh` CLI for every GitHub interaction: pull requests, issues, reviews and checks.
- Create: `gh pr create --base main --title "<subject>" --body-file <file>`.
- Inspect: `gh pr view <number>`, `gh pr diff <number>`, `gh pr checks <number>`.
- Review: `gh pr review <number> --approve | --request-changes --body "<summary>"`.
- Line comments: `gh api repos/{owner}/{repo}/pulls/<number>/comments` with `commit_id`, `path`, `line` and `body`.
- The `Check` workflow runs `scripts/check-full.sh` on pull requests and on pushes to `main` that change a file the gates read. Otherwise it passes without running them. `gh pr checks` reports its result. See [CODING_GUIDELINES.md](CODING_GUIDELINES.md#project-commands).
