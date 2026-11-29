# Issue Tracking

The project tracks work in GitHub Issues on this repository.

- Use the `gh` CLI for every issue interaction.
- Read: `gh issue view <number>`. List: `gh issue list`.
- Create: `gh issue create --title "<title>" --body-file <file> --label <label>`.
- Labels are the GitHub defaults: `bug`, `enhancement`, `documentation`, `question` and others. List them with `gh label list`.
- An issue is optional for a change. When one exists, it states the change goal. Reference it as `Closes #<issue>` in the pull request body. See [version control](VERSION_CONTROL.md).

## Dependency updates

- Once PR #1 merges, Renovate opens pull requests for dependency updates on `renovate/*` branches.
  Then do not open issues or manual pull requests for updates that Renovate handles.
- Until then, update dependencies by hand through a normal pull request.

<!-- TODO(owner): Renovate is not active yet. Its onboarding pull request #1 ("Configure Renovate", adds `renovate.json`) is open. Update this section once it merges. -->
<!-- TODO(owner): no issue templates, milestones or project boards exist. Add them here if the team adopts them. -->
