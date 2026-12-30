# Paired-device access and Face ID

Status: design, 22 December 2026. Owner decision the same day: build a default-deny list for paired-device tokens and a Face ID gate for powerful phone actions. A browser paired with `/ui/#claim=` needs no compatibility: only the iPhone app and its Watch do.

Rule behind it (21 December): the phone stays powerful but secure. A lost phone, or a copied phone token, must not be able to run commands on the Mac or change how work is verified.

## What each credential may do

| Credential | Access |
|---|---|
| Master token (the Mac app and CLI) | Everything, unchanged |
| Paired device (`DeviceScope::Full`) | Only the routes in `DEVICE_ROUTES`, with the field rules below |
| Paired device plus a Face ID proof | The same routes, including the actions marked "Face ID" |
| Watch credential (`VoiceOnly`) | `/voice` only, unchanged |

## Part 1: the list (Mac only, works with today's phone app)

**One choke point.** The check runs inside the authentication middlewares in `middleware/auth.rs`, straight after a token is recognised as a device. A router that authenticates therefore cannot forget it. It covers `require_bearer_token`, `require_daemon_token_header_or_query` and `require_token_header_or_query`.

- It compares the method and the `MatchedPath` template with a static table. No match, or no `MatchedPath`, is a refusal (403).
- The refusal is written to the auth audit with the device's id, so a probe with a stolen token is visible.
- `require_daemon_token_header_or_query` must also insert `AuthPrincipal` into the request, as the bearer middleware does. Chat replies cannot tell who is calling today.
- Scoped stream tokens keep their current behaviour. A device cannot mint one, because `/sse-token` is not on the list.
- `/events` and `/voice` authenticate inside their handlers and stay open to devices, because the phone uses both.

**Field rules** (handlers; a missing principal is never treated as the master):

| Route | A device may only |
|---|---|
| `POST /config/upsert` | set a non-secret boolean on one of the worker switches in `self_knowledge::worker_gate` |
| `GET /api/projects`, `GET /api/projects/{id}` | receive projects without `repo_url` (a git address can contain a token) and `metadata_json` |
| `GET /config` | receive `resolved_routes` and, in `config`, only `chat_provider`, `chat_model`, `voice_provider`, `voice_model`, `GOOSE_PROVIDER` and `GOOSE_MODEL`. The settings file holds extension headers, environment values and gateway pairing codes |
| `POST /config/read` | read the worker switches |
| `GET /api/sessions/{id}`, `POST /api/sessions` and every other listed route that returns a session | receive it without `extension_data` and `recipe`, which carry extension settings |
| `POST /config/model-route` | set the `chat` or `voice` role to a provider that is already configured |
| `POST /api/projects/{id}/cards` | create a `standard` card by `user`, with metadata keys `source` and `note_id` only, in a column of that project |
| `POST /api/sessions` | use working directory `/tmp` or none |
| `POST /sessions/{id}/reply` and `/private-media/reply` | send a message to an ordinary chat (session type `User`, with no recipe, parent or schedule) that is not an agent's or worker's; `override_conversation` is refused, `app_context` is dropped |

Project and card edits, the verification allowlist, auto-approve, extensions, secrets, pairing and schedule editing are not on the list, so a device cannot reach them.

**Honest limit.** Part 1 alone is not a security boundary, because typed chat can still run commands. Part 2 closes that.

## Part 2: Face ID the Mac can check

`LAContext` alone only protects the screen: someone holding the token could skip the app. So the phone signs.

**Key.** P-256 in the Secure Enclave, created with `.privateKeyUsage` and `.biometryCurrentSet`, accessible only when a passcode is set, on this device only. Changing the enrolled face invalidates the key.

