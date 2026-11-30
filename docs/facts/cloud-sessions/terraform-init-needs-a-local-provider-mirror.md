---
name: In a cloud session, terraform init needs a local provider mirror because registry.terraform.io is blocked
description: Run the Terraform gates in a cloud session without failing on provider downloads.
type: practice
verified: 2026-11-30
---

## The fact

The cloud-session proxy refuses `registry.terraform.io` (`CONNECT tunnel failed, response 403`), so
`terraform init` cannot download providers. `releases.hashicorp.com` is reachable. It serves both the
`terraform` binary and the provider zips.

Workaround:

1. Download `terraform_<version>_linux_amd64.zip` and each provider zip
   (`terraform-provider-<name>_<version>_linux_amd64.zip` for `aws`, `azurerm`, `archive`, `random`)
   from `https://releases.hashicorp.com/`.
2. Put the provider zips under `<mirror>/registry.terraform.io/hashicorp/<name>/`.
3. Write a CLI config file and point `TF_CLI_CONFIG_FILE` at it:

```hcl
provider_installation {
  filesystem_mirror {
    path    = "<mirror>"
    include = ["registry.terraform.io/hashicorp/*"]
  }
}
```

Then `terraform -chdir=terraform/<cloud> init -backend=false` and `scripts/check-full.sh` work
unchanged.

## Why it matters

Without the mirror, the Terraform part of `scripts/check-full.sh` cannot run in a cloud session.
The Definition of Done needs that gate.

## How this was verified

2026-11-30, in a cloud session: `curl https://registry.terraform.io/v1/providers/hashicorp/azurerm`
returned `CONNECT tunnel failed, response 403`. `curl https://releases.hashicorp.com/terraform/`
returned 200. With the mirror above (terraform 1.17.2, aws 6.74.0, azurerm 4.81.0, archive 2.8.1,
random 3.9.1), `terraform init -backend=false` and `terraform validate` succeeded for
`terraform/aws` and `terraform/azure`.
