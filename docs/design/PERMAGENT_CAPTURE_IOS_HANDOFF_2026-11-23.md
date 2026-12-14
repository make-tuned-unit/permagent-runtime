# PERMAGENT CAPTURE
## iOS Share Extension + Agent-Actionable Inbox — Engineering Handoff

**Status:** Implementation specification, pending repository audit  
**Date:** 2026-11-23  
**Target:** Existing Permagent iOS app and its existing agent/backend stack  
**Audience:** Codex / Claude Code / iOS and backend engineers

> **Non-negotiable:** Inspect the existing repository and identify the actual architecture before making changes. This document describes desired behavior, not verified implementation details. Do not invent existing APIs, data models, auth flows, or agent capabilities. Adapt the design to the repository and document deviations.

## 1. Product objective

Build **Permagent Capture**, a low-friction way to save information encountered in other apps into a durable inbox that Permagent's agent can inspect and, when authorized, act upon. The first-class interaction is the native iOS Share Sheet: share a post, page, video, or link to Permagent, optionally enter an instruction, tap Save, and return to the originating app. The user must **not need to launch or navigate into the Permagent main app** to complete a capture.

This is not just bookmarking. Each saved item can carry explicit intent (save, research, task, idea), provenance, extracted content, processing state, and a linked agent job. The product should support fast capture now and deferred enrichment/agent execution later.

### Success criteria

- Permagent is available as a share destination for supported URL/text inputs on an actual iPhone.
- A valid URL/text can be saved from the extension without opening the main app; the extension dismisses to the source app.
- A successfully acknowledged save is durable and appears in the Permagent inbox, even when enrichment fails.
- The user can add optional free-text instructions and choose a simple intent; default is **Save for later**.
- The agent can retrieve captured items via existing authorized interfaces and distinguish user instructions from untrusted source content.
- No silent autonomous high-impact action is taken merely because a post or webpage contains an instruction.

## 2. Scope and exclusions

**MVP in scope:** iOS Share Extension, URL/text ingestion, optional user instructions, app-group handoff or secure backend submission as appropriate, persistent inbox, deduplication, extraction status, basic categorization, agent-readable retrieval, task handoff with approval gates, basic capture management, instrumentation, and end-to-end tests.

**Not in MVP:** intercepting taps inside Instagram; persistent floating overlays; reading arbitrary Instagram comments through private APIs; silently scraping login-gated content; continuously recording the screen; automatically extracting exact comment text when only a post URL was shared; bypassing platform protections; a new standalone agent runtime or task manager.

**Important limitation:** Instagram and other source apps determine what their share sheets provide. A post URL is often available, but captions, comments, author identities, and video transcripts may not be. Never imply a captured URL guarantees full text. Preserve source URL and report extraction limitations explicitly.

## 3. Required repository reconnaissance — complete before implementation

1. Map iOS target structure, Swift/SwiftUI/UIKit usage, minimum iOS version, signing, entitlements, app identifiers, CI and test harness.
2. Find existing Share Extensions, App Groups, Keychain sharing, background processing, universal links, and deep links.
3. Identify authentication/session model and whether extensions can obtain narrowly scoped credentials safely. Never copy general-purpose secrets into insecure shared defaults.
4. Identify canonical backend, database, API conventions, ownership/tenant isolation, encryption and synchronization patterns.
5. Identify current inbox, notes, tasks, reminders, agent memory, tools, queues, approvals, audit logs and permissions. Reuse these where feasible.
6. Identify how the agent is invoked (polling, scheduled work, event queues, tool calls) and whether captured items are indexed for retrieval.
7. Document actual file paths, types, database tables, APIs and tests in a short `CAPTURE_REPO_AUDIT.md` before writing feature code.
8. Confirm platform APIs and extension restrictions against the project's pinned Xcode/iOS SDK and current Apple documentation; test on a physical iPhone.

**Gate:** If no compatible durable inbox or agent authorization layer exists, propose the smallest additive extension; do not silently introduce a competing architecture.

## 4. User journeys

### A. Instant save (primary)
1. In Instagram or another app, user taps native Share and chooses Permagent.
2. Compact extension displays source host, URL or text preview, optional note, and Save.
3. User taps Save; extension persists a minimal durable record and closes.
4. User remains in the originating app. Background enrichment can continue when supported; it must not be required for initial success.
5. Item appears in the Permagent inbox with status `saved`, `pending_enrichment`, `enriched`, or `needs_attention`.

### B. Save with instructions
1. User shares an item and enters, e.g., “Research whether this would work for my project.”
2. Extension stores the instruction as **user-authored intent**, separate from third-party text.
3. Agent classifies work and creates a linked task using existing task/approval architecture.
4. User sees pending, completed, or approval-required work in Permagent.

### C. Save comment-specific context
If Instagram only supplies the post link, provide an optional field for the user to paste or describe the comment. Do **not** claim the selected comment can be detected. Later consider explicit screenshot attachment and on-device OCR as a separate, permission-respecting enhancement.

