# Grow Actions: why they go stale and shallow, and what to build

**Date:** 2026-11-09 · **Status:** investigation and design. No code was changed.
**Asked by:** the owner: "When I hit Review again, I want it to wipe the existing actions and reassess what will
really move the needle … it needs to use fresh data … each of the Grow recommendations [should be] based in the
latest research."
**Companion:** `docs/research/GROW_EVIDENCE_PLAYBOOK_2026-11-09.md` (the research playbook, written separately; it did
not exist yet when this was written). Section 7.6 defines how recommendations cite it.

**Method:**
- Read the code on the branch named below.
- Inspected the live database **read-only** (`sqlite3 "file:~/.permagent/spectral/permagent.db?mode=ro"`).
- No daemon runs, no writes, no paid API calls.
- Rows for the PiBye project appear only in aggregate counts.

---

## 0. Summary

**Why the actions are stale (ranked):**

1. **Nothing regenerates on its own, and Review never removes anything.** A review only *adds* up to five rows. Every
   untouched `suggested` row stays on the board indefinitely:
   - `persist` and `upsert_suggested` only insert or refresh rows (`growth_actions.rs:950-1035`,
     `store.rs:310-384`);
   - there is no generation schedule anywhere; the only caller is `POST …/growth-actions/generate`;
   - the only exit for an untouched suggestion is **Dismiss**, which blocks that advice for ever. Archive is refused
     on `suggested` rows (`growth_actions.rs:2015-2029`).

   Live result: **14 of the 19 open suggestions date from August** (10–12 weeks old).
2. **The open board is fed back as "do NOT restate".** Old suggestions block fresh advice on the same problem:
   - every non-archived row, stale ones included, is rendered into the prompt as forbidden ground and checked by a
     lexical guard (`store.rs:447-507`, `growth_actions.rs:624-629`, `971`);
   - the model is pushed to the margins;
   - on 2026-11-09 Evntally's review produced 2 suggestions; both were immediately Steward-dismissed and 1 more was
     dropped as a restatement. **Net new: zero.** The header timestamp still changed to "today".
3. **Review does not fetch fresh data, and the UI hides each card's age.**
   - The relay drain runs once a day (`analytics_drain.rs:54`), and Review does not call `drain_now`.
   - Cards carry no `created_at` or data window. The header shows only the *last review's* time
     (`GrowActions.tsx:242-246`), so August cards look current.
   - The coding-agent directive passes August figures as current (`codingAgentDirective.ts:47-80`).
   - Grocery Savers' actions were generated on 2026-08-21 and the project was never reviewed again. Its traffic
     **2.7×'d** since (828 sessions in the 30 days before the actions were generated → 2,202 in the last 30 days).

**Why they are shallow (ranked):**

1. **The only measurable targets are traffic metrics**: `pageviews | sessions | aeo_visits | bounce_rate`, site-wide
   (`metrics.rs:74-100, 242-320`). Any action that names none of them is discarded (`SYSTEM` `:615-623`,
   `split_targeted` `:806-835`).
   - A conversion or retention fix cannot be graded on the metric it is meant to move.
   - Live: **0 of 69 actions** target conversion; `conversion` + `retention` = 6/69.
2. **The model sees a traffic summary, not a diagnosis.**
   - It gets top-8 lists of pages, sources and events, and no funnel, per-page bounce, device split, period-over-period
     change, failure rate, retention or goal (`load_summary` `:1331-1428`, `render_summary` `:476-585`).
   - The conversion events that exist are often cut by `LIMIT 8`. GetLadle's `signup_complete` and Evntally's
     `event_save_attempt` / `membership_section_view` are cut.
3. **The prompt and the summary prime for SEO and AEO.**
   - A whole SEO/AEO heuristics paragraph sits in `SYSTEM` (`:610-614`).
   - Injected "AEO SIGNAL … worth making more quotable" and "CONTENT … is available as an action" blocks
     (`:552-583`).
   - Live: AEO + SEO + content = **30 of 69** actions; 25 of those 30 were dismissed.
4. **One call to the fast model, with no tools and no research** (`complete_fast`, `:1323`; `base.rs:911-941`), and a
   cap of 5 actions (`:792`, `:874`).
5. **Actions are scoped to "one paste into a coding agent".**
   - `SYSTEM` requires a ready-to-paste coding-agent prompt for every action (`:599-609`).
   - Verification is commit/path matching (`growth_verify.rs:561`).
   - Grow does not ask for small diffs anywhere (grep finds no such wording). It inherits the bias **structurally**:
     what one PR can ship is what gets proposed.
6. **The learning loop has produced no usable signal.**
   - Of 49 judged windows: **43 `confounded`**, 4 `inconclusive`, 2 `no_effect`, 0 helped, 0 hindered.
   - So `rank_with_history` (`:896-915`) has never had anything to rank on.
   - Site-wide metrics plus concurrent changes guarantee confounding (`power.rs:305-317`).

**Proposed Review semantics (detail in §7.1).** **Review = "Reassess with fresh data"**:

1. Drain the relay now.
2. Build a deterministic diagnosis over the last 28 days, compared with the 28 days before.
3. Generate diagnosis-first recommendations.
4. **Only if generation succeeds**, atomically move every *untouched* suggestion (`suggested`, never started, never
   verified) to a new **`superseded`** status, stamped with the review that replaced it.

What survives a Review:
- **Kept as-is:** `in_progress` (new), `done`, `verified`, `measuring`, `judged`, `archived`, and user-dismissed rows.
- **Superseded rows are never deleted.** They stay listed in a collapsed "Previous reviews" section, and their text is
  released, so fresh data can re-propose the same fix with fresh evidence.

Nothing that carries a baseline or outcome can be superseded, so the outcome loop is untouched.

---

## 1. Which code was analysed

Grow code is spread across several branches, and none of them holds all of it:

| Ref | Grow generation code | Analytics v2 / session stitching | Notes |
|---|---|---|---|
| `recovery/icloud-20261028` (main checkout HEAD `524a8cbd4`) | older: lacks `9adda4651` (text cut fix), `8e62d61cd`, the 09-26/27 harness fixes | **yes** (merge `524a8cbd4`, 10-19) | `review`, `SYSTEM`, `load_summary` are byte-identical to the branch below |
| **`fix/browser-addressbar-20261028`** (`fedc51233`) | **newest** (contains `9adda4651`, `8e62d61cd`, `5889056fe`) | **yes** (cherry-picks `fa4f7d05e`, `cf41eb5c8`, `85c783f76`) | **analysed; all line numbers below are from this branch** |
| `integrate/harness-20261108` | has `6d90c281a` (grow-deltas), lacks the 10-12+ fixes | no `analytics_sessions.rs` | |
| `origin/main` | `2080cf958` (09-07) | no | far behind |

The installed daemon (`/Applications/Permagent.app`, 1.31.0, built 2026-10-20) contains the same `SYSTEM` prompt and
snippet v2 (checked with `strings`). What the user sees today is therefore the code described here.

