---
name: AWS documentation implies that ReadOnlyAccess can read SSM SecureString parameters under the default key, but not Secrets Manager values
description: Decides between SSM and Secrets Manager when read-only principals must not see a secret.
type: gotcha
verified: 2026-12-14
---

## The fact

The AWS managed policy `ReadOnlyAccess` (v193) allows `ssm:Get*`, `ssm:Describe*` and `ssm:List*` on
every resource. For Secrets Manager it allows only `secretsmanager:Describe*`,
`secretsmanager:GetResourcePolicy` and `secretsmanager:List*`. It allows neither
`secretsmanager:GetSecretValue` nor `kms:Decrypt`.

A `SecureString` parameter also needs `kms:Decrypt` to be read. The Systems Manager documentation says
that the default key (`aws/ssm`) has Decrypt permission for all IAM principals within the account. No
access policy can be set on that key.

Together, these sources mean that a `SecureString` under the default key is no secret from a
`ReadOnlyAccess` principal. A customer-managed KMS key or Secrets Manager closes that gap.

## Why it matters

Moving a secret from a Lambda environment variable to an SSM `SecureString` with the default key does
not hide it from read-only users of the account.

## How this was verified

2026-12-14, by reading the documentation. Not tested with a live `ReadOnlyAccess` principal.

- <https://docs.aws.amazon.com/aws-managed-policy/latest/reference/ReadOnlyAccess.html>: the policy JSON.
- <https://docs.aws.amazon.com/systems-manager/latest/userguide/sysman-paramstore-access.html>, found
  through a web search: the Decrypt permission of the default key.
- <https://docs.aws.amazon.com/kms/latest/developerguide/services-parameter-store.html>: "To decrypt
  either type of `SecureString` parameter value, the user needs `kms:Decrypt` permission" and "you
  cannot establish access control policies for the default `aws/ssm` KMS key".
