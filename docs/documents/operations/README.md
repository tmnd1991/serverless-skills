# Operations

How to configure, run, deploy and maintain the server.

| | |
|---|---|
| Source | The code of this repository and the former `README.md` |
| Last update | 2026-12-14 |
| Scope | Server maintainers. To write skills or connect clients, see [usage](../usage/README.md). |

| Node | When to read it |
|---|---|
| [configuration.md](configuration.md) | You need an environment variable, its default or its limits |
| [local-development.md](local-development.md) | You run, call or build the server on your machine |
| [deploy.md](deploy.md) | You deploy with Terraform, set up its state or test a deployment |
| [deploy-from-github-actions.md](deploy-from-github-actions.md) | You set up or debug the deploy workflow and its AWS role |
| [skills-from-s3.md](skills-from-s3.md) | You change skills without a redeploy, or a tarball is too large |
| [publish-from-gitlab.md](publish-from-gitlab.md) | A GitLab project publishes skills to the S3 bucket |
| [entra-id.md](entra-id.md) | You set up the Entra ID login, or debug a `401`, `403` or `503` |
| [maintenance.md](maintenance.md) | You rotate a secret, pin the allowed hosts or count skill use |
