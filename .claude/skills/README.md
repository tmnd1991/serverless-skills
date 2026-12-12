# Imported skills

Design skills for work on the website in `site/`. Each file was read in full before the import. None of them runs code or reaches the network.

| Skill | Source | Commit | License | SHA-256 |
|---|---|---|---|---|
| `frontend-design` | [anthropics/skills](https://github.com/anthropics/skills/tree/c82f95bc9d46711013adb11f692bcd915f559ce0/skills/frontend-design) `skills/frontend-design` | `c82f95bc9d46711013adb11f692bcd915f559ce0` | Apache-2.0 (`LICENSE.txt`) | `SKILL.md`: `d91970639e9f5c37682ac7ab60094d35f1c7c1f38d731bd56396563aee10c1d3` |
| `web-design-guidelines` | [vercel-labs/agent-skills](https://github.com/vercel-labs/agent-skills/tree/18e8440f8e9eebe072fe1617bf19af957e942a97/skills/web-design-guidelines) `skills/web-design-guidelines` | `18e8440f8e9eebe072fe1617bf19af957e942a97` | MIT (`LICENSE`, from vercel-labs/web-interface-guidelines) | `SKILL.md`: `360b1240acfffa95e76373db9f837a1f28aba8f6d4c361e3d588be0eaefaa070`; `references/command.md`: `d246b026f4f29b5823a9cc857f9edf3d2507002e055e32040cadeaf3b38e0234` (equals the pin in `SKILL.md`) |

## Rejected

| Skill | Reason |
|---|---|
| `impeccable` (pbakaus/impeccable) | Installs hooks that run outside model approval, downloads an engine binary, and sends telemetry by default. |
| `design-taste-frontend` (Leonxlnx/taste-skill) | Deals its own palettes and fonts, which conflicts with the fixed brand. Adds a Stop hook. |
| `webapp-testing` (anthropics/skills) | Tells the agent to run its bundled scripts without reading them. The preinstalled Playwright covers the need. |

## Update a skill

1. Download the skill folder at a newer commit.
2. Read the diff in full. Reject it if it adds scripts, hooks or network calls.
3. Update the commit and the hashes above (`sha256sum`).
