# Gmail MCP Extension

Legacy optional extension. The current product does not provide Gmail OAuth setup or unattended mailbox onboarding. Open Gmail in the Command Center browser for user-driven reading; this does not grant background access to a closed tab. Existing credentials are preserved across upgrades and can be removed with `permagent integrations disconnect gmail`.

MCP stdio server providing Gmail tools for the Permagent daemon.

## Tools

| Tool | Description |
|------|-------------|
| `gmail__search` | Search emails by query (Gmail search syntax) |
| `gmail__read` | Read full email by message ID |
| `gmail__list_labels` | List all labels/folders |
| `gmail__list_threads` | List recent threads with pagination |
| `gmail__send` | Send an email (requires `gmail.send` scope) |

## Existing credentials

This extension can only be used in a manually provisioned configuration with an already authorized token. No setup flow is provided in the current product.

## Running

As a standalone MCP server (stdio):
```bash
python -m extensions.gmail_mcp.server
```

Or via permagentd extension config in `~/.permagent/config.yaml`:
```yaml
extensions:
  gmail:
    type: stdio
    cmd: python
    args: ["-m", "extensions.gmail_mcp.server"]
    envs:
      GMAIL_TOKEN_PATH: ~/.permagent/secrets/gmail_token.json
    enabled: true
    timeout: 30
```
