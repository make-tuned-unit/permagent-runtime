# permagent-gmail-mcp

Legacy optional Gmail MCP extension for existing/manual configurations. The current Command Center does not provide Gmail OAuth setup or unattended mailbox onboarding. For user-driven mail reading, open the site in the Command Center browser; this does not grant background access to a closed tab.

## Tools (Phase 1 — read-only)

| Tool | Description |
|------|-------------|
| `gmail__search` | Search emails using Gmail query syntax |
| `gmail__read` | Read full email content by message ID |
| `gmail__list_labels` | List all Gmail labels/folders |
| `gmail__list_threads` | List recent email threads with pagination |

## Legacy prerequisites

The extension requires a previously authorized token and a manual extension configuration. The current product does not provide OAuth onboarding; do not create a new OAuth project for the browser-reading workflow.

## Installation

```bash
pip install -e ui/extensions/permagent-gmail-mcp/
```

## Existing credential cleanup

Previously stored Gmail credentials are not deleted by an upgrade. To explicitly revoke/remove them, run `permagent integrations disconnect gmail` or call `DELETE /integrations/gmail` on the daemon.

## Existing manual configuration

An already provisioned installation may register the extension in `~/.permagent/config.yaml`:

```yaml
extensions:
  gmail:
    type: stdio
    cmd: permagent-gmail-mcp
    enabled: true
    envs:
      GMAIL_TOKEN_PATH: ~/.permagent/secrets/gmail_token.json
```

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `GMAIL_TOKEN_PATH` | `~/.permagent/secrets/gmail_token.json` | Path to OAuth token file |

## TODOs

- [ ] Permagent-owned Google OAuth project (no user-provided credentials)
- [ ] macOS Keychain storage for tokens (preferred over file)
- [ ] Write capabilities (gmail.send scope) in Phase 2
- [ ] Pagination cursors for large result sets
- [ ] Attachment download support
