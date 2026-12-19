# Facts

Verified hard facts the agent collected while working. Read a note before rediscovering a fact.

Rules: see the `lab-knowledge-base` skill, `references/fact-authoring.md`.

## Admission tests

A fact is admitted only when all four tests hold:

1. **Hard**: a concrete claim (identifier, field meaning, rule, location, tool behaviour), not an opinion or guess.
2. **Verified**: confirmed against a named source (command output, document or URL, user quote), with a date.
3. **Durable**: still true next week. Live state stays in its source.
4. **Costly to rediscover**: took several calls, searches, or a question to the user.

Never write personal data, secrets, data snapshots or copies of existing docs.

## Areas

| Area | What belongs here |
|---|---|
| [claude-code/](claude-code/README.md) | Claude Code behaviour as an MCP client (OAuth, discovery) |
| [entra-id/](entra-id/README.md) | Entra ID behaviour as the authorization server for `/mcp` |
| [aws-lambda/](aws-lambda/README.md) | How the Lambda Function URL, API Gateway and runtime behave, and who can read the secrets of the function |
| [github-copilot/](github-copilot/README.md) | VS Code GitHub Copilot behaviour as an MCP client (OAuth, config) |

## Start here

None yet.