**Enrolment.** Only in `POST /pair/claim`, as the optional field `approval_key` (base64url, no padding, of the 65-byte uncompressed point). The pairing link shown on the Mac also carries an enrolment secret (`#claim=<code>&k=<secret>`, 32 random bytes, base64url), which the phone never sends. It sends `approval_key_proof` = base64url HMAC-SHA256(secret bytes, `permagent-enrol-v1\n<code>\n<approval_key>`). The Mac stores the key only if that proof is right, and answers `approval_key_enrolled: true`. Someone on the network during pairing can therefore not enrol their own key. A wrong or missing proof still pairs, without a key. A device token can never add or replace a key. A phone paired earlier must be paired again.

**Proof.**

1. `POST /api/devices/me/approval-challenge` returns `{"nonce": "...", "expires_at": "..."}`. A nonce is 32 random bytes, lives 120 seconds, works once and belongs to one device. At most 8 are open per device; the oldest is dropped.
2. The phone signs these UTF-8 bytes with ECDSA P-256 and SHA-256:

   ```
   permagent-approval-v1\n<hub_id>\n<device_id>\n<nonce>\n<METHOD>\n<path>\n<lowercase hex SHA-256 of the body>
   ```

   `<path>` is the request path as sent, percent-encoding included, without a query. An empty body hashes as zero bytes. There is no trailing newline.
3. It sends the request with `X-Permagent-Approval-Nonce` and `X-Permagent-Approval-Signature` (base64url, no padding, of the 64-byte `r || s`).
4. The middleware consumes the nonce first, then verifies. A valid proof inserts `OwnerPresence` into the request. A bad, stale or reused proof is refused with 403, and never downgraded to "no proof".

**Actions that need it from a device.** Without a proof they answer 428 with `{"code":"face_id_required","message":"..."}`:

- `POST /api/decisions/{id}/answer`, for every answer except a plain `reject`: one without a note, `choiceId` or `inputText`. A rejected review goes back to the working agent together with the note, so a note is an instruction. The phone sends none today. Rejecting the `unblock` a stuck goal waits on cancels the goal for good, and rejecting the review of a security fix declines the fix for good: each needs `endGoal: true` in the body and then Face ID too. Without `endGoal` it is refused for everyone (422) and nothing changes
- `POST /schedule/{id}/run_now` and `/unpause`
- `POST /config/upsert` when it turns a worker on, and `POST /config/model-route`
- `DELETE /api/sessions/{id}`

Stopping things (a reject without a note that cancels no goal and declines no security fix, pause, kill, turning a worker off, cancelling a turn) never needs Face ID.

**Typed chat.** A device turn is marked for that one request, never for the session, because the Mac shares the session.

