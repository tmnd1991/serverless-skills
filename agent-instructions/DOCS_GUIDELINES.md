# Docs guidelines

## Tone

- Write concise, factual text. Follow ASD-STE100: short sentences (20 words max), active voice, imperative for instructions.
- Use one term for one thing. Keep code identifiers, commands and paths verbatim.
- State only what the code, tests, user or a named source confirm. Mark gaps that need an owner with `<!-- TODO(owner): ... -->`.
- Use diagrams to make concepts easier to grasp as much as possible.

## Language

Write all docs in English.

## Skills to load

| Task | Skill |
|---|---|
| Read, add, update or retire documents (`docs/documents/`) or facts (`docs/facts/`) | `lab-knowledge-base` |
| Record, update or supersede an architectural decision | `lab-architecture-decision-records` |
| Change the website (`site/`) | `frontend-design`, then `web-design-guidelines` to review the result (both in `.claude/skills/`) |

## Subagents

Use a dedicated subagent for docs.

## Where docs live

| Path | Content |
|---|---|
| `README.md` | Entry point only: what the server does, a quick start, and links to the website and the docs. Maximum 80 lines. Put new detail in a `docs/documents/` page, not here. |
| `docs/ARCHITECTURE.md` | System structure, boundaries and contracts. |
| `site/` | GitHub Pages website: static HTML, CSS and JS, no build step. `.github/workflows/pages.yml` publishes it on push to `main`. It restates facts from `docs/documents/`: update it in the same pull request when they change. |
| `docs/documents/` | Document corpora. Index: [docs/documents/README.md](../docs/documents/README.md). |
| `docs/documents/usage/` | For skill publishers and client users: skills, skill sets, filters, client setup. |
| `docs/documents/operations/` | For maintainers: configuration, local development, deploy, S3 skills, Entra ID, maintenance. |
| `docs/facts/` | Verified hard facts. Index: [docs/facts/README.md](../docs/facts/README.md). |
| `backlog/` | Plans from lab-plan-change (`YYYY-MM-DD-<slug>.md`). Done plans move to `backlog/done/`. Create both on first use (`mkdir -p`). |
| `docs/documents/architecture/adr/` | Architecture Decision Records. Create the directory only after approval. |

## Sync target

None. Docs live in this repository. `site/` is published to GitHub Pages by `.github/workflows/pages.yml`; `docs/` is not copied elsewhere.