Generation-path line numbers (`SYSTEM` `:587`, `load_summary` `:1331`, `review` `:1739`) are identical on HEAD and on
the analysed branch.

---

## 2. Current state: the end-to-end flow

```
[Review button] GrowActions.tsx:132-142  POST /api/projects/{id}/growth-actions/generate
   └─ regenerate()  growth_actions.rs:1682-1712   (in-memory one-review-per-project slot :81-130; returns immediately, generating=true)
       └─ tokio::spawn run_review() :1719 → review() :1739-1885
            1. period_days = 30 (hard-coded)                                     :1740
            2. load_summary(): ~10 SQL aggregates over analytics_events          :1331-1428
            3. Steward: dismiss suggested/done rows already present in repo      :1748 → growth_verify.rs:334-379
            4. readiness(): ≥20 pageviews or stop with a reason                  :450-469
            5. brief = summary + repo HEAD/8 commits + open board (≤20 rows shown, all checked)
                     + this project's helped/hindered/no_effect outcomes + cross-project pool   :1759-1778
            6. generate(): ONE provider.complete_fast("growth-actions", SYSTEM, brief)          :1298-1327
            7. parse_actions(): JSON → ≤5 actions, enums normalised, text capped                :680-794
            8. split_targeted(): drop any action without targetMetric+targetDir; ONE corrective retry  :806-858, :1784-1821
            9. rank_with_history(): impact, confidence, then per-category helped−hindered      :896-915
           10. persist(): fingerprint + token-overlap "restates" guard vs whole board; upsert 'suggested'  :950-1035
           11. Steward pass again on the new rows                                              :1851
           12. store(): merge prose (evidence/steps/impact/confidence) into projects.metadata_json["growth_actions"]  :1550-1626
       └─ emit project_changed(id, "growth_actions") → UI refetches                           :1733-1736
[GET] get_actions() :1654 → assemble() :1630 → render_board() :1159-1250
       rows from growth_actions table, prose joined by fingerprint → actions / tracking / archived / dismissed
```

### 2.1 Trigger

- **The Review button is the only trigger.** It is labelled "Review my analytics" or "Review again"
  (`GrowActions.tsx:259-278`).
- **No schedule.**
  - `growth_sweep.rs` runs every 6 h (`:33`), but it only judges measurement windows and "never calls a model"
    (`:1-17`).
  - `steward_sweep.rs:134` only *dismisses* already-present suggestions.
  - No other code calls the generate route.
- **The deterministic "growth inbox"** (`routes/grow.rs:1-31`) is separate. It ranks social-posting and goal levers
  without a model and is unrelated to analytics actions.

### 2.2 Data inputs and window

- **Window:** a fixed **30 days** (`:1740`); `created_at >= datetime('now','-30 days')`.
- **What `AnalyticsSummary` holds** (`:430-447`):
  - pageviews and device signatures;
  - sessions, bounce rate and pages per session, all site-wide;
  - bots excluded;
  - top 8 each of pages, entry pages, sources (first-touch), referrers, campaigns and **event names (counts only)**;
  - AEO visits and days with traffic.
- **Freshness:** relay-and-drain sites are pulled **once a day** (`analytics_drain.rs:54`). Review reads whatever the
  last drain stored. `drain_now` exists (`:498`), but only the analytics panel's Refresh calls it
  (`first_party_analytics.rs:1018`).

### 2.3 Model and prompt

- **The provider and model are the global `GOOSE_PROVIDER`/`GOOSE_MODEL`.** This install has `anthropic` /
  `claude-haiku-5-5`, read through `complete_fast`, i.e. the provider's fast model if one is configured.
- **One call**, plus one corrective retry only when targets are missing.
- **No tools, no web, no research.**
- **`SYSTEM`** (`:587-642`):
  - "grounded or silent";
  - 2–5 actions;
  - each must carry a paste-ready coding-agent artifact;
  - a paragraph of SEO/AEO heuristics;
  - a mandatory `targetMetric` from the four traffic metrics;
  - "do NOT restate" the open board and "do NOT propose" what is already in the repo.

### 2.4 Validation, dedupe, ranking, storage

- **Dedupe:**
  - exact fingerprint `sha256(project␟norm(title)␟norm(recommendation))` (`store.rs:155-163`), under
    `UNIQUE(project_id, fingerprint)`;
  - plus a token-overlap "restates" guard: Dice ≥0.6 on the full text or ≥0.55 on titles (`store.rs:219-286`), checked
    against **every non-archived row** (`board()` `store.rs:447-456`).
- **Ranking:** `impact` › `confidence` › the category's helped/hindered history (`:896-915`). The model's own
  high/medium/low labels are the primary sort key.
- **Storage:**
  - durable rows live in `growth_actions` (status, target, baseline, verification);
  - `evidence`, `steps`, `impact` and `confidence` live **only** in the metadata prose cache, capped at 100 entries
    (`:1533`). An evicted card renders with empty evidence and no impact.
  - On re-proposal, `upsert_suggested` refreshes title and recommendation but **keeps the original `created_at`**
    (`store.rs:347-348`).

### 2.5 What "Review again" does today

It **regenerates and adds**. It does not wipe, re-rank or re-display:

| Question | Answer | Evidence |
|---|---|---|
| Regenerates? | Yes: a new model call | `:1780` |
| Removes old suggestions? | **No.** The only removals are the Steward's "already in repo" dismissals | `:1748`, `:1851` |
| Re-ranks old cards? | No. Old cards keep their cached rank or sort last | `render_board` `:1194`, `:1242` |
| Pulls fresh analytics? | It reads the DB live, but does **not** drain. Relay data can be up to 24 h old | `analytics_drain.rs:54` |
| Why do 2026-08-21 actions still show? | Grocery Savers was never reviewed again (cache `generatedAt` 2026-08-21T11:13Z). On projects that *were* reviewed, old `suggested` rows survive every review, and the UI never shows their age | §3 |

### 2.6 Lifecycle and outcome loop

States (`store.rs:20-48`):

- `suggested`: written by `persist`.
- `dismissed`: set by the user, or by the Steward when the change is already in the repo. It stays on the board, and
  its text can never be re-proposed.
- `done`: requires a pre-registered target (`:2063-2074`).
- `verified`: set by `verify_action` (`:2188-2345`), which freezes a baseline with `sweep::snapshot_baseline`.
- `measuring` / `judged`: set by `growth_sweep` at 7/14/28 days (`metrics.rs:55`). `power::judge` (`power.rs:276`)
  checks confounders **first** (`:305-317`).
- `archived`: the user's shelf. It releases the text for re-proposal, and is refused from `suggested` (`:2015-2029`).

Learning reads `helped`/`hindered`/`no_effect` (`store.rs:807-818`). Pooled cross-project notes are computed from
outcomes (`pooled.rs`).

