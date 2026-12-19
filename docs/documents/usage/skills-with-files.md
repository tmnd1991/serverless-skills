# Skills with files

Authentication happens once, on `/mcp`. The download link carries its own signature, so the
gateway lets `/bundle` through without a token:

```mermaid
sequenceDiagram
    participant A as Agent
    participant G as API Gateway
    participant Z as Authorizer
    participant S as Server
    A->>G: read skill://name/SKILL.md (Bearer token)
    G->>Z: check the token (cached)
    Z-->>G: allow
    G->>S: /mcp request
    S-->>A: SKILL.md + "read bundle://name"
    A->>G: read bundle://name
    G->>S: /mcp request (authorized again)
    S-->>A: curl + tar command with a signed URL
    A->>G: GET /bundle/name?exp=&sig= (no token)
    G->>S: open route, no authorizer
    S->>S: check HMAC and exp
    S-->>A: tar.gz of the skill's files
```

A skill can ship scripts and other files next to `SKILL.md`. MCP clients do not write resources
to disk, so the server hands the agent a download link:

1. The agent reads `skill://<name>/SKILL.md` through `/mcp`, with its usual login.
2. If the skill has other files, the server appends a fixed block to the text. It tells the agent
   to read `bundle://<name>`. That resource holds one `curl` and `tar` command with a
   signed URL, `GET /bundle/<name>?exp=<unix>&sig=<hmac>`. The `SKILL.md` text stays the same on
   every read, because clients check its size and digest against `skills/get`.
3. The agent runs the command. The files land in `.tmp-skills/skills/<name>/` in the project. The
   block also tells the agent to add `.tmp-skills/` to `.gitignore`.

The URL carries its own signature, so the download needs no token and no second login. It is valid
for `BUNDLE_URL_TTL_SECS` seconds and for one skill. After that the route answers `403`; the agent
reads `bundle://<name>` again for a new link. The archive keeps the permission bits of the files in the
skills folder. Re-extracting overwrites files but does not delete files removed from the skill.

A bundle over 4.5 MB (compressed) cannot be downloaded, because a Lambda response is capped
at 6 MB and base64 makes the file a third larger. The server logs `skill bundle too large to
download` when it loads such a skill. The skill is still served, but its `SKILL.md` gets no link. It
tells the agent not to download the files, and to read a small one as a `skill://<name>/<path>`
resource.

Only skills directly under the skills root get a link. A skill in a subfolder
(`skills/<group>/<name>/`) does not.

To avoid a permission prompt for every skill, allow the command once in `.claude/settings.json`:

```json
{
  "permissions": {
    "allow": [
      "Bash(curl -fsSL --create-dirs -o .tmp-skills/*)",
      "Bash(tar -xzf .tmp-skills/*)"
    ]
  }
}
```

The `curl` rule does not limit the host or the other arguments. It lets the agent call any URL
without a prompt. Skip it if the agent handles untrusted content.

<!-- TODO(owner): verify in Claude Code that these rules match the compound `&&` command (plan T10). -->

To rotate the signing key, see [Maintenance](../operations/maintenance.md#rotate-the-bundle-signing-key).
