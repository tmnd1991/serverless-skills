---
name: The provided.al2023 Lambda sandbox has no /dev/fd, so Bash process substitution fails there
description: Explains why a bootstrap script that works in the Docker image fails on Lambda with /dev/fd/63.
type: gotcha
verified: 2026-12-14
---

## The fact

On Lambda, Bash `<(...)` fails with `/dev/fd/63: No such file or directory`. The Docker image
`public.ecr.aws/lambda/provided:al2023` gets `/dev/fd` from Docker, so the same script works there.
Command substitution `$(...)` and pipes work in both.

## Why it matters

A container run of a Lambda script passes and the deployed function still does not start. To
reproduce the failure, remove the link in the container before the script runs: `rm -f /dev/fd`.

## How this was verified

2026-12-14. The log of the deployed function showed
`/var/task/bootstrap: line 33: /dev/fd/63: No such file or directory`, for the line
`exec 3< <(fetch ...)`. The image without `/dev/fd` gave the same error.