There is **no "accepted" or "in progress" state.**
- Copy and Send-to-agent change nothing on the server (`ActionCard.tsx:180-202`).
- `complete_from_harness` refuses to infer completion (`:2912-2947`).

So the server cannot tell a card the user is working on from one they never opened.

---

## 3. Live data (read-only inspection, 2026-11-09)

**Board:** 69 `growth_actions` rows:

| Status | Rows |
|---|---|
| suggested | 19 |
| dismissed | 29 |
| judged | 10 |
| measuring | 6 |
| archived | 4 |
| verified | 1 |

- **Age of open suggestions:** 14 of the 19 `suggested` rows were created **2026-08-14 → 2026-08-31**. The newest is
  2026-10-30. Three (Evntally, 08-14) carry **no target metric**, so they cannot be verified without asking the user.
- **Last review per project** (`metadata_json.growth_actions.generatedAt`):

  | Project | Last review |
  |---|---|
  | Grocery Savers | 2026-08-21 |
  | World Litter Run | 2026-08-19 |
  | Kinrows | 2026-08-26 |
  | Atlas Atlantic | 09-29 |
  | GetLadle | 10-30 |
  | Evntally | **11-09 14:12Z** |

- **The analytics are fresh but the actions are not.** All 12 instrumented projects queried (PiBye excluded) have
  events through 11-08 or 11-09.
  Six of them have **never been reviewed**: Aidvocate, IckyPicker, Intoponet, Plant Nanny, Reckonize, Permagent.
- **Grocery Savers then vs now.** The action used as a harness task said "844 sessions … 87% bounce". A query of the
  30 days before 08-21 gives 828 sessions and 1,593 pageviews; the last 30 days give **2,202 sessions and 3,516
  pageviews** (585 sessions in the last 7 days). Top entry pages now:

  | Entry page | Entries | Bounce |
  |---|---|---|
  | `/blog/canadian-grocery-stores-ranked-by-price-2026/` | 519 | 81% |
  | `…how-much-canadians-spend…` | 481 | 79% |
  | `…cheapest…comparison/` | 195 | 75% |
  | `…costco-walmart-superstore…` | 121 | 88% |
  | `/` | 103 | 57% |

  The harness prompt itself says "The Grow actions were generated 2026-08-21"
  (`recovery/harness-resume-20261028/run_growth_task.py:68-80`).