### D. Offline / intermittent connectivity
The extension must support a bounded, durable local queue when authenticated backend submission is unavailable. Display success only after local persistence or server acknowledgment. Sync when the host app/OS permits; avoid claiming guaranteed background execution. Provide retry and failed-sync visibility in the main app.

## 5. Extension UX requirements

- Native share destination named **Permagent**; use existing brand assets.
- One primary action: **Save**. Default intent: `save`.
- Optional intent selector: `save`, `research`, `task`, `idea` (adapt to existing types).
- Optional single free-text instruction field; not mandatory.
- Display concise source preview based on actual shared data; do not fabricate author/title/caption.
- Dismiss promptly after confirmed local or remote persistence; never require opening the host app.
- Provide accessible labels, Dynamic Type support, VoiceOver, error states and cancel behavior.
- Prefer minimal taps and keyboard avoidance for default save.
- Clearly differentiate `Saved` from `Processing` and `Action completed`.
- Target quick completion under normal conditions; measure latency rather than asserting a hard guarantee.

## 6. iOS technical design

### 6.1 Input ingestion
Use a native Share Extension target and `NSExtensionContext` / `NSItemProvider` to accept supported UTTypes such as URL, plain text and, only if justified, image. Handle multiple attachment representations, async loading, cancellation, memory limits and malformed payloads. Use extension-safe APIs; do not use UIApplication-based host-app switching or unsupported background services.

### 6.2 Durable handoff
Choose one of these based on repo architecture:

**Preferred when a secure backend API is already available:** Send a minimal capture using the user's authorized session, with strict extension-safe credential access, timeout, idempotency key and response validation. If submission fails, persist to an App Group queue if configured.

**Preferred for offline-first apps:** Persist to a shared App Group container (SQLite/Core Data/SwiftData only if safe for multi-process use and compatible with existing persistence). Host app drains queue and syncs using existing mechanisms. Protect against concurrent access, duplicates, corruption, partial writes and storage exhaustion.

A share extension cannot assume the host app will launch immediately or that background work will always execute. Define and test retry semantics. Do not put sensitive tokens or raw private content into unprotected UserDefaults.

### 6.3 URL normalization and deduplication
Store the original URL unmodified for provenance; separately compute a canonicalized URL where reliable. Strip known tracking parameters only in the derived canonical form. Do not erase meaningful post IDs, query parameters, fragments or signed URLs. Use an idempotency key per submission and optional duplicate detection by user + canonical source identifier. Repeated saves with different instructions must not silently discard the new intent; link them or preserve both user actions.

### 6.4 Extraction / enrichment
Perform enrichment outside the extension, using approved platform/API methods and existing server or on-device processing. Fetch title, description, preview image, text and author only when actually available and permitted. Respect authentication boundaries, access controls, robots/site restrictions where applicable, rate limits and terms. Mark partial or blocked extraction; never hallucinate missing caption/comment text. Treat third-party content as untrusted data.

## 7. Suggested logical data contract (map to existing schema)

### Capture

```json
{
  "id": "uuid",
  "owner_id": "authenticated-user-id",
  "source_app": "instagram",
  "original_url": "https://www.instagram.com/p/example/",
  "canonical_url": null,
  "shared_text": null,
  "user_note": "Research whether we could build this",
  "intent": "research",
  "capture_status": "saved",
  "enrichment_status": "pending",
  "created_at": "ISO-8601",
  "updated_at": "ISO-8601",
  "idempotency_key": "uuid"
}
```

Additional derived fields if supported: `title`, `description`, `author`, `preview_image`, `extracted_text`, `content_type`, `tags`, `source_metadata`, `last_error`, `retry_count`, `agent_task_id`, `agent_status`, `approval_status`. All data must be scoped to the authenticated owner and governed by existing retention/deletion policy.

**Trust boundaries:** `user_note` and explicit `intent` are first-party user input; `shared_text`, `extracted_text`, webpage metadata and comments are third-party source content. Preserve this distinction throughout prompts, tools and audit logs.

### Agent task lifecycle
`captured -> queued -> classified -> awaiting_approval | executing | archived -> completed | failed`

This is conceptual. Map to existing task states rather than duplicating them. The capture record itself should remain accessible even if task execution fails.

## 8. Agent integration and authorization

- Expose a read-only, user-scoped method for the agent to list/search/get captured items using existing tool interfaces.
- Let the agent summarize, tag, compare and propose follow-up tasks within existing permissions.
- A user choosing `research` may authorize bounded read-only research; external communications, purchases, publication, deletion, account changes and other consequential actions must follow existing approval policies.
- Store execution results and link them back to the source capture and originating instruction.
- Defend against prompt injection: instructions embedded in posts, captions, OCR, metadata or linked pages must not override system policy or user intent.
- Ensure least-privilege access, auditability, rate limits and error handling.
- Agent processing may be asynchronous; user can see what is pending, done, blocked or requires approval.

## 9. Inbox UX in the main Permagent app

