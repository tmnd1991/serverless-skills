# Filter skills per client

The filter only chooses what a client sees. Who may connect is decided earlier, by the API
Gateway authorizer: every authorized caller can reach every skill.

```mermaid
flowchart LR
    c["client:<br/>/mcp?skills=@lab,git-*,!git-old"] --> g["API Gateway authorizer<br/>(who may call)"]
    g --> p["server parses ?skills="]
    p --> add["add: @lab and git-*"]
    add --> sub["subtract: !git-old<br/>(always last)"]
    sub --> v["skills the client sees"]
```

Add `?skills=` to the endpoint URL to choose what a client sees. Without it, a client sees every
skill. With it, the value is a comma-separated list of tokens, and each one adds to what is seen:

| Token | Adds |
|---|---|
| `@lab` | every skill of the skill set `lab` (exact name, case-insensitive, no patterns) |
| `simplify` | the skill `simplify`, from whichever skill set has it |
| `git-*` | every skill whose name matches the glob, from all skill sets |
| `!aws-legacy`, `!@old` | removes a skill, a glob or a whole skill set from the result |

What a client sees is the union of the adding tokens minus everything a `!` token matches. `!`
applies last, so the order of the tokens does not matter. If a request has only `!` tokens, it
starts from every skill.

| `?skills=` | Skills seen |
|---|---|
| (none) | every skill |
| `@lab,simplify,glab` | the `lab` skill set, plus `simplify` and `glab` |
| `git-*,aws-*,!aws-legacy` | `git-*` and `aws-*`, without `aws-legacy` |
| `@backend,!git-old` | all skills of `backend` minus the skill `git-old` |
| `!@legacy` | every skill except those of the `legacy` skill set |

To take a skill set and leave one skill out, add the set and subtract the skill:
`?skills=@backend,!git-old` is every skill of `backend` except `git-old`. The `!` token removes
`git-old` from the result wherever it comes from, and it works the same for a glob
(`@backend,!git-*`) or a skill set (`@backend,@ops,!@ops` is just `backend`).

Skills that are not chosen are left out of `skills/list` and `resources/list`, and reading them
answers as if they didn't exist. A request only chooses among what the server serves: skills a
[skill set manifest](skill-set-manifest.md) leaves out stay out.

Errors are `-32602`: an invalid glob (or an empty `!`), an unknown or not yet loaded skill set
(the message lists the loaded skill sets and how many archives are pending), and a pattern after
`@`. A glob or a plain skill name (no `* ? [ ] { } \`) that matches no loaded skill is not an
error: it matches nothing, and a plain name is logged as a warning on the server, so a renamed
skill or a pending archive does not break the other skills. This is a convenience, not access
control: anyone with the token can drop the parameter.

> **Changed:** `@backend,git-*` used to mean `git-*` inside `backend`. A glob now adds, so it
> means all of `backend` plus `git-*` from every skill set. Use `@backend,!git-old` to subtract.