- **The Nov 9 Evntally review**, exactly the user's complaint:
  - it minted 2 suggestions ("Expand ChatGPT AEO citation … Event schema and FAQ", "Promote /discover page in organic
    search…");
  - both were dismissed as already in the repo (`droppedAsAlreadyPresent: 2`), and 1 more was dropped as a restatement;
  - the board still shows 8 suggestions dated 08-14 → 10-30.
  - Evntally rows were minted on 12 distinct dates. The later reviews mostly mint AEO/SEO variants that get dismissed:
    **all 13** dismissed Evntally rows are AEO (8), SEO (3) or acquisition (2).
- **Duplicates survived the guard.** "Instrument … conversion funnel events" appears as 3 `suggested` rows (08-14,
  08-19, 10-30). GetLadle's "/myrecipes vs /MyRecipes" appears 3 times (08-31 and 09-18 suggested, 10-30 measuring).
- **Category mix (all 69):**

  | Category | Rows | Dismissed |
  |---|---|---|
  | ux | 18 | |
  | aeo | 17 | 16 |
  | measurement | 12 | |
  | seo | 9 | 6 |
  | conversion | 5 | |
  | content | 4 | |
  | acquisition | 3 | |
  | retention | 1 | |

  Targets: bounce_rate 24, aeo_visits 18, sessions 14, pageviews 9, none 4.
- **Outcomes:** 49 judged windows: **43 confounded**, 4 inconclusive, 2 no_effect, **0 helped, 0 hindered**.
- **Signal that exists but is unused** (last 30 days):
  - **Evntally (3,761 sessions/week):** `event_cta_impression` 28,074 → `event_cta_click` 4,490; `scroll_depth`
    20,877; `event_cta_time_to_interaction` 4,353; `event_save_attempt` 459; `membership_section_view` 406;
    `onboarding_step_view` 348. The last three are cut by `LIMIT 8`.
  - **GetLadle:** signup steps exist. 88 sessions fired `signup_view` and 39 fired `signup_complete` (unordered
    distinct-session counts). `signup_complete` ranks 12th, so the model never sees it. GetLadle is the only project
    sending `user_id` (40 users), which means retention is measurable there today.
  - **Grocery Savers:** `receipt_scan_failed` 4 vs `receipt_scan_succeeded` 2 is a user-issue signal. Product events
    exist (`list_item_added`, `price_alert_item_watched`).
  - **Country** is populated on most drained projects; nothing reads it.
  - **Device** is not collected at all.

---

## 4. What the generator sees vs. what exists

| Signal | Collected now? | Shown to the UI? | Seen by the generator? | Gap / smallest fix |
|---|---|---|---|---|
| Pageviews, sessions, bounce, pages/session (site-wide) | yes | yes | yes | — |
| Period-over-period change | computable | **yes** (`first_party_analytics.rs:1689-1700`) | **no** | add to the brief |
| Daily trend | yes | yes (`by_day`) | no | weekly series in the brief |
| Entry pages | yes | yes | top 8, **counts only** | add per-entry bounce, exits and conversion |
| Per-page engagement (pages/session by entry, exit rate) | computable from sessions | no | no | diagnosis SQL |
| Funnels (ordered, session-based, biggest drop, time between steps) | computable (`analytics_funnel.rs:193`) | yes, user-defined (`FunnelPanel`) | **no** | auto-detect from event names plus saved funnels |
| Conversion events / goal | events yes; **no declared goal** | top 10 events | top 8 names (cut) | per-project goal setting |
| Signed-up users (people, via `user_id`) | where the site sends `user_id` | **yes** (`:1444-1517`) | no | add, plus cohort retention |
| Retention / returning users | only via `user_id`; `visitor_hash` rotates daily | no | no | `identify()` in the snippet; D1/D7/D28 cohorts |
| Failure events (`*_failed`, `*_error`) | where instrumented | in the event list | only if in top 8 | failure-rate detector |
| Scroll depth / time to interaction | where the site instruments it (Evntally) | event list | no | generic engagement capture in snippet v3 |
| Device split | **no**: UA hashed and discarded (`:2127-2160`) | no | no | store a `device` class at ingest |
| Country | yes (column) | no | no | add to the diagnosis |
| Core Web Vitals / performance | **no** | no | no | snippet v3 `web_vitals` event |
| JS errors | **no** | no | no | snippet v3 `js_error` event |
| Rage / dead clicks | **no** | no | no | opt-in autocapture |
| Search console (queries, CTR, position) | **no** | no | no | optional GSC/Bing connector |
| Revenue | no (funnel supports a `value` prop; `finance.rs` is personal investing, unrelated) | funnel value | no | `purchase` event with value, or Stripe read-only |

---

## 5. Why the actions are stale: root causes, ranked

1. **Add-only lifecycle, with no expiry and no exit for untouched advice.**
   - `persist` never retires anything.
   - An untouched card can only be Dismissed, which bans the advice for ever. Archive is refused
     (`:2015-2029`), deliberately, because archiving releases the text.
   - So users leave stale cards in place, and they accumulate.
2. **Stale cards block fresh ones.**
   - `board()` returns every non-archived row and is used for both the prompt and the guard (`store.rs:447-456`).
   - `render_board` tells the model "Do NOT restate any of these … return fewer actions or none" (`store.rs:482`,
     `:505`).
   - A stale "rewrite the homepage hero" stops a fresh "rewrite the homepage hero, bounce is now 57%" from ever
     appearing.
3. **No schedule, and Review does not drain.**
   - Projects nobody presses Review on (Grocery Savers) keep August advice.
   - Relay data is up to 24 h old at press time.
4. **Age is invisible.**
   - `ActionIdentity` (`:151-185`) has no `created_at` or data window. The header timestamp is the review time
     (`GrowActions.tsx:242-246`).
   - Re-proposals keep their original `created_at` (`store.rs:347-348`).
   - The directive sent to coding agents carries no date (`codingAgentDirective.ts`).
5. **Evidence detaches from rows.** Prose lives in a capped cache (`:1533`). Old cards lose their evidence text, so
   their staleness can't even be judged from the card.

## 6. Why the actions are shallow: root causes, ranked

1. **The measurement set decides what can be recommended.**
   - `TargetMetric` is closed to four site-wide traffic metrics (`metrics.rs:74-100`).
   - `SYSTEM` says an action that maps to none of them "is discarded and never reaches the user" (`:620-623`).
   - Conversion, retention and checkout fixes either get proxied onto `bounce_rate` (all 5 `conversion` rows target
     bounce or pageviews) or dropped.
   - This is the strongest driver toward traffic and SEO tweaks.
2. **The input is a traffic summary, not a diagnosis.**
   - There are no funnels, per-page bounce, deltas, failure rates, goal or retention.
   - The model cannot answer "where do people drop off" or "why is conversion X", because none of that is in the brief.
3. **SEO/AEO priming.** `SYSTEM` `:610-614` and the injected `AEO SIGNAL` / `CONTENT` blocks (`:552-583`) offer
   content and AEO as ready-made actions. The model takes the offer: 30 of 69 actions are content/SEO/AEO.
4. **Fast model, single shot, no research, cap of 5.** There is no step that reasons about the funnel before
   recommending, and no evidence base for "what moves conversion" beyond the model's priors.
5. **Coding-agent shaping.** Every action must be a self-contained coding-agent prompt (`:599-609`). Verification
   favours commits that touch named paths. Owner-level moves (pricing, positioning, onboarding redesign, lifecycle
   email, experiments) don't fit that shape.
6. **The guard pushes toward the margins.** "Do not restate", plus the Steward dismissing anything whose markers are in
   the repo, leaves only narrow variants such as "expand ChatGPT AEO to Perplexity".
7. **Measurement can't reward big moves.**
   - Site-wide metrics dilute page-level fixes.
   - Any second verified action in the window makes the verdict `confounded` (`power.rs:305-317`): 43 of 49 windows.
   - With zero helped/hindered verdicts, ranking falls back entirely to the model's own impact label.

---

## 7. Proposed design

### 7.1 Review = fresh reassessment (precise semantics)

The button is relabelled **"Reassess with fresh data"**. A confirmation line reads: "Replaces N untouched suggestions.
Work in progress and anything being measured is kept."

**Order of operations** (inside the existing per-project slot, `begin_review`):

1. **Freshen.**
   - If the project drains from a relay, call `analytics_drain::drain_now` with a timeout of about 60 s. Sovereign
     mode is already honoured.
   - Record `data_through = max(created_at)` and any drain error. On drain failure, continue, but say "data as of
     <last drain>".
2. **Diagnose (§7.2, Stage A).** Deterministic SQL over the **last 28 days vs the previous 28 days**. Whole weeks
   match the measurement windows (`metrics.rs:55`). Write a `growth_reviews` row holding the window, `data_through`
   and the diagnosis JSON.
3. **Generate (Stage B)** against a board that **excludes the suggestions about to be superseded**. The model sees:
   - in-flight work (`in_progress`, `done`, `verified`, `measuring`): "do not duplicate";
   - judged results;
   - user-refused advice: "do not re-propose";
   - Steward "already shipped" findings: "this exists in the repo".

   Previous untouched suggestions appear, if at all, only as "previously suggested; re-propose only if the fresh data
   still supports it, citing the fresh figures".
4. **Validate and rank (§7.3–7.5).**
5. **Swap, only on success, in one transaction.**

   ```sql
   UPDATE growth_actions
      SET status = 'superseded', superseded_at = :now, superseded_by = :review_id
    WHERE project_id = :pid AND status = 'suggested'
      AND started_at IS NULL AND verified_at IS NULL AND baseline_json IS NULL
      AND created_at < :review_started_at;
   ```

   Then persist the new rows with `review_id`.
   - If generation fails, or yields nothing that passes validation, **the old board stays**. The reason is shown, and
     the review row records the failure.
   - A wipe that leaves the user with nothing because a provider call failed is worse than staleness.
6. **Announce** with `project_changed`, as today. Feed `brain_feed` a "superseded by review X" note, so agent memory
   stops treating the old advice as current (`upsert_suggested` feeds "suggested" at `store.rs:371-381`).

**State table: what survives a Review.**

| Status before Review | After Review | Why |
|---|---|---|
| `suggested`, never started | **`superseded`** (kept, listed under "Previous reviews") | the stale advice the owner wants wiped; archived, not deleted |
| `in_progress` (**new**: set by Send to agent or an explicit "Start") | unchanged | the owner is acting on it |
| `done` (target pre-registered) | unchanged | awaiting verification; carries a claim |
| `verified` / `measuring` / `judged` | unchanged | baseline frozen; the outcome loop depends on it |
| `archived` | unchanged | the user's shelf; may still owe windows (`growth_sweep.rs:8-12`) |
| `dismissed`, user | unchanged, still blocks re-proposal | the owner said no (see open question 1) |
| `dismissed`, Steward "already in repo" | unchanged; shown to the model as "shipped", not as "refused" | needs a new `dismissed_reason` column to separate the two |

**Re-proposal of superseded text.** Extend the resurrection clause in `upsert_suggested` (`store.rs:345-351`) from
`archived AND verified_at IS NULL` to also cover `superseded`. An identical re-proposal then gets a fresh
`created_at` and `review_id` instead of colliding on `UNIQUE(project_id, fingerprint)`. The `restates` guard checks
only the in-flight, judged and refused rows, never superseded ones.

**Outcome-loop safety:**
- Superseded rows by construction have no `verified_at`, baseline or outcomes. Neither `pending_measurement`,
  `learnable_outcomes` nor `pooled` ever sees them.
- Nothing is deleted. `reject_pointless_archive` keeps its meaning: the user's Archive is still refused from
  `suggested`, and supersede is a separate, machine-only transition.

**Visibility of age:**
- `ActionIdentity` gains `createdAt`, `reviewId` and `dataWindow {start, end, dataThrough}`.
- Each card shows "From data Oct 12 – Nov 9".
- The directive gains "Evidence window: … (generated …). Check the figures are still current before acting."

### 7.2 Diagnosis-first generation

**Stage A: deterministic diagnosis.** No model, unit-testable, effectively free. It reuses
`app_views::analytics_summary` (`crates/goose/src/app_views.rs:171`) and `analytics_funnel::compute`, so Grow, the
UI and `observe_app` share one definition. Today `load_summary` duplicates those SQL queries. Every finding gets a
stable key (`D-ENTRY-3`, `D-FUNNEL-signup-2`) that recommendations must cite.

1. **Trend:** 28 d vs the previous 28 d for sessions, pageviews, bounce, pages/session, goal conversions and signed-up
   users; plus a 12-week weekly series.
2. **Acquisition quality:** per first-touch source/medium (`attribution::rollup_traffic_sources`): sessions, bounce,
   pages/session, goal-conversion rate. Answers "which channels bring users who do something".
3. **Landing pages:** per entry page: entries, bounce, pages/session, goal conversion, Δ vs prior.
   Opportunity = `entries × max(0, bounce − site_median_bounce)` (sessions lost relative to typical).
4. **Funnels:**
   - owner-saved funnels;
   - **auto-detected** chains from event names (`X_view → X_start/attempt → X_complete/succeeded`; `signup_*`,
     `checkout_*`, `onboarding_step_*` ordered by `step_number`).
   - For each, compute ordered session conversion, the biggest drop step, and median time between steps.
5. **User issues:**
   - failure rate for `*_fail*|*_error*` vs its `*_attempt|*_succeeded` siblings (Grocery Savers receipt scan,
     Evntally `event_save_failure`);
   - entry pages bouncing far above the median;
   - when collected (§7.7): JS error rate by page, CWV p75 by page template, rage/dead clicks.
6. **Retention and stickiness:**
   - with `user_id`: weekly actives, D1/D7/D28 return, cohort table;
   - without it: an explicit "not measurable; instrument `identify()`" finding, never an estimate.
7. **Segments:** device (once collected) and country: bounce and conversion by segment, where n is big enough.
8. **Data quality:** bot share, rows without a session, drain lag, events missing expected properties. These become
   `measurement` recommendations only when they block a diagnosis.
9. **Power:** per candidate metric and scope, the minimum detectable change at this project's traffic (`power.rs`).
   Lets the generator see that "a 5% lift on a 46-session/week site will read inconclusive".

**Stage B: model synthesis.** One call on the configured *analyst* model (§7.5, cost in §10). Inputs:
- the diagnosis tables (compact; only findings above materiality thresholds);
- the playbook excerpt selected **deterministically** by the diagnosis tags (§7.6);
- in-flight, judged and shipped context;
- repo HEAD and recent commits.

Output contract:
1. `diagnoses[]`, written **before** any recommendation, answering in order:
   - where users drop off;
   - why conversion is where it is;
   - what the user-facing issues are;
   - what limits stickiness.

   Each diagnosis cites `D-*` keys.
2. `recommendations[]` (schema in §7.4).

**Stage C: deterministic validation.** Drop and count (as `dropped_*` is counted today):
- recommendations whose evidence keys don't resolve;
- playbook IDs that don't exist;
- metrics outside the closed set;
- targets below the power floor, which are kept but flagged "likely inconclusive".

Remove the SEO/AEO priming:
- `SYSTEM` `:610-614` goes;
- the injected `AEO SIGNAL`/`CONTENT` nudges at `:552-583` become neutral facts inside the diagnosis.

SEO and AEO recommendations still happen, when the diagnosis (and, later, search-console data) supports them.

### 7.3 Impact ranking

The score is computed **on the server**, not taken from the model's high/medium/low labels:

```
reach        = sessions/week the diagnosis attributes to the problem (entries to that page, sessions reaching that funnel step…)
lift         = midpoint of the playbook entry's typical effect range for this intervention, × the model's fit factor (0.5–1.0)
value        = per-conversion value if a goal value is set, else 1
confidence   = min(data sufficiency [denominator vs power floor], playbook evidence grade A/B/C → 1.0/0.7/0.4)
effort       = S/M/L → 1/2/4 (model-proposed, owner-editable)
score        = reach × lift × value × confidence ÷ effort
```

- **Primary recommendations:** the top 3–5 by score, each with a mandatory one-sentence **"why this moves the
  needle"** that names reach × lift in plain numbers ("~520 entries/week land here; the top entry pages convert at
  0.4% vs 2.1% site-wide; the playbook's above-the-fold answer pattern typically yields +10–25% engagement").
- **Minor tweaks** (reach under 5% of weekly sessions, or score below 20% of the top score) are **batched** into at
  most one "Quick wins" card: one directive, several items, one shared measurement. Batching also keeps concurrent
  verified changes down, which reduces `confounded` verdicts.
- `rank_with_history` stays as the final tie-break. It has no data today and will have more once measurement stops
  being confounded (§7.5).

### 7.4 Recommendation schema

Replaces the free-form `GrowthAction` fields. The fields **marked "column"** move out of the 100-entry prose cache and
onto the row, so they survive and can later be calibrated (the proposal notes calibration "needs the columns its own
Schema block omits").

```jsonc
{
  "title": "Put the answer and comparison table above the fold on the top 4 blog entry pages (mobile)",
  "diagnosisRefs": ["D-ENTRY-1", "D-ENTRY-2", "D-TREND-bounce"],     // must resolve, or the rec is dropped
  "evidence": "519 + 481 entries/30d at 81% / 79% bounce vs 57% on /; conversion to list_item_added 0.3% vs 1.4% from /",
  "whyItMoves": "≈1,000 entries/month land on pages that bounce 22pp above the site; halving that gap ≈ +110 engaged sessions/month",
  "category": "conversion | activation | retention | ux | performance | acquisition | measurement | content | seo | aeo",
  "intervention": "above_fold_answer",                                  // playbook intervention tag
  "playbookRefs": [{ "id": "GEP-UX-04", "claim": "answer-first layouts reduce pogo-sticking" }],  // validated IDs
  "recommendation": "…", "steps": ["…"],
  "artifactKind": "prompt | post | brief | none",                     // `brief` = owner decision / non-code work
  "artifact": "…",
  "effort": "S | M | L",                                              // column
  "impact": { "reach": 240, "liftLow": 0.10, "liftHigh": 0.25, "score": 41.2 },  // column(s); score is the server's
  "confidence": "high | medium | low",                                // column; server-derived
  "measurementPlan": {                                                 // column (JSON)
    "metric": "bounce_rate | sessions | pageviews | aeo_visits | conversion_rate | funnel_step_rate | retention_d7",
    "event": "list_item_added",                                        // for conversion_rate
    "scope": { "entryPathPrefix": "/blog/" },                          // optional; reduces confounding
    "dir": "down",
    "baseline": { "value": 0.80, "denominator": 1195, "window": "2026-10-12..2026-11-09" },  // computed server-side
    "target": 0.72,                                                    // checked against the power floor
    "windows": [14, 28],
    "guardrail": { "metric": "conversion_rate", "event": "list_item_added", "mustNotDrop": true }
  },
  "experimentDesign": "before_after_whole_weeks | ab_split | staged_rollout",  // ab only above a traffic floor
  "dataWindow": { "start": "2026-10-12", "end": "2026-11-09", "dataThrough": "2026-11-09T14:02Z" }
}
```

### 7.5 Measurement that can reward a big move

These belong to the shallowness fix, because metrics decide which recommendations survive.

- **Extend the closed `TargetMetric` set** (`metrics.rs:74-100`):
  - `conversion_rate:<event>`: sessions reaching the event ÷ sessions;
  - `funnel_step_rate:<from>><to>`;
  - `retention_d7`, only where `user_id` exists.

  Persist them as the same `target_metric` text (e.g. `conversion_rate:signup_complete`), so existing values parse
  unchanged.
- **Optional `scope`** (entry-path prefix, path, device) applied inside `load_window` (`metrics.rs:242-320`).
- **Confound only when scopes overlap.** In `power::judge` / `store::verified_between` (`power.rs:305-317`,
  `store.rs:663-690`), a change on `/blog/*` no longer confounds a change on `/signup`.
- **Serialise per scope.** When a recommendation's scope overlaps an action already being measured, the card says
  "measuring X on the same pages until <date>; shipping this now will confound both", rather than letting it happen
  silently.

### 7.6 The research playbook as a citation source

- The playbook (`GROW_EVIDENCE_PLAYBOOK_2026-11-09.md`) is compiled into a machine-readable, versioned file at
  `crates/goose/src/growth/playbook.json` and loaded with `include_str!`. That means no network and no per-review
  research cost, and every citation is reproducible.
- Each entry carries:
  - `id` (`GEP-<AREA>-<nn>`), `title`, `interventions[]` (tags) and `diagnosisTags[]`;
  - `evidenceGrade` (A: controlled study or large-scale A/B corpus; B: credible industry benchmark; C:
    expert/heuristic);
  - `typicalEffect {metric, low, high}` where the source supports it;
  - `measurement` (how to measure it well), `source` (title, year, URL) and `reviewedAt`.
- **Selection is deterministic:** diagnosis tags → matching entries, capped at about 15 per review, so the prompt stays
  bounded.
- **Validation:** an unknown ID drops the recommendation (counted as `droppedForBadCitation`). The UI renders each ID
  as a link to the playbook section and shows `reviewedAt`, so stale research is visible too.
- **Freshness:** the playbook is versioned. A periodic research refresh is an owner-triggered task (open question 7),
  not something every Review pays for.

### 7.7 Missing instrumentation (smallest change for each)

| Need | Smallest change | Where | Privacy note |
|---|---|---|---|
| **Declared goal** (what "conversion" means per site) | `growth_goal {event, valueProp?}` in project metadata; picker reuses `first_party_step_options` (`first_party_analytics.rs:1184`); auto-suggest candidates (`*_complete`, `signup_complete`, `purchase`) | server + Grow Analytics lens | none |
| **Device class** | `classify::device_class(ua)` → `mobile/tablet/desktop` stored in a new `analytics_events.device` column; derive from the relay's `user_agent` too | `analytics_classify.rs`, `collect` `:2092`, `analytics_drain.rs:739` | coarse class only; the UA is still discarded |
| **Viewport bucket** | snippet v3 sends `w` bucketed to 360/768/1024/1440 | `analytics_snippet.js` `send()` `:50-66` | bucket, not the exact size |
| **Engagement time + max scroll** | on `pagehide`/`visibilitychange`: one `engagement` event with active ms (capped at 30 min) and max scroll % | snippet v3 | per page, no ID |
| **Core Web Vitals** | `PerformanceObserver` for LCP, INP and CLS (~1 KB, no library) → one `web_vitals` event per page on `pagehide` | snippet v3 | none |
| **JS errors** | `error` + `unhandledrejection` → `js_error {msg (first 120 chars, URLs/emails/digit runs stripped), file basename, line}`; at most 3 per page | snippet v3 + `sanitize_properties` | strip PII server-side as well |
| **Rage / dead clicks** | extend opt-in `autocapture()` (`:103-117`): rage = ≥3 clicks within 1 s / 30 px; dead = a click on a non-interactive element with no navigation or DOM change within 1 s; descriptor = tag + `aria-label`/`data-*` (truncated), never text content | snippet v3 | opt-in per site |
| **Retention identity** | `permagent.identify(hashedUserId)` attaches `user_id` to later events in the tab (sessionStorage); the site hashes it | snippet v3 | site-controlled pseudonymous ID; no cross-site or persistent device ID |
| **Revenue** | document `permagent.event('purchase', {value, currency})`; the diagnosis reads `value` (the funnel already supports it). Later: read-only Stripe | snippet docs + diagnosis | aggregates only |
| **Search demand** | optional Google Search Console / Bing Webmaster connector: queries, impressions, CTR, position by page | new connector (L) | OAuth token in keychain; sovereign-mode gated |

Bump the snippet to **v3** (`window.permagent.v = 3`). The existing re-entry guard and `verify_install`
(`first_party_analytics.rs:1770`) are where the version check lives. The agent prompt for installing the snippet
(`agent_prompt_for` `:411`) gains the `identify` and goal-event guidance.

---

## 8. Implementation plan

Ordered so each phase is shippable on its own. Phase 1 delivers what the owner asked for directly; phases 2–3 deliver
"what really moves the needle". Sizes: S ≈ under ½ day, M ≈ 1–2 days, L ≈ 3+ days.

**Phase 1: Review = fresh reassessment (lifecycle and freshness only)**

1. **S** `crates/goose/src/session/spectral_schema.rs` (`apply_growth_actions_schema` `:4724`; idempotent `ADD COLUMN`
   pattern `:4785-4800`):
   - add `review_id`, `started_at`, `superseded_at`, `superseded_by` and `dismissed_reason` to `growth_actions`;
   - `CREATE TABLE IF NOT EXISTS growth_reviews(id, project_id, started_at, finished_at, window_start, window_end,
     data_through, drain_status, model, input_tokens, output_tokens, outcome, reason, superseded_count, minted_count,
     diagnosis_json)`.
2. **S** `crates/goose/src/growth/store.rs`:
   - add `STATUS_SUPERSEDED` and `STATUS_IN_PROGRESS` to `STATUSES`;
   - `supersede_untouched(pool, project_id, review_id, before)`, using the guarded `UPDATE` in §7.1;
   - widen the `upsert_suggested` resurrection to `superseded`;
   - `board()` excludes superseded rows;
   - `set_status` records `started_at` on `in_progress`;
   - `render_board` labels Steward vs user dismissals;
   - `supersede_untouched` also feeds `brain_feed`.
3. **M** `crates/goose-server/src/routes/growth_actions.rs`:
   - `review()` (`:1739`): `drain_now` with a timeout, then generate, then a transactional swap only on success;
   - write the `growth_reviews` row;
   - `render_board` (`:1159`) adds a `superseded` list grouped by review;
   - `ActionIdentity` (`:151`) gains `createdAt`, `reviewId` and `dataWindow`;
   - `GrowthActionsData` gains `lastReview`;
   - `set_action_status` (`:2038`) allows `suggested → in_progress`.
4. **S** `ui/command-center/src/components/grow/`:
   - `GrowActions.tsx`: new label and confirmation copy, a "Previous reviews" collapsed section, a header line
     "data through …";
   - `ActionCard.tsx`: "From data …" line; Send posts `in_progress`, and so does an explicit "Start" button;
   - `growTypes.ts`;
   - `codingAgentDirective.ts`: evidence window and date line.

**Phase 2: diagnosis (deterministic)**

5. **M** new `crates/goose/src/growth/diagnosis.rs` (pure functions):
   - opportunity scoring;
   - funnel auto-detection from event names;
   - failure-rate pairing;
   - retention cohorts;
   - power floor per metric and scope;
   - materiality thresholds;
   - `render_diagnosis()` with stable `D-*` keys.
6. **M** new `crates/goose-server/src/growth_diagnosis.rs` (queries): trend and prior period, entry pages with
   bounce/conversion, source quality, funnels via `analytics_funnel::compute`, failure events, `user_id` cohorts,
   country. It reuses `app_views::analytics_summary` and `attribution::rollup_traffic_sources`. Retire `load_summary`
   and `render_summary` (`:1331`, `:476`).
7. **S–M** goal setting:
   - `growth_goal` in project metadata;
   - a route next to `first_party_step_options`;
   - a picker in `GrowAnalytics.tsx` / `FunnelPanel.tsx`.

**Phase 3: generation, citations, ranking**

8. **M** rewrite `SYSTEM` (`:587-642`): diagnosis-first output contract (§7.2), schema (§7.4), no SEO/AEO priming,
   `brief` artifact kind for owner decisions. Replace `parse_actions` and `split_targeted` with schema validation
   (Stage C).
9. **S** model choice: a `growth_analyst_model` config key (default: the user's main `GOOSE_MODEL`), called via the
   accounted completion path instead of `complete_fast` (`:1323`). Record tokens on the `growth_reviews` row.
10. **M** `crates/goose/src/growth/playbook.rs` + `playbook.json`, compiled from the researcher's playbook: loader,
    tag selection, ID validation; UI link rendering in `ActionCard.tsx`.
11. **S–M** server-side scoring (§7.3) and quick-wins batching; `rank_with_history` becomes the tie-break. Columns
    from step 1 extended with `effort`, `impact_json`, `confidence`, `score`, `playbook_refs_json`,
    `measurement_plan_json`, `evidence_json`.

**Phase 4: measurement**

12. **L** `crates/goose/src/growth/metrics.rs`: `ConversionRate{event}`, `FunnelStepRate{from,to}`, `RetentionD7`,
    plus `scope` in `load_window`. `power.rs` / `store::verified_between`: confound only when scopes overlap. Verify
    and pre-registration routes accept the new metric strings. UI verify form (`ActionVerify.tsx`) and Tracking
    rendering.

**Phase 5: instrumentation**

13. **S** `analytics_classify.rs` `device_class` plus the `device` column at both ingest paths (`collect`
    `first_party_analytics.rs:2177`, drain `analytics_drain.rs:787`).
14. **M** `analytics_snippet.js` v3: viewport bucket, engagement and scroll, web vitals, JS errors, opt-in rage/dead
    clicks, `identify`. Plus `verify_install` v3 check and the agent install prompt.
15. **L (owner decision)** GSC/Bing connector; **M–L (owner decision)** read-only Stripe.

**Not in scope.** A scheduled automatic reassessment (open question 7). If the owner wants one, it is a small loop in
the style of `growth_sweep.rs`, calling `run_review` weekly for active projects within a spend ceiling.

---

## 9. Tests to add

**Store** (`crates/goose/src/growth/store.rs` tests):
- `supersede_untouched_moves_only_plain_suggestions`: every other status and `started_at` rows are untouched;
- `superseding_never_touches_a_row_with_verified_at_or_a_baseline`;
- `a_superseded_action_can_be_re_proposed_with_a_fresh_created_at`;
- `board_excludes_superseded_rows_so_old_text_cannot_block_fresh_advice`;
- `steward_and_user_dismissals_are_distinguished`.

**Review** (`growth_actions.rs` tests and `crates/goose-server/tests/growth_actions_wiring.rs`):
- `a_failed_generation_keeps_the_existing_board_and_records_the_reason`;
- `review_supersedes_untouched_suggestions_end_to_end` (through the router);
- `in_progress_and_measuring_actions_survive_a_review`;
- `review_records_its_data_window_and_data_through`;
- `review_drains_relay_projects_before_reading` (stub `drain_now`);
- `the_prompt_shows_in_flight_work_not_superseded_suggestions`;
- `send_to_agent_marks_in_progress`.

**Generation:**
- `evidence_refs_must_resolve_to_the_diagnosis`;
- `unknown_playbook_ids_drop_the_recommendation_and_are_counted`;
- `score_is_computed_server_side_not_taken_from_the_model`;
- `minor_tweaks_are_batched_into_one_quick_wins_card`;
- `the_system_prompt_no_longer_primes_seo_or_aeo`.

**Diagnosis** (`crates/goose/src/growth/diagnosis.rs`):
- `entry_page_opportunity_ranks_lost_sessions`;
- `funnel_autodetect_orders_view_attempt_complete`;
- `failure_rate_pairs_failed_with_attempted_or_succeeded`;
- `retention_is_reported_unmeasurable_without_user_id`;
- `prior_period_uses_equal_whole_weeks`;
- `findings_below_materiality_are_omitted`.

**Measurement** (`metrics.rs` / `power.rs`):
- `conversion_rate_reads_sessions_reaching_the_event`;
- `scoped_bounce_reads_only_matching_entry_sessions`;
- `disjoint_scopes_do_not_confound`;
- `old_metric_strings_still_parse`.

**Snippet** (JS tests next to the v2 tests from `d08d2441a`):
- `vitals_sent_once_on_pagehide`;
- `js_errors_rate_limited_and_stripped`;
- `rage_clicks_only_when_autocapture_enabled`;
- `v3_guard_blocks_double_install`.

**UI** (`GrowActions.board.test.tsx`, `ActionCard` tests): the "Previous reviews" section renders superseded cards;
the confirmation copy shows the count; each card shows its data window; the directive includes the date.

**Existing tests to revisit**, because they pin the add-only behaviour:
- `a_regenerate_keeps_the_cached_evidence_of_an_action_it_did_not_re_emit` (still true for in-flight rows; untouched
  ones are now superseded);
- `the_active_list_keeps_in_flight_work_below_new_suggestions`;
- `the_system_prompt_forbids_restating_an_open_action`;
- `names_answer_engine_referrals_explicitly`;
- `calls_out_content_pages_so_they_can_be_expanded`;
- `caps_the_list_so_the_panel_stays_actionable`.

---

## 10. Risks

- **Model cost.**
  - Today: up to 2 fast-model calls per Review.
  - Proposed: one analyst-model call, roughly 10–14k tokens in (diagnosis tables plus ~15 playbook entries) and ~4k
    out. At the published rates in `published_prices.rs`, that is **≈ $0.06 per Review on `claude-sonnet-5`** ($2/$10
    per MTok, `CORRECTIONS`) and **≈ $0.16 on `claude-opus-5`** ($5/$25).
  - Diagnosis is SQL, so it costs nothing.
  - It runs only on a button press unless the owner opts into a schedule.
  - Tokens are recorded per review. The fast-path accounting note at `base.rs:922` means the new call must use the
    accounted path.
- **Privacy.**
  - Snippet v3 adds coarse fields only: device class, viewport bucket, vitals, sanitised error text.
  - No IP, no persistent device ID, and `visitor_hash` still rotates daily.
  - `identify` is site-hashed and opt-in. Rage/dead clicks are opt-in and never capture text content.
  - Connector tokens go to the keychain; sovereign mode blocks drain and connectors (already true for drain).
- **Outcome-loop integrity.**
  - Supersede is guarded by `status='suggested' AND started_at IS NULL AND verified_at IS NULL AND baseline_json IS
    NULL`, and never deletes anything.
  - The swap happens only after generation succeeds.
  - New metrics are additive strings; old rows parse unchanged.
  - Scoped confounding changes verdict semantics: it needs its own tests and a rationale string naming the scope.
- **Lost in-flight intent.** A card the owner copied but never Sent would be superseded. Mitigations: the Copy button
  also sets `started_at` (open question 2), and superseded cards stay one click away.
- **Re-proposal noise.** Releasing superseded text means the same advice can come back. That is intended when the data
  still supports it; the card should say "also suggested on Aug 21 (superseded)", linked by token overlap.
- **Relay load.** One `drain_now` per Review is a single on-demand pass, which is what the drain module already
  allows (`analytics_drain.rs:490-497`).
- **Low-traffic projects** (Kinrows 13 and World Litter Run 28 sessions/week). The diagnosis must say most findings are
  below materiality, and the power floor will flag targets as likely inconclusive. `readiness` stays.
- **Branch fragmentation.** Grow lives newest on `fix/browser-addressbar-20261028`; the checked-out branch lacks
  several Grow fixes. Land this work on a branch rebased onto wherever those fixes are integrated, or the Phase 1 diff
  will conflict.

---

## 11. Open questions for the owner

1. **User-dismissed advice:** block it permanently (today's behaviour), or let it return when the fresh diagnosis
   changes materially (e.g. after 90 days, or when the cited figure moves by more than X%)?
2. **Copying a card's prompt:** should that count as "started" and protect it from the wipe, or only Send / an
   explicit Start?
3. **Model and budget:** which model may Grow's analyst call use, and what is the per-Review ceiling? Today it is the
   fast model; the estimate is about $0.06–$0.16 per Review.
4. **Conversion goal:** will you declare one primary goal event per site? It is recommended: without one, "why is
   conversion X" stays unanswerable. Or should Grow propose candidates for you to confirm?
5. **Snippet v3 fields:** are device class, viewport bucket, web vitals, sanitised JS errors and engagement time OK on
   by default? Should rage/dead clicks and `identify` stay opt-in per site?
6. **Connectors:** connect Google Search Console / Bing Webmaster (search demand), and Stripe read-only (revenue)?
7. **Schedule:** should Grow reassess automatically (e.g. weekly per active project, within a ceiling), or only when
   you press the button? And should the research playbook be refreshed on a schedule, or by request?
8. **A/B testing:** the outcome-loop proposal lists A/B as a non-goal. Evntally runs about 3,700 sessions a week.
   Allow `ab_split` experiment designs above a traffic floor, with before/after remaining the default elsewhere?

---

## 12. Owner decisions (2026-11-09)

These answer section 11's open questions and change the plan where noted.

1. **Conversion goal: automated, not a picker.** In the owner's words: "Grow needs to make this automated. It needs to propose the right actions for each bucket and set up the tracking events that let it measure the result of its proposal. Once I run the Grow action, it needs to be tracked to ensure we know whether it helped or hindered."
   - **Goal:** Grow infers each site's primary goal event from its analytics and the codebase, and uses it. The owner can override; there is no blocking confirmation step.
   - **Buckets:** Review produces actions per bucket of the playbook's Part A tree (traffic, activation/conversion, retention, measurement), and says which bucket is the bottleneck.
   - **Self-measuring actions:**
     - Every action carries its own measurement plan: primary metric, guardrail, baseline, window.
     - Where the needed events aren't collected yet, the action's coding-agent prompt includes adding those tracking events, so the change and its measurement ship together.
     - An action may be measurement-only when that's the bottleneck.
   - **Outcome tracking:** an action is tracked from the moment it is sent or started, with the baseline frozen then. It ends with a helped / hindered / no-detectable-change verdict (phase 4, moved up in priority).
   - **Council:** Grow consults the Council (`crates/goose/src/council/`, the multi-provider debate with a chair and dissent). The analyst's candidate actions and their evidence go to a Council debate, and the chair returns the debated, agreed set, keeping dissent. Grow shows that set.
2. **Model and budget:** the strongest model (claude-opus-5-5 today), with a $1.00 cap per Review covering the analyst and the Council together. Review stops and says so rather than exceeding the cap.
3. **Snippet defaults:** device class, viewport bucket, Core Web Vitals, sanitised JS errors and engagement time are on by default. Rage/dead clicks and a site-sent `user_id` (`identify`, which retention needs) are opt-in per site.
4. **Schedule:** the Review button only. Each press pulls fresh data, re-diagnoses and supersedes untouched suggestions; nothing is deleted.
5. **Not yet decided; the report's recommendations stand until the owner says otherwise:**
   - Q1: dismissed advice stays blocked, but may return after 90 days if the cited figure moves materially.
   - Q2: only Send or an explicit Start counts as started; copying a prompt does not.
   - Q6: the GSC/Bing and Stripe connectors are later and opt-in.
   - Q8: `ab_split` designs are allowed above a traffic floor; before/after is the default.