- With a proof, it behaves as it does today.
- Without one, only an explicit list of read-only tools runs. Everything else, including anything that delegates or schedules work, returns "NOT RUN" with structured content `{"needs_owner_presence": true, "action": "...", "action_id": "..."}`. The phone then offers "Allow with Face ID" and sends a signed follow-up.
- **Never on the read-only list:** anything that can read files by path, the screen, a window's contents or the clipboard. The Mac's master token is a file, and an open pairing link shows its code and `k`; either would let a copied phone token skip Face ID.
- `action` is built by the Mac from the tool call itself and never from the model's words (for example `Run a command: git mv a.txt b.txt`). Nothing is cut silently: it holds the whole action, up to 2,000 characters. A longer one says so (`Run a command that is too long to show here`), and one with a redacted secret shows `[hidden]`; both come without an `action_id`, so they can only be allowed as part of a whole request or on the Mac. The phone must show it. Otherwise someone holding a copied token could plant a request and the owner would approve it blind.
- **An approval covers what was shown.** The Mac remembers each blocked call for 15 minutes: `action_id` (random), session, device, tool name and the exact arguments. The phone's follow-up carries `approved_actions: [{"id": "<action_id>", "sha256": "<lowercase hex SHA-256 of the action string exactly as received>"}, ...]` in the reply body, which the signature covers. The Mac compares each hash with the text it stored, so a forged card line cannot approve a different call. In that turn, besides the read-only tools, only those exact calls run, once each. Any other change is blocked again and gets its own card. An unknown, expired, foreign or mismatched entry refuses the whole reply with 409 and `{"code":"approval_expired"}`, and nothing runs.
- **One card for one call.** Some calls the ordinary approval already puts in front of the owner (a write outside the chat's folder, a scanner flag, desktop or browser control, approve mode). In a turn without Face ID that card shows the whole action and says it was asked from a paired device without Face ID. One approval, on the Mac or with Face ID, runs it once. A call that cannot be shown whole is not offered there. A device cannot approve such a card without Face ID: it may only reject a Decision unsigned, and `/action-required/tool-confirmation` is not on its list.
- **Allowing a whole request is a separate, explicit choice.** The card offers it as a second, quieter button. That follow-up, like a message typed while Face ID is still live, is signed and has no `approved_actions`, so the turn behaves as it does today.
- **A signed message says which chat it saw.** `GET /api/sessions/{id}` returns the header `X-Permagent-Chat-State`, an opaque value that changes whenever anything is added to or removed from the stored chat. Every signed reply without `approved_actions` carries it back as `chat_state`. If it is missing or no longer current, the Mac answers 409 with `{"code":"chat_moved"}` and runs nothing. The check and the start of the turn are one step, so nothing can slip in between.
- **A device may only add plain messages.** For a device the Mac forces role `user` and `userVisible` and `agentVisible` true, and refuses (400) any content that is not text or an image. Tool results, hidden messages and messages written as the assistant cannot be planted. The Mac also stores `fromDevice: true` in the message's metadata. Only the Mac sets it, and it is stripped from anything a client sends.
- **What counts as "not shown".** On a Mac that sends the chat state, a hidden message without `fromDevice` is the Mac's own note (a tool summary, a nudge, a compaction), and the phone ignores it. A message with `fromDevice` that the phone does not draw completely, such as one with a picture, gets a visible label. While the model can still read such a message (`agentVisible`), anywhere in the chat, "Allow the whole request" is off and a typed message is not signed. The phone draws the owner's messages as plain text, never as Markdown, so a link cannot hide its address.
- **`/clear` is the way out.** A signed `/clear` is allowed even when a message is not shown, because it removes that message. Everything else signed stays blocked.
- **Invisible characters.** The Mac already strips Unicode tag characters from every message it receives (`deserialize_sanitized_content`), so the model never reads them. For device messages it also drops variation selectors (U+FE00 to U+FE0F, U+E0100 to U+E01EF), except a single U+FE0E or U+FE0F directly after an emoji or a keycap base (`0` to `9`, `#`, `*`), as listed in Unicode's `emoji-variation-sequences.txt`. Rare CJK and Mongolian glyph variants fall back to their standard form; allowing them would leave room for a hidden byte per character. Joiners and other characters that real languages need stay. The phone says "hidden characters removed" but does not count such a message as unshown.
- **Private media.** These messages are answered before the agent and its tool gate, so they need their own rule. Every check on a reply runs before `classify`. Searching and job status stay free. A message that could queue a download (`media_request`), judged from its text before anything runs, needs a proof, else 428. A refused message stores nothing and does not mark the chat private. An accepted one marks it private, as today: that mark keeps the request away from the ordinary model. (Default chosen on 22 December; the owner may still relax it.)
- **The Mac rebuilds a device's message.** It chooses the message id and copies only the plain text and the picture bytes. Every other field is dropped.
- **`fromDevice` survives.** A merged message has it if any part had it; copies, forks and changed visibility keep it.
- **Only the gate may ask for approval.** The Mac removes `needs_owner_presence`, `action` and `action_id` from every tool result the gate did not write itself.
- `approved_actions` without a valid proof is refused. An empty list is refused too, and never read as "everything".
- Clearing the chat with `/clear` needs a proof, like deleting it. So does every slash command that is not on a short list of harmless ones (`/compact`, `/skills`, `/prompts`, `/media`): a recipe can start extensions, which run programs, and `/prompt` stores an extension's output as ordinary messages. The Mac decides with the same parsing as `execute_command`, so `/clear foo` counts as `/clear`. A `/word` that is no command and no recipe is ordinary text. Without a proof they answer 428 and nothing runs.
- **A model that runs its own tools cannot be limited call by call.** Claude Code, Codex, Gemini CLI and the ACP agents run commands inside their own process, where the Mac's tool gate never sees them. On such a model an unsigned device message is refused with 428 before the turn starts. The list is default-deny: a provider counts as limited only if it is known to send every tool call through the gate. This is checked against the provider that will really serve the turn, fallbacks included. `manages_own_context()` is not the test: Codex and Cursor do not override it. A signed reply with `approved_actions` cannot be limited there either, so it is refused with 409 `approval_expired` before the turn starts, and an approved turn can never fail over to such a model. The phone clears the card and says to ask again.
- `app_context` and any other field that adds text or authority to a device's message is dropped unless the phone app sends it today.
- `origin: typed` from a device does not earn `owner_typed` without a proof. A card's follow-up never earns it, because the app wrote the words.

**Voice.** `/voice` turns from a device keep the existing voice gate: a short tool list, and anything that changes something waits for a Confirm on the Mac's own screen. `/api/voice/confirm` is not on the device list. A test must show that a device cannot get around typed chat's limits through `/voice`, including by claiming to be the desktop client.

Speech carries no proof, so three more rules hold for it (found by the review of 22 December):

- **Same models as typed chat.** A device that speaks cannot use a model that runs its own tools either (`owner_gate::is_unproved`). This includes naming the chat and summarising tool results, which run beside the turn.
- **Not into a signed message.** From the check of `chat_state` until the model has read the chat, a device cannot speak into it (`voice_origin::hold_chat`), and a signed message is `busy` while someone speaks there.
- **Never as the owner's task.** The words of an unproved turn are not stored as the task text that a plan hands to its workers.

**Meetings.** A phone can post a meeting note without Face ID, and a transcript is other people's words. So a model that runs its own tools never writes up a meeting, whoever recorded it; the receipt says to choose another session model (`GOOSE_PROVIDER`, not the separate Chat setting).

**On the phone.** One Face ID check covers signed requests for up to five minutes, and ends as soon as the app leaves the foreground. A request relayed from the Watch while the phone is locked is sent unsigned, so it is read-only and says what to do next.

## Where the two sides must agree

1. **One read.** The messages and the `X-Permagent-Chat-State` header of `GET /api/sessions/{id}` come from one snapshot. Otherwise a message planted in between is covered by the state but never shown.
2. **What the state covers.** For every stored message in order: id, role, content, `userVisible`, `agentVisible`, `fromDevice`. Compaction and tool summaries therefore change it. A title, token counts, and `POST /api/chat/current-session` do not. An empty chat has a state too. The state covers exactly the rows that this `GET` returns, private media rows included. **The header is a promise:** the phone then ignores hidden messages without `fromDevice`. It ships in the same build as `fromDevice`, plain-message forcing and key stripping, never earlier.
3. **Every refusal is JSON with a `code`:** `face_id_required` (428, also for a model that runs its own tools), `approval_key_missing` (403, the challenge when the Mac holds no key), `approval_refused` (403, a bad, stale or reused proof), `approval_expired` and `chat_moved` (409), `busy` (400, with today's sentence kept as `message`, because installed phones match on it; private media answers the same, not 409), `chat_on_mac_only` (403, a chat a device may not reply in), `device_revoked` (401), `review_required` (428: a device approves a voice request without the `X-Permagent-Reviewed-Decision` header; Face ID cannot satisfy it, and the phone shows its ordinary failure). The challenge never answers 404 or 405.
4. **Order of checks on a reply:** proof, `chat_on_mac_only`, message rules, 428, busy, `approval_expired`, `chat_moved`. The turn slot is taken before the last two and given back if they refuse, so the check and the start of the turn are one step.
5. **`/sessions/{id}/private-media/reply`** follows every rule of `/sessions/{id}/reply`.
6. **A blocked call** is a successful tool result with `structuredContent`, never an error result: the phone reads `toolResult.value.structuredContent`. Its `action` string is identical in the live stream, the stored chat and the Mac's memory.
7. **The challenge** takes no body and needs no `Content-Type`. `expires_at` is an RFC 3339 string.
8. **`<hub_id>`** is the `hub_id` of the claim answer, and **`<device_id>`** the registry id in it. `<path>` is the original path, before any nested router changes it.
9. **One id sent with two hashes** refuses the whole reply, like any mismatch.
10. **After pairing again** the old device's blocked calls are foreign. The phone clears the card and says to ask again.
11. **`approval_refused`** is shown as "Your Mac didn't accept that approval. Try again, or pair again from your Mac."
12. **Watch relay:** a 428 is final, and so is `chat_on_mac_only`. The phone keeps the words as a draft of the chat they were meant for and does not send the recording again. The Watch says "Needs your OK. Open Permagent on your iPhone." for the first and "Continue this chat on your Mac." for the second, also when the same request arrives again.
13. **404 on `GET /api/sessions/{id}`** means only that the chat does not exist. Any other failure to read it is a 5xx. After a 404 the phone shows the words it had kept for that chat, so a false one could put a private chat's words on another chat's screen. This ships with the phone build or before it.

## Tests that must exist

- Through the real `routes::configure` router: every phone route is admitted for a device; a table of dangerous routes answers 403 for a device and not 403 for the master; an unknown path answers 403 or 404 for a device.
- A manifest test reads the Swift sources and fails if the app calls a path that is not on the list, or if the list holds a path the app no longer calls.
- Proofs: valid, wrong key, wrong body, wrong path, wrong method, another device's nonce, reused nonce, expired nonce, no enrolled key.
- Planted content from a device token: a `toolResponse` block, a hidden message, an `assistant` role, a reused `action_id` with other text. Each is refused, or shown to the owner for what it is.
- A tool that returns the approval keys itself gets them stripped.
- A signed reply with a stale or missing `chat_state` runs nothing.
- Enrolment with a wrong, missing or replayed `approval_key_proof` stores no key.
- An unsigned device turn that asks a subagent, a schedule or an extension to run something changes nothing.
- A Mac turn in the same session, at the same time, is not restricted.
- An unsigned device message on a model that runs its own tools, and one that starts a recipe, answer 428 and start nothing. A failover in the middle of a limited or approved turn cannot move it to such a model, and an approval sent after the model was switched to one answers 409 and starts nothing.
- An unsigned private-media message can search but queues no download. A refused one stores nothing and does not mark the chat private. An accepted search marks it private, as today, and never falls through to the ordinary model.
- An approved turn runs exactly the approved calls once: changed arguments, a second run, another session's id, another device's id, an expired id and an empty list all fail.
- The approval card shows every blocked action, or says how many more there are.
- One shared test vector is checked by both the Rust and the Swift tests (`PermagentMobileTests/Fixtures/approval_proof_vector.json`). The Rust check accepts high-`s` signatures, because CryptoKit does not normalise them.

## Known limits, accepted

- What an unsigned turn reads stays in the chat, and the owner may not see it. So no tool that fetches from the network is on the read-only list, even one that calls itself read-only.
- Notes, captures and long-term memory written from a device can be read by a later signed turn.
- Older than this work: `/clear` empties the Mac's stored chat, but Claude Code seems to keep its own memory of the conversation until its process restarts (read in the code, not tried).
- A message planted before this version was installed carries no `fromDevice`, so a hidden one is taken for a note of the Mac's. A new chat after the update avoids it.
- For up to five minutes after a Face ID check, whoever holds the unlocked phone with the app open can approve. The app shows that state and offers to end it.
- Over plain HTTP outside Tailscale, someone on the network path could change the *text* of a decision on the phone's screen. They cannot sign anything. Tailscale and HTTPS addresses are not exposed to this.
- The reading tools stay available to a copied token, so it can read chats and notes until the phone is revoked on the Mac.
