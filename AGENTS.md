# AGENTS.md

serverless-skills project guidelines for agents

## Project Overview
**Read the [README.md](README.md)** for a project *business* overview

## Contributing 
**Read [CONTRIBUTING.md](./CONTRIBUTING.md)** before doing any changes.

## Architecture
**Read [ARCHITECTURE.md](docs/ARCHITECTURE.md)** before changing structure, boundaries or contracts.

## Website and diagrams
**Keep the website in sync.** A change that alters behaviour, configuration, URLs, deployment, authentication or architecture must update `site/` (`index.html`, `get-started.html`, `skillsets.html`, `assets/site.js`) in the same pull request, as well as `docs/`. Docs that explain the architecture or the authentication and authorization flow carry a diagram: Mermaid in Markdown, inline SVG (`figure.diagram`, `.dg-*` classes in `site/assets/site.css`) on the site, which has no Mermaid. Render the changed pages and diagrams before you finish. Details: [DOCS_GUIDELINES.md](agent-instructions/DOCS_GUIDELINES.md#website).

Agent default behavior: @agent-instructions/AGENT_BEHAVIOR.md
