# Issue Tracking

The project tracks work in GitHub Issues on this repository.

- Use the `gh` CLI for every issue interaction.
- Read: `gh issue view <number>`. List: `gh issue list`.
- Create: `gh issue create --title "<title>" --body-file <file> --label <label>`.
- Labels are the GitHub defaults: `bug`, `enhancement`, `documentation`, `question` and others. List them with `gh label list`.
- An issue is optional for a change. When one exists, it states the change goal. Reference it as `Closes #<issue>` in the pull request body. See [version control](VERSION_CONTROL.md).

## Dependency updates

- Renovate opens pull requests for dependency updates on `renovate/*` branches. Its config is `renovate.json`.
- Do not open issues or manual pull requests for updates that Renovate handles.
- Renovate covers Cargo crates, GitHub Actions, the Rust toolchain, Terraform providers and the
  Lambda Web Adapter layer version (`lwa_layer_version` default in `terraform/variables.tf`).
  The layer version is read from the layer ARNs in the LWA README through a custom datasource.
- Update a dependency that Renovate does not cover by hand through a normal pull request.
<!-- TODO(owner): no issue templates, milestones or project boards exist. Add them here if the team adopts them. -->
