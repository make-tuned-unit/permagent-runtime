# Connect a home server

Run the following commands on the computer running your Permagent hub, as the account that runs the hub. Pair your iPhone to that hub once. The hub reaches your home service over your LAN or VPN.

## Direct iPhone controls

Open **Control → Home Server** in the iPhone app or **Open Home Server** on the Mac pairing screen. Connect Tailscale and scan a phone-specific code from the home server operator. This connection has its own Keychain item, certificate pin and bearer. It works independently of Mac pairing. Opening it does not load the chat tool registry, invoke an agent or require a model.

The direct connection uses the private IPv4 HTTPS gateway on port 8920 under `/henry-media/v1`. It requires a v1 schema with `home_control` set to 1. **Devices** uses GET and POST on `/home` for selected entities. **Tools** generates fields from the returned tool catalog and sends confirmed operations to `/tools/{name}`. The iPhone keeps the same request ID for an unchanged manual retry on the same screen. Chat credentials cannot call the home device worker. A server-side revocation disables the phone key, while disconnecting locally removes it from Keychain.

For the Henry deployment see HOME-SERVER.md in the companion HomeServer repository. The chat gateway commands below configure a separate feature.

## General tools

For a household service that exposes an MCP Streamable HTTP endpoint, run `permagent home-server add-tools`. Enter the name, endpoint and authentication headers for that service in the setup dialog. This registers its tools as an ordinary agent extension. Tool results can reach the model selected for that chat. You can add more than one service and manage them in the Tools settings.

## Private media

Private media uses a home media API v1 gateway. The URL is the API base supplied by the gateway operator. A stock Jellyfin or Plex web address needs a compatible gateway to use this route.

```sh
permagent home-server connect https://media.home.example/api/v1
permagent home-server status
```

The CLI prompts for the gateway bearer token and verifies the tools advertised by the server before saving the connection. For a household certificate authority, add `--ca-file /path/to/home-ca.pem`. The connection then uses that CA as its trust root and verifies the server hostname. Configure a tool-capable GGUF model in the hub's local Ollama service through Permagent's `local_default_model` setting. The hub contacts IPv4 loopback on port 11434 by default. Set `PERMAGENT_PRIVATE_MEDIA_OLLAMA_PORT` on the hub process to use another local port.

Open **Private media** in the iPhone chat header and start a fresh conversation. Try “What movies are in my library?” A read-only gateway can expose just its library. A gateway with request and status support can return a job ID and let the user check its progress in the same chat. Numbered release choices require a gateway that implements release search and selection.

Each enrollment belongs to one household. Reconnecting starts a new enrollment. Existing chats keep their transcripts and original job bindings. Run `permagent home-server disconnect` to remove the saved private media credential and stop private media calls. The hub reads the new profile on the next turn. General MCP tools are managed separately in Tools.

## Gateway contract

The hub sends the owner's bearer over HTTPS. A gateway can implement any of the following tools. It returns the tools it offers from `GET <base>/schema`. A read-only example follows.

```json
{
  "ok": true,
  "result": {
    "version": 1,
    "tools": {
      "media.library": {
        "input": {
          "type": "object",
          "properties": { "query": { "type": "string" } }
        }
      }
    }
  }
}
```

The hub calls `POST <base>/tools/media.library` with an `arguments` object and the originating `conversation_id`. The library response can be `{"ok":true,"result":{"items":[{"title":"Example Film"}]}}`.

| Tool | Result consumed by private chat |
| --- | --- |
| `media.library` | `items` with title strings |
| `media.check_library` | `match.state`, including `ready_to_watch` |
| `media.request` | `job` with a UUID `id`, `title` and `state` |
| `media.job_status` | The requested conversation-owned job |
| `media.search_releases` | Release choices with stable candidate IDs and untrusted provider metadata |

A request endpoint must advertise `"idempotency_required": true` and honor the hub's `Idempotency-Key` on retries. A selected release must appear in the receipt with its original candidate ID.

## Optional conversation alerts

A gateway with a milestone relay can send updates to the originating chat. Run the relay on the hub and pass `--events-vault /path/to/relay` when connecting. On macOS and Linux the runtime account must own the relay directory (mode 0700) and its file `native-events-token` (mode 0600). Provision a separate relay token of 32–150 letters, digits, hyphens or underscores. The gateway token, device token and daemon token have different purposes.

The relay posts to the local hub at `/api/sessions/{conversation_id}/media-events`. Send the relay bearer and set `Idempotency-Key` to the packet's `message_id`. The packet contains an integer `event_id`, the confirmed `job_id`, a `milestone`, a `title`, a nullable `playback_url` and the `message_id`. Supported milestones are `accepted`, `queued`, `started`, `action_required`, `failed`, `ready` and `cancelled`. Build the ID by prefixing `private-media-` to the lowercase SHA-256 hex digest of the compact JSON array `[conversation_id,job_id,milestone]`. The hub checks that it recorded this job for this enrollment and chat. A ready packet may carry a credential-free Jellyfin stream link at the gateway's HTTPS origin. Other milestones use `null`.

After APNs setup on the hub, enable **Conversation alerts** on the paired iPhone to receive a generic notification. An existing Henry hub with its locally installed adapter and relay can continue with its original configuration. [Henry enrollment and iPhone notifications](HENRY_MEDIA.md)

## Library-ready alerts on iPhone

A home library can also expose a single readiness marker directly to the phone. In **Control → Library alerts**, scan the server’s QR code or paste its pairing code. The phone records the current marker as its baseline. A change shows “Ready to watch.” iOS schedules the background checks.

Run the following on the hub to print a code the iPhone can paste. Supply the fingerprint from the server operator or its leaf certificate. The command prompts for the dedicated read token. The printed code contains that credential.

```sh
permagent home-server library-code https://library.home.example/ready --fingerprint "$LEAF_SHA256"
```

For servers that issue their own codes, the pairing code is a JSON object with `type` set to `permagent-library-v1`, the full HTTPS marker `url`, the lowercase DER leaf certificate fingerprint in `certificateSHA256`, and a dedicated marker-read `token` of 32–150 URL-safe characters. The phone pins that certificate, verifies the hostname and refuses redirects. The endpoint returns `{"marker":"0123456789abcdef0123456789abcdef"}` with content type `application/json`. Change the 32-character lowercase hex marker on a readiness update. Supply a new code when the certificate or token changes. Existing Henry QR codes and saved iPhone pairings continue to work.
