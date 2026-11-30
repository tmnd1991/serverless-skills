---
name: An Entra app role value cannot match an exposed scope value of the same app, even with different case
description: Explains "It contains duplicate value" when creating an app role.
type: gotcha
verified: 2026-11-29
---

## The fact

On an app registration exposing scope `skills.read`, creating an app role with value `Skills.Read`
fails with `Failed to update <app> application. Error detail: It contains duplicate value. Please Provide unique value.`
Value `Skills.Reader` succeeds.

## Why it matters

Setup docs must use distinct role and scope values.

## How this was verified

User report on 2026-11-29 of the error quoted above; role creation succeeded after renaming to
`Skills.Reader` (the role later appeared in the token's `roles` claim).
