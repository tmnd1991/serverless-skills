---
name: The provided.al2023 Lambda image ships bash and a curl that signs AWS requests with --aws-sigv4
description: Lets a bootstrap script call AWS APIs at cold start with no SDK, AWS CLI or layer.
type: reference
verified: 2026-12-14
---

## The fact

`public.ecr.aws/lambda/provided:al2023` (arm64) contains `bash` 5.2.15, `sed` and `curl` 8.21.0. This
`curl` supports `--aws-sigv4 "aws:amz:<region>:<service>"`. With temporary credentials, such as those
of a Lambda role, the request also needs the header `X-Amz-Security-Token`.

## Why it matters

A custom `bootstrap` script can read Secrets Manager before it starts the server. Without this, the
function needs an SDK, a second binary or an extension layer.

## How this was verified

2026-12-14, with fake credentials in the image:

```bash
docker run --rm --platform linux/arm64 --entrypoint /bin/bash public.ecr.aws/lambda/provided:al2023 -c '
printf "user = \"AKIDEXAMPLE:secret\"\nheader = \"X-Amz-Security-Token: t\"\n" |
  curl -sS -K - --aws-sigv4 "aws:amz:eu-west-1:secretsmanager" \
    -H "X-Amz-Target: secretsmanager.GetSecretValue" -H "Content-Type: application/x-amz-json-1.1" \
    -d "{\"SecretId\":\"x\"}" https://secretsmanager.eu-west-1.amazonaws.com/'
```

`curl` sent an `AWS4-HMAC-SHA256` `Authorization` header that covered the token. Secrets Manager
rejected only the fake credentials: `UnrecognizedClientException`, "The security token included in the
request is invalid." A call with real credentials was not part of this check.
