---
name: Microsoft Learn Azure pages are readable as Markdown from the MicrosoftDocs/azure-docs GitHub repository
description: Read Azure documentation when learn.microsoft.com does not resolve in a cloud session.
type: reference
verified: 2026-11-30
---

## The fact

In a cloud session, `learn.microsoft.com` does not resolve (`getaddrinfo ENOTFOUND learn.microsoft.com`).
The Markdown source of a page is at:

```
https://raw.githubusercontent.com/MicrosoftDocs/azure-docs/main/articles/<service>/<page>.md
```

`<service>/<page>` is the path after `/azure/` in the Learn URL. Example:
`https://learn.microsoft.com/azure/azure-functions/functions-custom-handlers` maps to
`articles/azure-functions/functions-custom-handlers.md`.

## Why it matters

The Azure Functions, Flex Consumption and App Service Authentication facts behind
`terraform/azure/` and `azure/host.json` come from these pages. Without this route, an agent
guesses them from memory.

## How this was verified

2026-11-30: a web fetch of `https://learn.microsoft.com/en-us/azure/azure-functions/self-hosted-mcp-servers`
failed with `getaddrinfo ENOTFOUND learn.microsoft.com`. `curl` of
`articles/azure-functions/self-hosted-mcp-servers.md`, `functions-custom-handlers.md`,
`flex-consumption-plan.md`, `flex-consumption-how-to.md` and
`articles/app-service/configure-authentication-mcp.md` on raw.githubusercontent.com returned 200
with the page content.
