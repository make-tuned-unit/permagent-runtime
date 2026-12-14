# Private media in the iPhone app

Choose **Private media** from the chat header to start a conversation on the paired Mac. Use this entry for bare titles or ambiguous requests. The phone verifies the hub's private capability before sending the first message. A private conversation keeps its route when reopened. If the local model, adapter or service is unavailable, the conversation displays a hold.

For a new household, enroll the service on the Permagent hub. [Connect a home server](HOME_SERVER.md)

## Existing Henry runtime enrollment

Media tools are disabled by default. The hub operator provisions the HomeServer adapter and its private credential using the HomeServer integration contract. The runtime expects the deployed adapter under the current user's `Library/Application Support/HenryHomeLab/permagent-media/current/scripts`. It runs with the paired event profile. The phone uses its existing device pairing.

| Runtime setting | Purpose |
| --- | --- |
| `PERMAGENT_HENRY_MEDIA_ENABLED=1` | Enables local media tool execution on an enrolled runtime. |
| `PERMAGENT_HENRY_OLLAMA_PORT` | Optional port on IPv4 loopback. The default is 11434. The runtime verifies local Gemma with tool support before inference. |
| `PERMAGENT_HENRY_MEDIA_VAULT` | Optional absolute directory for the inbound bridge credential and binding database. The default is the owner's HenryHomeLab media vault. An isolated test also needs its own runtime home and adapter installation. |

The callback accepts `POST /api/sessions/{id}/media-events` from a direct loopback peer. The HomeServer consumer supplies its own bearer, its deterministic message ID in `Idempotency-Key`, and a packet matching its enrolled job and session. The acknowledgement contains `event_id` and `message_id`. The receipt and display message share a database transaction. Replaying an accepted packet returns the original acknowledgement.

The private transcript is local application data. Its text appears through the authenticated conversation endpoint. General history, search and exports retain generic placeholders. Forks keep the private route. The originating conversation owns its job bindings.

## Conversation alerts

The operator configures APNs on the hub and provisions the iPhone target for push. The user can then enable **Conversation alerts** in the app's Control tab. The app registers the current device token with the paired hub. Removing consent or revoking a device ends its registration.

| APNs setting | Value |
| --- | --- |
| `PERMAGENT_APNS_KEY_FILE` | Path to the private Apple signing key file owned by the runtime account. |
| `PERMAGENT_APNS_KEY_ID` | Ten-character Apple key ID. |
| `PERMAGENT_APNS_TEAM_ID` | Ten-character Apple developer team ID. |
| `PERMAGENT_APNS_ENVIRONMENT` | `sandbox` for a development entitlement or `production` for a production entitlement. The topic is `ai.permagent.ios`. |

After a milestone commits, the foreground app can refresh the existing chat. For an enrolled origin device, the transaction also records a pending alert. The hub coalesces pending updates, sends a generic notification via APNs and retries transient failures. The notification reads “You have a conversation update.” On tap, the app asks the authenticated hub for the originating conversation. Delivery timing depends on Apple and the device. The durable chat can be read on reopening.

For the wire schema, state names, binding enrollment and event replay rules, see `PERMAGENT-INTEGRATION.md` and `media/integration_schema.py` in the paired HomeServer checkout.
