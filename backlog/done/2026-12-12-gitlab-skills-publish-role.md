# Manage the GitLab skills publish role in terraform/bootstrap

## Goal

A GitLab pipeline publishes `skills.tar.gz` to the skills bucket through OIDC. Its AWS role and OIDC
provider were created by hand. Manage both in `terraform/bootstrap/`, without a break in publishing.

## Current state

- `terraform/bootstrap/` creates only the GitHub OIDC provider and the deploy role (#36).
- The maintainer's AWS account already has the `gitlab.com` OIDC provider and the role
  `gitlab-skills-s3-upload`. Only this role trusts the provider (checked 2026-12-12).
- The role trusts one GitLab project on branch `main`. Its inline policy `skills-upload` allows only
  `s3:PutObject` on `skills.tar.gz`. No managed policy is attached. These permissions are sufficient.
- README shows how to publish from GitHub Actions only. Its two upload commands stream `tar` into
  `aws s3 cp`. If `tar` fails midway, a truncated tarball can replace the good one.

## Approach

Add the provider, the role and the inline policy to `terraform/bootstrap/`. Create them only when
the new variable `gitlab_project` is set. Define them exactly as they exist, then import them.

- **Role and policy names are fixed** to `gitlab-skills-s3-upload` and `skills-upload`. Another role
  name would replace the role and change the ARN that GitLab uses.
- **The trusted branch is fixed to `main`** and the object key to `skills.tar.gz`.

Rejected alternatives:

- **Main module:** CI applies it, and the deploy role cannot write IAM.
- **`import` blocks in the module:** they fail for users who do not have the role yet. README gives
  `terraform import` commands instead.
- **Reference the provider with a data source:** only this role uses it, so one module can own it.

## Impact

| Component | Impact | Files |
|---|---|---|
| Bootstrap module | 3 optional resources, variable `gitlab_project` (default `null`), output `gitlab_publish_role_arn` | `terraform/bootstrap/{main,variables,outputs}.tf`, `terraform.tfvars.example` |
| Docs | GitLab setup, import commands and job example; safe upload commands | `README.md`, `docs/ARCHITECTURE.md` |

No breaking change. The main module, the server and the deploy role do not change.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Apply without import: AWS rejects the existing provider and role names | Med | Low | README puts the import before the apply |
| The definition differs from the real role, and the apply breaks publishing | Low | Med | AC-2: the plan after import changes only tags |
| `terraform destroy` on the bootstrap module also removes GitLab publishing | Low | Med | README states it |

## Acceptance criteria

### AC-1: GitLab is optional
**Given** the applied bootstrap state and `gitlab_project` unset
**When** `terraform plan` runs
**Then** it reports no resource changes

### AC-2: The existing role is adopted in place
**Given** `gitlab_project` set to the existing project, and the provider, role and inline policy imported
**When** `terraform plan` runs
**Then** it reports 0 to add and 0 to destroy, and the only resource changes are tags

### AC-3: Publishing still works
**Given** the applied change and an unchanged `AWS_ROLE_ARN` in GitLab
**When** the GitLab job runs on `main`
**Then** it uploads a new version of `skills.tar.gz`

### AC-4: A failed tar uploads nothing
**Given** the upload commands in README
**When** `tar` fails
**Then** `aws s3 cp` does not run

### AC-5: Quality gates
**Given** the change
**When** `nix-shell --run scripts/check-full.sh` runs
**Then** it exits 0

AC-1 to AC-3 need AWS admin credentials or GitLab access, so the maintainer runs them.

## Tasks

- [x] T1: add `gitlab_project`, the 3 resources and the output to `terraform/bootstrap/` (AC-1, AC-2, AC-5)
- [x] T2: README: GitLab setup, `terraform import` commands, job example, safe upload commands; add the
  role to the publisher row in ARCHITECTURE (depends on T1; AC-4)
- [ ] T3: maintainer imports, reviews the plan and applies (depends on T1; AC-1, AC-2)
- [ ] T4: maintainer runs the GitLab job (depends on T3; AC-3)

## Out of scope

- The job and script in the GitLab repository. The maintainer fixes the streamed upload there.
- Self-managed GitLab, other branches, and more than one GitLab project.
- A GitHub Actions role to publish skills.
