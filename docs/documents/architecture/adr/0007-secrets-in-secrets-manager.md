# ADR-0007: Keep secrets in Secrets Manager and load them with a launcher script

**Date**: 2026-12-14
**Status**: accepted
**Amended**: 2026-12-19 by [ADR-0008](0008-authenticate-mcp-with-an-api-gateway-jwt-authorizer.md) (the bearer token secret is removed; the bundle signing key stays)
**Deciders**: Antonio Murgia

Issue: [#60](https://github.com/tmnd1991/serverless-skills/issues/60)

## Context

The bearer token and the bundle signing key were readable in the function configuration and in the
Terraform state. Lambda has no built-in way to inject secrets as environment variables at start-up.
The server must not depend on an AWS secret store.

## Decision

Terraform generates both values as ephemeral resources and stores them in Secrets Manager through
write-only arguments. `lambda/bootstrap`, a Bash script, reads pinned versions with
`curl --aws-sigv4`, exports them and `exec`s the server. Replacing a secret version rotates it and
all warm instances.

## Alternatives Considered

- **SSM with the default key**: readable with `ReadOnlyAccess`
  ([fact](../../../facts/aws-lambda/readonlyaccess-policy-can-read-ssm-securestring-parameters.md)).
- **SSM with a customer-managed key**: one more key and policy to maintain.
- **Fetching in the Rust server**: ties it to AWS.
- **AWS Parameters and Secrets extension**: an extra layer, with reported start-up errors.
- **Separate Rust launcher**: a second binary and an SDK dependency.

## Consequences

### Positive

- No secrets in the function configuration or the state.
- The server and local runs are unchanged.

### Negative

- Cold starts make two more calls, and fail if Secrets Manager is down.
- It costs about $0.80 per month.
- Secrets must be alphanumeric.
- Reading the token needs AWS access.