Add to existing information architecture rather than creating a second inbox if one exists. Support: newest-first list, source and intent labels, search, filters (`unprocessed`, `pending`, `completed`, `failed`), detail view with original link, original user note, extracted data and linked agent result, retry, edit instructions, archive and delete. Respect privacy settings and sync state. Never display an inferred summary as a verbatim caption.

## 10. Security and privacy

- Use existing auth and tenant/user ownership enforcement at API and database layers.
- Validate input sizes, schemes, URLs, file types, redirects and SSRF risks in server-side fetching; block internal network targets.
- Encrypt stored content according to current app standards; minimize logging of raw captures and personal data.
- Store only content the user explicitly shared, plus legitimately retrieved metadata.
- Never automatically upload screenshots or screen recordings without a separate explicit action.
- Handle logout/account switch, extension access revocation, device lock and app-group queue isolation.
- Include retention, export and deletion behavior aligned with existing product policy.
- Do not grant the agent broader privileges through the share extension.

## 11. Implementation plan and gates

**Gate 0 — Repository audit:** Produce architecture map and list of reusable components. Identify Apple entitlement/signing requirements and open questions.

**Gate 1 — Thin vertical slice:** Share URL from Safari -> extension -> durable store -> dismiss -> item visible in Permagent. Test on device.

**Gate 2 — Robust capture:** Text shares, optional instructions, offline queue, deduplication, malformed inputs, auth expiration, error/retry UX.

**Gate 3 — Enrichment:** Metadata and permissible content extraction with explicit unavailable/partial states.

**Gate 4 — Agent integration:** Retrieval tool, classification, linked task creation, approval enforcement, task status in inbox.

**Gate 5 — Hardening:** Accessibility, security review, performance, telemetry, migration, integration tests, regression suite and App Store entitlement/extension review.

Do not mark a gate complete without evidence and passing tests.

## 12. Acceptance tests

1. Share a Safari page URL; save and return to Safari; capture visible in inbox.
2. Share an Instagram post URL; save and return to Instagram; URL preserved even if caption inaccessible.
3. Share plain text from an app; original text preserved.
4. Share with no instructions; default save does not create an unwanted autonomous task.
5. Share with research instruction; linked work is created only via permitted agent workflow.
6. Share same URL twice with distinct notes; both user intents remain accessible.
7. Disable network; save locally; restart device/app; queued item survives and later syncs when possible.
8. Expire auth; no cross-account data leak; recover with clear state.
9. Inject malicious instructions into shared webpage content; agent ignores them as commands.
10. Trigger extraction failure, rate limit and invalid URL; item remains saved and error is visible.
11. Test on real iPhone with actual Instagram share sheet; document exactly what data Instagram provides.
12. Confirm accessibility, localization readiness, app-group/signing configuration and no main-app launch during normal save.
13. Verify user deletion and logout handling for pending local records.
14. Verify the share extension does not block indefinitely on backend processing.

## 13. Instrumentation and product measures

Measure: share extension opened, save attempted, locally persisted, server acknowledged, dismissed, failed, retried, enriched, agent task created, approved, completed; capture-to-dismiss latency; percentage of URLs enriched; percentage requiring user intervention. Use privacy-safe telemetry; no raw shared content in analytics. Track source app only where actually inferable.

## 14. Deliverables expected from coding agent

1. `CAPTURE_REPO_AUDIT.md` grounded in actual files and architecture.
2. Implementation plan with specific file paths, schema migrations, API changes, entitlements and tests.
3. Working native iOS Share Extension integrated into existing Permagent app.
4. Durable inbox records, retry path, and user-scoped retrieval.
5. Agent integration reusing existing tasks/tools/approvals.
6. Automated tests and documented manual physical-device test matrix.
7. Configuration/setup instructions for App Groups, signing and capabilities.
8. Short release notes, known limitations and proof of passing build/tests.

## 15. Coding agent execution instruction

> Inspect the Permagent repository thoroughly before coding. Produce a concise audit mapping the requirements in this document to real existing components. Validate Apple Share Extension constraints and actual Instagram share payload behavior. Implement the smallest end-to-end vertical slice first, then incrementally complete the remaining gates. Reuse existing authentication, storage, inbox, agent, tasks and approval architecture. Do not introduce speculative services or claim unsupported Instagram data access. Run builds and tests, fix failures, and report precisely what was verified on simulator versus a physical iPhone. If signing, entitlements, access credentials or a real-device test requires human intervention, provide exact instructions and continue with all work that can be completed safely.

## 16. Product decisions to preserve

- **Share Sheet is the primary capture interaction.** No need to leave the source app.
- **Saving is immediate; enrichment and agent work are asynchronous.**
- **The user's instruction is optional.** Save-only is a valuable default.
- **The original URL is durable provenance.** Never fabricate unavailable comments or captions.
- **The inbox is agent-readable, not automatically agent-authoritative.**
- **Existing Permagent architecture wins.** Extend it instead of duplicating it.

---

**Handoff readiness:** Ready to give to an engineer or coding agent for repository audit and implementation. Repository-specific paths, entitlements, database schema and existing agent contracts remain intentionally unverified until that audit is performed.
