# Grow Evidence Playbook

**Date:** 2026-11-09. All sources were accessed on this date.
**Status:** Research. No code changes. This is the evidence base for the Grow tab's recommendation engine.
**Scope:** Diagnosing growth limits from a site's own analytics, plus a catalogue of evidence-graded "plays" for conversion, UX, performance, retention, measurement and (briefly) acquisition. Tuned for small sites: hundreds to low thousands of sessions a month.
**Method:** Seven research passes (this document plus six parallel agents) over primary sources. Every number carries a source key that resolves in Part E, with a date and a verification flag. Figures that could not be verified are listed in E.8 and must not be encoded as facts. The engine must say "no reliable figure" where this document does.

**How to encode it**
- **Part A** is a decision procedure over named signals (A.1). Gates and rules are YAML.
- **Part B** is a list of YAML play records with stable IDs (`AREA-NAME`). Fields: `trigger`, `threshold_basis`, `hypothesis`, `intervention`, `evidence[]`, `grade`, `expected_impact`, `effort`, `measure`, `not_when`.
- **Part C** is a scoring rubric (YAML) that separates cosmetic tweaks from high-leverage changes, plus phrasing templates.
- **Part D** is the instrumentation contract, mapped to the current Permagent snippet (v2).
- **Part E** is the source registry.

---

## Headline findings (strongest evidence first)

1. **Most ideas fail, and typical wins are tiny.**
   - Success rates in mature products are 8–33%: Microsoft ~33%, Bing ~15%, Booking/Google Ads/Netflix ~10%, Airbnb Search ~8%. Optimizely and Spotify platforms: ~12%.
   - The median lift across 1,001 A/B tests was +0.08%.
   - 90% of 6,700 e-commerce experiments moved revenue by less than ±1.2%.
   - Sources: `SRC-KOHAVI-BUSTERS-2022`, `SRC-OPTIMIZELY-127K-2023`, `SRC-GEORGIEV-1001-2022`, `SRC-QUBIT-2017`. Grade A/B.
2. **Small sites cannot A/B test typical effects.**
   - At a 2% baseline, detecting +20% needs ~21,000 sessions per arm.
   - At 1,000 sessions a month, a before/after can only see changes of about +100% or more.
   - Kohavi: you need "at least, thousands… preferably tens of thousands" of users.
   - Under-powered "wins" are mostly false: with a 10% prior and 20% power, more than half are false.
   - The valid toolkit at this scale: qualitative diagnosis, plus big-swing changes backed by strong external evidence, plus disciplined before/after measurement on high-base-rate micro-conversions. See MEAS-SMALL-SAMPLE-RULES and Part C.6.
3. **Cosmetic changes average zero.**
   - Colour 0.0%, buttons −0.2%, CTA wording −0.3% revenue per visitor.
   - A famous "+55% from rounded corners" result shrank about 100× and lost significance in a large replication.
   - What does move outcomes: removing blockers, changing the offer or value, and retaining existing users.
   - Sources: `SRC-QUBIT-2017`, `SRC-KOHAVI-CORNERS-2026`. Grade A/B.
4. **Retention of current users is the largest growth lever for repeat-use products.**
   - Duolingo: ~5× the DAU impact of the next lever. Its referral programme added only +3% new users.
   - Acquisition performance does not predict retention (2,600+ companies).
   - Sources: `SRC-DUOLINGO-LENNY-2023`, `SRC-AMPLITUDE-BENCH-2025`.
   - **Permagent's daily-rotating visitor hash makes retention invisible** unless sites send a `user_id`. This is the single most important instrumentation gap (MEAS-IDENTITY-FOR-RETENTION).
5. **Checkout blockers are stated by shoppers, not proven by tests.** Among US shoppers who abandoned (excluding "just browsing"):
   - 40% cite extra costs;
   - 20% slow delivery;
   - 19% distrust of the site with card details;
   - 18% forced account creation;
   - 17% a long or complicated checkout;
   - 17% errors or crashes.
   - The average checkout has 11.3 fields against Baymard's recommended 8.
   - These are survey figures (grade B). There is no public controlled lift figure for most fixes. Baymard's "+35%" is a modelled ceiling, not a measured lift (`SRC-BAYMARD-ABANDON-2026`).
6. **Speed matters causally, but the famous percentages aren't causal.**
   - Bing: −0.6% revenue per +100 ms. Google: −0.2% to −0.6% searches per +100–400 ms, growing over time. Vodafone A/B: −31% LCP gave +8% sales. Grade A/B.
   - Deloitte's "0.1 s = +8.4% conversions" came from lab data and a regression on natural fluctuations (grade C).
   - "53% abandon after 3 s" has no disclosed method (grade D).
   - LCP is usually lost to TTFB and late discovery, not image bytes.
7. **Over-messaging backfires.**
   - LinkedIn's send-everything arm had 45% more unsubscribes and spam reports. Randomly dropping about half the emails cost only 2.6% of page views.
   - Meta: cutting notifications first lost visits, then became a net gain over about a year.
   - Cart reminders sent within 30–60 minutes *reduced* purchases in two randomised field experiments; 1–3 days later they helped.
   - Sources: `SRC-LINKEDIN-EMAIL-2016`, `SRC-META-NOTIF-2022`, `SRC-LI-CART-RETARGETING-2021`.
8. **AI answers cut informational clicks.**
   - 8% vs 15% click-through on a traditional result when an AI summary appears (Pew).
   - Position-1 CTR down 35–58% with AI Overviews (Ahrefs).
   - Google says no special "AI optimisation" (llms.txt, special schema) is needed.
   - Meta-description and title tweaks are minor: Google rewrites about 62% of each.
   - Sources: `SRC-PEW-AIO-2025`, `SRC-AHREFS-AIO-CTR-2026`, `SRC-GOOGLE-AI-FEATURES`, `SRC-ZYPPY-TITLES-2022`, `SRC-AHREFS-META-2020`.

## Biggest surprises vs common practice

- **Fake urgency doesn't work even in the short term.** Countdown/scarcity scored 14.3% vs 14.8% control (p = 0.78) in a randomised test of 3,777 people. It does carry legal risk (UK DMCC fines, FTC). Real-stock urgency is different (`SRC-LUGURI-2021`).
- **Immediate cart-abandonment reminders backfire.** Wait 24–72 hours (`SRC-LI-CART-RETARGETING-2021`).
- **Accessibility has no controlled evidence of a conversion lift.**
  - The best randomised trial found no significant usability difference.
  - The case rests on reach (16% of people), law (EAA from 2025-06-28; 3,117 US federal suits in 2025) and ethics.
  - 95.9% of home pages still fail automated checks.
- **Famous form-field wins rest on tiny data.** Imagescape's "+120%" was 10 vs 26 submissions; Expedia's "$12M" is an anecdote about a *confusing* field. Field count matters less than field confusion.
- **Image compression is rarely the LCP fix.** For poor-LCP origins, median TTFB is 2,270 ms and resource-load delay 1,290 ms, vs 350 ms of download. Only 22.9% of WordPress origins have good mobile TTFB.
- **Next.js and React sites pass Core Web Vitals less often than WordPress or Wix** (35.7% vs 48.3% vs 80.9% on mobile). INP is the gap.
- **Hidden navigation hurts more on desktop than mobile.** On desktop, navigation use fell from 48% to 27% and tasks were at least 39% slower.
- **The "magic number" activation metrics are correlational.** Facebook's 7 friends and Twitter's 30 follows have no published experiment; Slack's 2,000 messages has no primary source.
- **Card-required trials yield the most paying customers per visitor** despite far fewer signups: about 10.5 vs 3.6 per 1,000 visitors in a 2026 survey.
- **GA4's bot filter let through every headless-browser session** in two competitor tests. Datacenter-IP filtering drops some VPN and iCloud Private Relay humans.
- **Safari 26 and 27 do not strip UTM parameters in regular browsing**, despite vendor alarms. Link Tracking Protection applies in Private Browsing, and even there campaign parameters pass.
- **Exit-intent surveys get the lowest response rate (3.8%)**, against 11.7–13.7% for event-triggered or centred prompts (vendor data).
- **Typical e-commerce conversion is lower than blogs claim**: the Shopify median is 1.3% and the UK average ~2%.

## Play index

**75 plays** (measurement 11, research 6, conversion 21, ux 9, performance 7, retention 14, acquisition 7).

| ID | Area | Grade | Effort | Play |
|---|---|---|---|---|
| `MEAS-COLLECTION-HEALTH` | measurement | B | S | Prove collection is complete and not double-counting |
| `MEAS-DEFINE-CONVERSION` | measurement | C | S | Define one primary conversion and 3–6 funnel steps |
| `MEAS-IDENTITY-FOR-RETENTION` | measurement | A | S | Send a stable user_id so retention can be measured at all |
| `MEAS-BOT-FILTER` | measurement | B | S | Tighten bot filtering before trusting traffic or bounce numbers |
| `MEAS-ATTRIBUTION-HYGIENE` | measurement | B | S | Make 'direct' and AI-assistant traffic legible |
| `MEAS-SMALL-SAMPLE-RULES` | measurement | A | S | Apply small-sample rules to every number the engine shows |
| `MEAS-BEFORE-AFTER-PROTOCOL` | measurement | B | S | Ship-and-measure protocol when A/B testing is underpowered |
| `MEAS-EXPERIMENT-CADENCE` | measurement | B | M | For sites that CAN A/B test, run bold multi-variant tests on the biggest leak |
| `MEAS-RUM-WEB-VITALS` | measurement | A | S | Collect field Core Web Vitals in the snippet |
| `MEAS-ERROR-AND-FRUSTRATION-CAPTURE` | measurement | C | S | Capture JS errors, form errors, rage clicks and dead clicks |
| `MEAS-CONSENT-AND-ADBLOCK-GAP` | measurement | B | S | Quantify how much traffic analytics cannot see |
| `QUAL-SESSION-REPLAY` | research | C | S | Watch replays of sessions that dropped at the top leak |
| `QUAL-USABILITY-5` | research | C | M | Run 5-user task tests on the primary journey, then iterate |
| `QUAL-EXIT-SURVEY` | research | C | S | Ask one question at the drop-off point |
| `QUAL-CUSTOMER-INTERVIEWS` | research | C | M | Interview recent converters and recent drop-outs/churners |
| `QUAL-PMF-SURVEY` | research | D | S | Run the Sean Ellis "very disappointed" survey on active users |
| `QUAL-FIRST-IMPRESSION-TEST` | research | C | S | Test whether the landing page communicates what/for whom/why within ~10 seconds |
| `CRO-VALUE-PROP` | conversion | C | S–M | Rewrite the first screen so it states what it is, who it's for and the outcome |
| `CRO-PRIMARY-CTA` | conversion | C | S | Make one primary action unmistakable (not a colour or wording tweak) |
| `CRO-SOCIAL-PROOF` | conversion | B | S–M | Put genuine proof (reviews, ratings, customer evidence) at the decision point |
| `CRO-CHECKOUT-TOTAL-COST` | conversion | B | S–M | Show the full price (shipping, tax, fees) before checkout |
| `CRO-CHECKOUT-GUEST` | conversion | B | S–M | Make guest checkout the most prominent option; offer an account after the purchase |
| `CRO-CHECKOUT-FIELDS` | conversion | B | S | Cut the form to the fields you truly need, and make the rest obviously optional |
| `CRO-FORM-VALIDATION` | conversion | C | S | Validate on blur, put errors next to the field, never clear the user's input |
| `CRO-FORM-MOBILE-INPUTS` | conversion | C | S | Make mobile forms type-less, with autocomplete attributes, input types and address lookup |
| `CRO-PASSWORD-AND-LOGIN` | conversion | C | S | Remove password composition rules; add show-password, magic links or passkeys, and painless reset |
| `CRO-CHECKOUT-TRUST` | conversion | C | S | Make the payment step look secure and legitimate |
| `CRO-CHECKOUT-PAYMENT-METHODS` | conversion | B | S | Offer the payment methods your traffic expects (wallets; local methods) |
| `CRO-ABANDONMENT-RECOVERY` | conversion | A- | S | Send cart/checkout reminders, but after a delay (24–72 h), not immediately |
| `CRO-SIGNUP-DEFER` | conversion | B- | M–L | Let users experience value before asking them to sign up |
| `CRO-PRICING-TRANSPARENT` | conversion | C | S–M | Make plans and prices legible; show prices unless sales-led by necessity |
| `CRO-TRIAL-MODEL` | conversion | C | L | Choose the trial/freemium model by paying customers per 1,000 visitors, not by signup rate |
| `CRO-CHARM-PRICING` | conversion | A-/B | S | Test 9-endings and left-digit thresholds on new price points |
| `CRO-NO-DARK-PATTERNS` | conversion | A- | S | Remove fake urgency, fake scarcity, hidden fees and obstruction (guard play) |
| `CRO-MOBILE-GAP` | conversion | B | M | Run a mobile-specific audit when mobile converts far below desktop |
| `CRO-SITE-SEARCH` | conversion | B/C | S–M | Fix zero-result and failed searches |
| `CRO-PRODUCT-PAGE-ESSENTIALS` | conversion | B | S | Answer the buying questions on the product page (cost, delivery date, returns, specs) |
| `CRO-OFFER-NOT-PAGE` | conversion | B | M (business decision) | When the leak is diffuse, test the offer (price, shipping, guarantee, bundle), not the page |
| `UX-FRUSTRATION-SIGNALS` | ux | C | S | Fix the elements where rage clicks or dead clicks cluster |
| `UX-JS-ERRORS-FUNNEL` | ux | C | S–M | Fix JavaScript errors that occur on funnel pages, especially browser-specific ones |
| `UX-BROKEN-LINKS` | ux | C | S | Redirect or fix 404s that real users and inbound links hit |
| `UX-HIDDEN-NAV-DESKTOP` | ux | B | S | Show primary navigation on desktop instead of hiding it in a hamburger |
| `UX-SCANNABLE-CONTENT` | ux | C | S | Make key pages scannable and plain-language |
| `UX-FIRST-SCREEN` | ux | B | S | Ensure the first screen carries value plus action, and avoid 'false floors' |
| `UX-CAROUSEL-AUTOPLAY` | ux | C | S | Replace auto-advancing hero carousels with one static message |
| `UX-ACCESSIBILITY-BASICS` | ux | B (prevalence/legal) / C (conversion) | S–M | Fix the six automated-detectable accessibility failures (contrast, alt, labels, empty links/buttons, lang) |
| `UX-TOUCH-TARGETS` | ux | C | S | Make tap targets large enough and well spaced on mobile |
| `PERF-LCP-TRIAGE` | performance | A (that speed matters) / B (fix method) | S–M | Fix slow LCP by its dominant subpart, not by compressing images |
| `PERF-LCP-IMAGE-PRIORITY` | performance | B | S | Stop lazy-loading the LCP image and give it fetchpriority=high |
| `PERF-INP-THIRD-PARTY` | performance | B | M | Cut main-thread work (third-party tags first) when interactions are slow |
| `PERF-CLS-RESERVE-SPACE` | performance | B- | S | Stop layout shifts by sizing media and reserving space for late content |
| `PERF-BFCACHE` | performance | B | S | Make pages eligible for the back/forward cache |
| `PERF-SPECULATION-RULES` | performance | B | S | Prefetch likely next pages with Speculation Rules (multi-page sites) |
| `PERF-PLATFORM-HOSTING` | performance | B | S–M | Fix server response time (hosting, page cache, CDN) on self-hosted CMS sites |
| `RET-DEFINE-ACTIVATION` | retention | C | M | Find the activation milestone that predicts retention, then manage to it |
| `RET-TIME-TO-VALUE` | retention | B-/C | M | Shorten the path from signup to first value |
| `RET-ONBOARDING-TOUR-SHORT` | retention | D | S | If you use product tours, make them short (≤5 steps) and user-triggered |
| `RET-ACTIVATION-NUDGE` | retention | C | S | Send a behaviour-triggered message to signups who haven't activated |
| `RET-MESSAGING-VOLUME-GUARD` | retention | B | S | Cap email and push volume and judge messaging by total active users, not message-attributed sessions |
| `RET-EMAIL-DELIVERABILITY-COMPLIANCE` | retention | A | S | Meet Gmail/Yahoo sender rules (authentication, one-click unsubscribe, complaint rate) |
| `RET-HABIT-STREAKS` | retention | B | M | For daily/weekly-use products, add forgiving habit mechanics (streaks, reminders at the user's usual time) |
| `RET-CURVE-NOT-FLATTENING` | retention | C | L | If cohort retention never flattens, stop scaling acquisition and find the retained segment |
| `RET-COHORT-BY-SOURCE` | retention | C | S | Compare retention and value by acquisition source and shift effort to sources that keep users |
| `RET-INVOLUNTARY-CHURN-DUNNING` | retention | C | S | Recover failed subscription payments (smart retries, card updater, dunning emails) |
| `RET-ANNUAL-PLAN-OFFER` | retention | C | S | Offer an annual plan (with a real discount) alongside monthly |
| `RET-CANCEL-FLOW` | retention | D | S | Offer pause/downgrade at cancellation — without obstruction |
| `RET-RIGHT-ENGAGEMENT-METRIC` | retention | C | S | Measure stickiness at the product's natural frequency, not DAU/MAU by default |
| `RET-GROWTH-ACCOUNTING` | retention | C | S | Decompose active users into new, retained, resurrected and churned each period |
| `ACQ-INDEXATION-FIX` | acquisition | A | S | Make sure the pages that should earn search traffic are indexable and linked |
| `ACQ-DEMAND-LED-CONTENT` | acquisition | B | M–L | Create or improve pages for queries with demonstrated demand and intent you can satisfy |
| `ACQ-AIO-EXPOSURE` | acquisition | B | M | Discount informational-query traffic and shift to queries where a click is still needed |
| `ACQ-AI-REFERRALS` | acquisition | B | S | Track AI-assistant referrals as a channel; earn citations through ordinary rankings and clear facts |
| `ACQ-META-TWEAKS-DEPRIORITISE` | acquisition | B | S | Anti-play: don't lead with title/meta-description/keyword tweaks |
| `ACQ-MESSAGE-MATCH` | acquisition | D | S | Match the landing page to the promise of the ad, post or link that brought the visitor |
| `ACQ-REFERRAL-LOOP` | acquisition | C | M–L | Build a product-native sharing/invite loop only once retention is solid |

---

## Part A — Diagnostic decision tree

### A.0 Principles the tree encodes

1. **Measure before you diagnose.** A recommendation built on bot-inflated sessions, double-counted SPA pageviews or a missing conversion event is worse than none. The measurement gate runs first and can block the other branches. (Kohavi, Tang & Xu 2020 — "Twyman's law": any figure that looks interesting or different is usually wrong `SRC-KOHAVI-BOOK-2020`.)
2. **Find the single binding constraint, then localise it.** Order: *measurement → retention → activation/conversion → traffic*, with one exception (A.3 rule R0). Retention comes before acquisition because acquired users who do not stay are a cost, not growth. (Duolingo found that the current-user retention rate had ~5× the simulated DAU impact of the next-best lever `SRC-DUOLINGO-LENNY-2023` (B); a flattening retention curve is the product–market-fit signal `SRC-BALFOUR-PMF-2013` (C); and acquisition performance does not predict retention `SRC-AMPLITUDE-BENCH-2025` (B, vendor).)
3. **Size in absolute numbers, not rates.** Rank by *lost conversions per month*, not by "worst rate". A 90% drop-off on a page that 20 people see loses less than a 30% drop-off on a page 2,000 see.
4. **Small-n honesty.** Most Permagent sites have between a few hundred and a few thousand sessions a month. Every rate shown carries a Wilson interval. Pages are ranked by the Wilson **lower bound** for "good" metrics and by the **upper bound** for "bad" metrics such as drop-off, never by the raw rate (`SRC-EVANMILLER-WILSON-2009`). Without this, the "worst pages" list mostly reflects noise and regression to the mean.
5. **Map every signal to a stage.** Stages are acquisition, activation, retention, referral and revenue, so the engine can say *which* stage limits growth (AARRR, McClure 2006/07 `SRC-MCCLURE-AARRR`; growth loops `SRC-REFORGE-LOOPS-2018`; grade C frameworks, used here as a taxonomy, not as evidence).
6. **The window is 28 days by default, not 30,** so that each weekday appears exactly four times. Compare like with like: the last 28 days against the previous 28, never a partial week against a full one.

### A.1 Signal vocabulary (what the engine computes)

Each signal has a stable name. Its source is either ✅ (available from today's Permagent snippet and relay) or ➕ (needs Part D instrumentation).

| Signal | Definition | Source |
|---|---|---|
| `human_sessions_28d` | Stitched sessions with `is_bot = 0` | ✅ |
| `bot_share` | Bot-flagged rows ÷ all rows | ✅ |
| `sessions_trend` | `human_sessions_28d` ÷ previous 28 d, with a 95% interval (Poisson) | ✅ |
| `bounce_rate[page]` | Single-pageview sessions with no event, per landing page | ✅ |
| `entry_share[page]` | Landing-page share of sessions | ✅ |
| `source_mix` | First-touch source/medium shares (`analytics_classify`) | ✅ |
| `direct_share` | Share of sessions with no referrer and no UTM | ✅ |
| `ai_referral_share` | Sessions whose first touch is an answer engine (`medium = aeo`) | ✅ |
| `conv_events_defined` | Whether ≥1 event is designated the primary conversion | ✅ (configuration) |
| `conv_rate` | Sessions with a primary conversion ÷ `human_sessions_28d` | ✅ once an event exists |
| `funnel[i].entrants`, `.step_conv`, `.abs_loss` | Per-step counts; `abs_loss = entrants × (1 − step_conv)` | ✅ once events exist |
| `identified_users` | Distinct `user_id` on events (identity, not devices) | ✅ if the site sends `user_id` |
| `activation_rate` | Signups reaching the activation event within N days ÷ signups | ➕ (`activation_reached`) |
| `retention[cohort][k]` | Share of a signup cohort that does the core action in period k | ➕ (`user_id` on core-action events) |
| `device_mix`, `conv_rate[device]` | Device class from the server-side User-Agent parse | ➕ |
| `cwv_p75[metric][device]` | LCP, INP and CLS at p75 from field RUM | ➕ (`web_vital`) |
| `js_error_session_share` | Sessions with ≥1 uncaught JS error | ➕ (`js_error`) |
| `rage_click_session_share`, `dead_click[selector]` | Frustration signals | ➕ |
| `form_error_rate[form]` | Form submits with a validation error ÷ attempts | ➕ |
| `search_zero_result_rate` | Site searches returning 0 results ÷ searches | ➕ |
| `not_found_rate` | Sessions hitting a 404 ÷ sessions | ➕ (`page_not_found`) |
| `failed_payment_share` | Failed renewals ÷ renewals due | ➕ (from billing, server-side) |

Device class can be derived server-side from the User-Agent at collect time and stored as a coarse enum (mobile/tablet/desktop) next to `is_bot`, without storing the UA itself. This preserves the snippet's privacy property.

### A.2 Data-sufficiency and measurement gate (runs first)

```yaml
gate:
  - id: G1_collection_alive
    test: "events received in last 72h AND snippet version verified (analytics_verify)"
    on_fail: {branch: MEASUREMENT, plays: [MEAS-COLLECTION-HEALTH], blocking: true}
  - id: G2_bots
    test: "bot_share <= 0.30 AND no single day > 3x the 28d median of human sessions without a matching referrer/campaign"
    on_fail: {branch: MEASUREMENT, plays: [MEAS-BOT-FILTER], blocking: true}
    evidence: "Automated traffic was 51% of web requests in 2024 and 53% in 2025 (Imperva/Thales, vendor). Most AI crawlers do not execute JS, so a JS snippet sees far less, but there is no reliable figure for the post-JS bot share. Treat the 0.30 threshold as an engine heuristic (grade D); compare against the site's own baseline."
  - id: G3_conversion_defined
    test: "conv_events_defined == true"
    on_fail: {branch: MEASUREMENT, plays: [MEAS-DEFINE-CONVERSION], blocking: true_for_conversion_branch}
    note: "Without a conversion event the engine can only diagnose engagement and traffic. Say so explicitly instead of inventing conversion advice."
  - id: G4_volume
    test: "human_sessions_28d >= 200"
    on_fail:
      branch: TRAFFIC_AND_QUAL
      plays: [QUAL-SESSION-REPLAY, QUAL-USABILITY-5, QUAL-EXIT-SURVEY, ACQ-*]
      note: "Below ~200 sessions/28d, any conversion-type rate of 5% or less has a Wilson 95% interval wider than about ±60% relative (10 conversions in 200 sessions gives 2.7%–9.0%; 4 in 200 gives 0.8%–5.0%). Diagnose qualitatively and treat traffic as the binding constraint."
  - id: G5_identity
    test: "identified_users > 0 (site sends user_id)"
    on_fail: {flag: RETENTION_BLIND, plays: [MEAS-IDENTITY-FOR-RETENTION]}
    note: "visitor_hash rotates daily (sha256(salt, UA, Accept-Language, UTC date)), so anonymous analytics CANNOT measure cross-day returning visitors or cohort retention. Cookieless tools (Plausible, Fathom) share this limit by design. Do not infer retention from anonymous data."
  - id: G6_direct_inflation
    test: "direct_share <= 0.40"
    on_fail: {flag: ATTRIBUTION_DEGRADED, plays: [MEAS-ATTRIBUTION-HYGIENE]}
    note: "Heuristic. In Groupon's 2014 de-indexing test, up to ~60% of 'direct' visits to long URLs were actually organic search. That was the IE era, so use it for direction only. A high direct share means unknown attribution, not loyalty. Deep-URL direct traffic is the strongest tell."
  - id: G7_double_count
    test: "pageviews per session has not jumped to about 2x its previous level without a deploy marker, AND no path records more than one pageview per session at the same timestamp (the SPA pushState/replaceState double-fire signature)"
    on_fail: {branch: MEASUREMENT, plays: [MEAS-COLLECTION-HEALTH]}
```

### A.3 Bottleneck classification

Compute the following, then apply the rules in order. The **first** matching rule names the primary bottleneck. Every later rule that also matches is reported as secondary.

```yaml
inputs:
  traffic_ok: "human_sessions_28d >= 1000"     # heuristic: enough to estimate a 20-50% step rate to ±~5pp
  conv_rate_vs_band: "conv_rate compared with the category band in A.4 (below | within | above)"
  top_leak: "argmax_i funnel[i].abs_loss (Wilson upper bound on drop-off × entrants)"
  leak_concentration: "top_leak.abs_loss / sum(abs_loss)"
  retention_flattening: "for the last ≥3 cohorts at the product's natural period: is the period-over-period drop across the last 3 periods within the binomial 95% CI of zero by period ~3? Rebase to period 3 when early periods are noisy (Balfour 2013; a16z 2025). Requires ≥200–400 users per cohort; pool weekly cohorts into monthly ones otherwise."
  segment_gap: "max over device/source/landing/new-vs-returning of (rate_best_segment − rate_segment) × segment_entrants, kept only if the two Wilson intervals do not overlap"

rules:
  - id: R0_measurement
    when: "any blocking gate failed"
    bottleneck: MEASUREMENT
  - id: R1_too_small_to_learn
    when: "human_sessions_28d < 200 OR conversions_28d < 10"
    bottleneck: TRAFFIC
    why: "Nothing quantitative is learnable at this volume. Pair acquisition plays with qualitative research (5-user tests, session replays, interviews). Quantitative CRO advice is labelled 'unverifiable at your traffic'."
  - id: R2_retention
    when: "identity available AND retention_flattening == false after 3+ cohorts (or below the A.4 retention band for the category)"
    bottleneck: RETENTION
    why: "Users who leave make acquisition spend a cost, not growth. Check product–market fit (QUAL-PMF-SURVEY) before optimising the funnel."
  - id: R3_activation
    when: "signups exist AND activation_rate below the A.4 band (or top_leak lies between signup and first value)"
    bottleneck: ACTIVATION
  - id: R4_conversion_concentrated
    when: "leak_concentration >= 0.5 AND top_leak step_conv is below internal best-segment rate (non-overlapping CIs) or below the A.4 band"
    bottleneck: CONVERSION
    localise: "A.5 for that step"
  - id: R5_conversion_diffuse
    when: "conv_rate below band AND no step has leak_concentration >= 0.5"
    bottleneck: CONVERSION
    note: "A diffuse leak usually points to offer, positioning or audience problems, not page friction. Use QUAL-CUSTOMER-INTERVIEWS, CRO-VALUE-PROP, CRO-OFFER-NOT-PAGE, ACQ-MESSAGE-MATCH and RET-COHORT-BY-SOURCE, not micro-UX."
  - id: R6_traffic
    when: "conv_rate within or above band AND (human_sessions_28d < traffic target OR sessions_trend upper CI < 1.0)"
    bottleneck: TRAFFIC
  - id: R7_healthy
    when: "none of the above"
    action: "Recommend MEAS-EXPERIMENT-CADENCE: big-swing tests on the largest leak, plus content/acquisition loops."
```

### A.4 Reference bands (benchmarks to compare against)

The engine should treat these as *wide* priors. A site 2× away from a band is notable; one 20% away is noise at small-site sample sizes. Grades are in brackets; sources resolve in Part E. Compare a site only with the band whose definition matches its own metric.

| Signal | Reference | Source (grade) | Caveat |
|---|---|---|---|
| E-commerce purchase conversion per session | Median **1.3%**; top 20% >2.7%; top 10% >3.6% (438 Shopify stores, Aug–Oct 2026). UK average 1.97% (Sep 2026), with categories ranging 0.44–5.76%. | `SRC-LITTLEDATA-2026` (B), `SRC-IRP-2026` (B) | The "2.5–3%" figures in blogs come from enterprise or self-selected samples. |
| Desktop vs mobile conversion | Desktop 3.4% vs mobile ~2.0% (ratio ~0.6); mobile ≈70% of visits | `SRC-CONTENTSQUARE-2026` (B, vendor) | Large brands. Flag a ratio below 0.5. |
| New vs returning conversion | 1.7% vs 2.9% | `SRC-CONTENTSQUARE-2026` (B, vendor) | Only identified users give a true "returning" figure (D.4). |
| Landing-page conversion (lead-gen) | Median 6.6% overall; SaaS 3.8% | `SRC-UNBOUNCE-2024` (B−/D, vendor) | Excludes pages with zero conversions or <50 visitors, so it overstates small sites. Never compare with purchase rates. |
| SaaS visitor → signup | Card-required trial ~2.5–3.5%; no-card trial ~4.5–8.5%; freemium ~9–13% | `SRC-CHARTMOGUL-CONVERSION-2026` (C), `SRC-FIRSTPAGESAGE-TRIAL-2025` (C/D) | Self-reported / agency data. |
| Signup → paid | No-card trial 8–12% good, 15–25% great; card-required ~30% median (up to ~50%); freemium 3–5% good | `SRC-LENNY-FREE2PAID-2023` (C), `SRC-CHARTMOGUL-CONVERSION-2026` (C), `SRC-FIRSTPAGESAGE-TRIAL-2025` (C/D) | Judge the model on paying customers per 1,000 visitors (CRO-TRIAL-MODEL). |
| Activation rate | Median 25% (all products), 30% (SaaS); ≥60th percentile good, ≥80th great | `SRC-LENNY-ACTIVATION-RATE-2022` (C) | Self-reported; definitions vary. |
| 6-month retention (good / great) | Consumer social 25/45%; consumer transactional 30/50%; consumer SaaS 40/70% (paying); SMB SaaS 60/80%; enterprise 70–75/90% | `SRC-LENNY-RETENTION-2020` (C) | Denominators differ by row; aspirational (expert panel). |
| Early retention, all products | Day-7 return ≥7% = top quartile; enterprise D7 median 2.1%; half of products lose >98% of new users by week 2 | `SRC-AMPLITUDE-BENCH-2025` (B, vendor) | "Return on day N" definition. Don't mix with rolling retention, or with Amplitude's 2024 month-1 figures of 11–15% (`SRC-AMPLITUDE-2024`), which use a different definition. |
| Mobile app D30 (iOS / Android) | News 15.3/9.9; finance 6.6/3.1; shopping 4.6/4.0; gaming 3.6/1.7; social 3.0/1.6 | `SRC-BRAZE-RETENTION-2026` (D, vendor; AppsFlyer data) | Classic vs rolling definitions differ by 2–5×. |
| Stickiness | DAU/MAU >20% good, ≥50% world-class (daily products only) | `SRC-CHEN-DAUMAU-2018` (C) | Use the natural frequency (RET-RIGHT-ENGAGEMENT-METRIC). |
| Subscription churn | Total ~3.6% (monthly-looking), of which involuntary ~1.25 points (≈35%) | `SRC-RECURLY-CHURN-2026` (C/D, vendor) | The source's labels are inconsistent. |
| Cart abandonment | 70.22% (average of 50 studies) | `SRC-BAYMARD-ABANDON-2026` (B) | Includes "just browsing" (42% of abandoners). |
| Core Web Vitals pass (origins) | 55.9% of all CrUX origins good (Sep 2026); mobile 48% / desktop 56% (July 2025) | `SRC-CRUX-RELEASE-NOTES`, `SRC-ALMANAC-PERF-2025` (B) | Drifts 1–2 points a month for browser reasons. |
| Sessions with frustration | 35.2% | `SRC-CONTENTSQUARE-2026` (B, vendor) | Vendor-specific definitions; large sites. |
| Automated share of raw requests | 51–53% | `SRC-IMPERVA-BOTS-2025`, `SRC-THALES-BOTS-2026` (B, vendor) | Post-JS-filter share: no reliable figure. |
| AI-assistant referrals | 0.17%–1.08% of sessions | `SRC-AHREFS-AITRAFFIC-2025`, `SRC-CONDUCTOR-2026` (B, vendor) | A floor (some arrive as direct). |
| On-site survey response | Median 7.3% (IQR 2.6–17.5%) | `SRC-SURVICATE-2026` (B/D, vendor) | Event-triggered and centred placements get more responses. |
| Email | Click ~2.6%, unsubscribe ~0.22% per campaign; spam complaints <0.1% (never ≥0.3%) | `SRC-MAILCHIMP-BENCH` (D), `SRC-GMAIL-SENDERS` (A) | Open rates are unreliable since Apple MPP (2021). |
| Push opt-in | iOS ~49%; Android ~53–60% | `SRC-AIRSHIP-2025` (D/B−, vendor) | |


### A.5 Localisation: once the branch is known, where exactly?

For the bottleneck step, compute the step rate split by each dimension. Report a segment gap only when **all three** conditions hold:
(a) the segment has ≥20% of the step's entrants and ≥30 entrants;
(b) the Wilson 95% intervals of the segment and the comparison group do not overlap (a conservative but simple test);
(c) the gap × entrants is the largest absolute loss among candidate segments.

| Dimension | Typical finding | Plays it routes to |
|---|---|---|
| Device (mobile vs desktop) | Mobile converts well below desktop; mobile majority of traffic | CRO-MOBILE-GAP, PERF-*, UX-TOUCH-TARGETS, CRO-FORM-MOBILE-INPUTS |
| Source / medium | One source bounces or fails to convert | ACQ-MESSAGE-MATCH, RET-COHORT-BY-SOURCE |
| Landing page | One high-entry page has outsized bounce | CRO-VALUE-PROP, CRO-PRIMARY-CTA, UX-FIRST-SCREEN, UX-SCANNABLE-CONTENT, PERF-LCP-TRIAGE |
| New vs returning (identified) | Returning users convert and new users do not → first-visit comprehension; new users fine and returning users churn → retention | CRO-VALUE-PROP / RET-* |
| Browser | One browser converts at ~0 → broken feature | UX-JS-ERRORS-FUNNEL |
| Country/language | Converts poorly in a market → pricing, currency, language or payment-method gap | CRO-CHECKOUT-PAYMENT-METHODS, CRO-PRICING-TRANSPARENT |

**Simpson's-paradox check (mandatory).** When the site-wide rate changes between periods, decompose the change into **mix** (segment shares shifted, e.g. more mobile traffic) and **rate** (within-segment rates changed) before attributing it to any site change. A falling site-wide conversion rate with flat within-device rates is a traffic-mix story, not a UX regression (`SRC-KOHAVI-BOOK-2020`).

### A.6 Opportunity sizing and ranking (replaces ICE/RICE gut scores)

```yaml
opportunity:
  lost_per_month: "entrants_step × (target_rate − current_rate) × downstream_conv × value_per_conversion"
  target_rate: "min(best internal segment's Wilson lower bound, A.4 band upper-middle). Never a single top-performer anecdote."
  value_per_conversion: "from order value, plan price × expected lifetime, or 1 when unknown (rank by conversions)"
  prior_success:
    note: "Even at Microsoft, Bing, Booking and Google, only ~10–33% of tested ideas improve the target metric (Part B, MEAS-EXPERIMENT-CADENCE). The engine must NOT present expected impact as certain."
    fix_broken: "bugs, JS errors, dead CTAs, 404s on key paths, unusable mobile layouts — highest prior; the counterfactual is 'broken'"
    grade_A_B_play: "moderate prior"
    grade_C_D_play: "low prior; frame as 'test this', not 'do this'"
  measurability: "flag when the expected effect is below the site's minimum detectable effect (MDE table, MEAS-SMALL-SAMPLE-RULES). If it is, the recommendation must say 'you will not be able to see this in your numbers; verify with qualitative checks'."
  score: "lost_per_month × prior_success ÷ effort_weeks — present as a ranking, not a forecast"
criticisms_of_ICE_RICE: "see Part C (C.4)"
```

---

## Part B — Play catalogue

**Field conventions**

- **`trigger`**: an expression over the A.1 signals. `threshold_basis` says whether the cut-off is `sourced` (a cited figure), `derived` (computed from statistics), or `heuristic` (an engine default with no published cut-off, to be tuned).
- **`grade`**: the play's overall evidence grade, which is the best grade that applies to the *intervention itself*, not to the problem's existence.
  - A = replicated controlled experiments or a meta-analysis of them.
  - B = large observational or benchmark data, or a single well-run company experiment.
  - C = expert guidance, small studies, or before/after case studies.
  - D = anecdote or vendor marketing.
  - Vendor sources are marked `[vendor]`.
- **`expected_impact`**: states only what the evidence supports. When it says "no reliable figure", the engine must not show a number.
- **`effort`**:
  - S = under 1 day of build or content work.
  - M = 1–5 days.
  - L = more than 1 week, or needs product or pricing decisions.
- **`measure.method`** is one of:
  - `ab` = A/B test, only when the MDE gate passes.
  - `ba` = before/after on matched 28-day windows with a change marker, read with Wilson intervals, labelled "observational".
  - `qual` = qualitative confirmation (replays, tests, interviews).
  - `ops` = an operational metric (error rate, spam rate).
- **Default guardrails for every play** (`SRC-MS-EXP-PATTERNS-2021`), unless the play overrides them:
  - human sessions (traffic-mix check);
  - `js_error_session_share`;
  - LCP p75;
  - the downstream conversion one step past the metric being changed (Kohavi rule #5: "shifting clicks is easy").

### B.1 Measurement plays (run first; they gate everything else)

```yaml
- id: MEAS-COLLECTION-HEALTH
  area: measurement
  title: Prove collection is complete and not double-counting
  trigger: "G1 or G7 fails; OR pageviews/session jumps >50% week-on-week with no deploy marker; OR analytics conversions differ >10% from the site's own DB counts"
  threshold_basis: heuristic
  hypothesis: "Reported metrics are artefacts of instrumentation, not behaviour."
  intervention:
    - "Run analytics_verify; confirm snippet v2+ is served once per page (window.permagent.v)."
    - "Reconcile 7 days of conversions with the site's DB (orders/signups). Investigate any gap above ~10%."
    - "Check SPA history hooks: a pushState/replaceState double-fire inflates pageviews ~2x (documented in the snippet)."
  evidence:
    - {claim: "Twyman's law: any figure that looks interesting or different is usually wrong. At Bing, large apparent gains were artefacts of improved click tracking, and click loss for some browsers fell >60% after an instrumentation fix.", src: SRC-KOHAVI-RULES-2014, date: "2014", grade: B}
    - {claim: "SRM (a broken split) occurs in ~6% of Microsoft experiments and ~10% of LinkedIn triggered analyses; it 'in most cases completely invalidates' results. This shows how often pipelines silently break.", src: SRC-FABIJAN-SRM-2019, date: "2019", grade: B}
  grade: B
  expected_impact: "Enabling. Prevents acting on false signals. No direct lift."
  effort: S
  measure: {primary: "analytics-vs-DB conversion gap", guardrail: none, method: ops, min_duration: "7 days of reconciliation"}
  not_when: ["Site has no backend DB to reconcile against: use server logs instead."]

- id: MEAS-DEFINE-CONVERSION
  area: measurement
  title: Define one primary conversion and 3–6 funnel steps
  trigger: "conv_events_defined == false OR primary conversion has 0 events in 28d while human_sessions_28d >= 200"
  threshold_basis: definitional
  hypothesis: "Without an agreed outcome metric, every recommendation optimises a proxy (clicks, time on site)."
  intervention:
    - "Pick the primary conversion per business model (order_completed / signup_completed / lead_submitted / subscription_started). Emit it server-side."
    - "Add 3–6 step events between landing and conversion (Part D.3). Include cta_clicked as a high-base-rate micro-conversion."
    - "Avoid time-on-site or clicks-on-a-module as goals: they fail the OEC litmus test."
  evidence:
    - {claim: "OEC must be measurable short-term and believed to causally drive long-term goals. Litmus test: 'is it possible to do something simple and wrong that will improve the OEC but not meet the real business goal?' Clicks on revenue links and time-on-site are bad OECs.", src: SRC-CROOK-PITFALLS-2009, date: "2009", grade: B}
    - {claim: "Minimal core events with rich properties; one event plus a property beats many near-duplicate events.", src: SRC-SEGMENT-TRACKING, date: "undated", grade: C}
    - {claim: "Track growth events (signup) explicitly; autocapture alone misses them; backend tracking is more reliable for counts.", src: SRC-POSTHOG-BESTPRACTICES, date: "undated", grade: C}
  grade: C
  expected_impact: "Enabling. Unblocks all CRO-*, RET-* diagnoses."
  effort: S
  measure: {primary: "events present for every funnel step within 72h", method: ops}
  not_when: ["Pure content site with no conversion goal: define newsletter_subscribed or content_engaged instead and say so."]

- id: MEAS-IDENTITY-FOR-RETENTION
  area: measurement
  title: Send a stable user_id so retention can be measured at all
  trigger: "identified_users == 0 AND (signup events exist OR business model is SaaS/app/subscription/repeat-commerce)"
  threshold_basis: definitional
  hypothesis: "Retention is the most important growth lever for repeat-use products, but it is invisible under a daily-rotating visitor hash."
  intervention:
    - "Emit user_id (opaque internal id, never an email) server-side on signup_completed, login and core_action."
    - "Link the signup session's session_id to the user_id so first-touch source flows into cohorts."
    - "Hide 'returning visitor' metrics derived from anonymous traffic. Do not show zeros."
  evidence:
    - {claim: "Plausible: visitor id = hash(daily_salt+domain+ip+UA), salt rotated and deleted every 24h, 'prevents tracking users across days'. Fathom: daily salt rotates at midnight UTC. Permagent uses the same design (sha256(salt, UA, Accept-Language, UTC date)).", src: [SRC-PLAUSIBLE-DATA-POLICY, SRC-FATHOM-SALTS, SRC-PERMAGENT-CODE], date: "2026", grade: A}
    - {claim: "Safari ITP deletes script-writable storage (cookies, localStorage) after 7 days of browser use without interaction; 24h when landing via link decoration from a classified tracker. JS-set visitor ids therefore under-count returning users in other tools too.", src: [SRC-WEBKIT-ITP, SRC-WEBKIT-ITP22-2019], date: "2019–2026", grade: A}
    - {claim: "Duolingo: current-user retention rate (CURR) had ~5x the simulated DAU impact of the next-best metric.", src: SRC-DUOLINGO-LENNY-2023, date: "2023-02-28", grade: B}
    - {claim: "Simple Analytics stores nothing; 'visitors' are unique pageviews, returning visitors are not recognised.", src: SRC-SIMPLEANALYTICS-UNIQUE, date: "undated", grade: A}
    - {claim: "Cookies set via a CNAME-cloaked third-party subresource are capped at 7 days in Safari; an HttpOnly cookie set by the site's own origin server avoids the JS-storage cap.", src: SRC-WEBKIT-CNAME-2020, date: "2020-11-12", grade: A}
  grade: A
  expected_impact: "Enabling. Without it, RET-* plays cannot be diagnosed or measured."
  effort: S
  measure: {primary: "identified_users > 0; share of signups with user_id = 100%", method: ops}
  not_when: ["One-off transactional sites with no accounts and no repeat purchase. Use order-level repeat-purchase from the DB instead."]

- id: MEAS-BOT-FILTER
  area: measurement
  title: Tighten bot filtering before trusting traffic or bounce numbers
  trigger: "bot_share > 0.30 OR any day > 3x the 28d median human sessions with no matching campaign/referrer OR a landing page with >=50 sessions shows ~100% bounce and ~0s duration"
  threshold_basis: heuristic
  hypothesis: "Unfiltered automation inflates sessions and bounce rate and deflates conversion rate."
  intervention:
    - "Layered rules, any one of which flags a bot: navigator.webdriver (already sent as b=1); a UA list including HeadlessChrome, Puppeteer, Playwright, GPTBot, ClaudeBot, OAI-SearchBot, ChatGPT-User, Perplexity-User; an empty UA; a datacenter IP (flag, don't delete, because some VPN/iCloud Private Relay users fall in these ranges)."
    - "Burst heuristic: single-hit, zero-interaction sessions concentrated in time or on one path."
    - "Report bot share as its own metric. Never silently drop rows."
  evidence:
    - {claim: "Automated traffic was 53% of observed web traffic in 2025 (40% bad bots), up from 51% (37% bad) in 2024.", src: [SRC-THALES-BOTS-2026, SRC-IMPERVA-BOTS-2025], date: "2025-04 / 2026-04", grade: "B [vendor]"}
    - {claim: "Cloudflare 2025: humans 47% vs non-AI bots 44% of HTML requests (Dec 2025); AI bots averaged 4.2%.", src: SRC-CLOUDFLARE-YIR-2025, date: "2025-12-15", grade: "B [vendor]"}
    - {claim: "GA4's known-bot exclusion (IAB list) cannot be inspected; in two competitor tests it counted all 1,000 headless-Puppeteer sessions (0% blocked) and 95 sessions respectively.", src: [SRC-GA4-BOTS, SRC-CLICKPORT-2026, SRC-PLAUSIBLE-BOTTEST-2025], date: "2025–2026", grade: "A (GA4 docs) / D (tests, vendor)"}
    - {claim: "Plausible: bot signature is near-100% bounce and 0-second duration; datacenter-IP filtering deliberately drops some VPN/Private Relay humans.", src: SRC-PLAUSIBLE-BOTDOCS, date: "2026-11-06", grade: "C [vendor]"}
    - {claim: "Most AI bots don't execute JavaScript, so a JS snippet never sees them. No reliable figure exists for the share of bots that execute JS.", src: SRC-POSTHOG-BOTS, date: "undated", grade: "C [vendor]"}
    - {claim: "Fathom: bot UA list (incl. AI scrapers), empty UA = non-human, datacenter ranges = non-human but VPN exits and legitimate proxies exempted; any one signal suffices.", src: SRC-FATHOM-BOTS, date: "undated", grade: "C [vendor]"}
  grade: B
  expected_impact: "Corrects denominators. A site whose sessions are 20% bot will see conversion rate rise ~25% on paper, with no behaviour change."
  effort: S
  measure: {primary: "bot_share stable; bounce on suspect pages normalises", method: ops}
  not_when: ["Never auto-delete datacenter-IP traffic for B2B sites whose customers browse via corporate VPNs. Flag it instead."]

- id: MEAS-ATTRIBUTION-HYGIENE
  area: measurement
  title: Make 'direct' and AI-assistant traffic legible
  trigger: "direct_share > 0.40 OR direct sessions landing on deep URLs (not home) > 25% of direct OR ai_referral_share drops to ~0 while deep-URL direct jumps"
  threshold_basis: heuristic
  hypothesis: "Much 'direct' traffic is misattributed organic, AI, email, in-app or dark-social traffic. Channel decisions made on it are wrong."
  intervention:
    - "UTM-tag every owned link (email, social bios, partner links). Treat utm as a contract (source/medium/campaign)."
    - "Classify AI assistants by referrer host (chatgpt.com, chat.openai.com, perplexity.ai, claude.ai, gemini.google.com, copilot.microsoft.com, plus DeepSeek and Grok) and utm_source=chatgpt.com. Treat the result as a floor."
    - "Attribute by referring domain only. Cross-site referrers carry the origin, not the path."
    - "Alert when deep-URL direct rises at the same time as AI referrals fall (the Oct-2026 ChatGPT UTM-loss pattern)."
  evidence:
    - {claim: "Groupon de-indexed itself for ~6h (2014): up to ~60% of 'direct' traffic to long URLs was actually organic search. This is from the IE era; use as direction, not magnitude.", src: SRC-GROUPON-2014, date: "2014-07", grade: C}
    - {claim: "Chrome 85+, Firefox 87+ default Referrer-Policy strict-origin-when-cross-origin; Safari trims third-party referrers to origin.", src: [SRC-CHROME-REFERRER-2020, SRC-FIREFOX-REFERRER-2021, SRC-WEBKIT-ITP], date: "2020–2021", grade: A}
    - {claim: "Gemini, Perplexity and Claude pass a referrer but no UTMs; some ChatGPT clicks arrive with no referrer; in-app browsers show as Direct.", src: SRC-SEER-AI-REFERRALS, date: "2026-06-22", grade: C}
    - {claim: "Oct 2026: after a ChatGPT release, links lost utm_source and opened noreferrer; ~31k/day ChatGPT visits shifted to Direct across ~500 pages until fixed.", src: SRC-SER-CHATGPT-UTM-2026, date: "2026-10-15", grade: C}
    - {claim: "GA4 'AI Assistant' channel excludes AI Overviews/AI Mode, which stay in Organic Search.", src: SRC-GA4-CHANNELS, date: "undated", grade: A}
    - {claim: "UTMs survive: Safari Link Tracking Protection runs in Private Browsing only and lets campaign parameters pass; Safari 26/27 release notes add no regular-mode parameter stripping; Firefox strips query parameters only in Strict mode.", src: [SRC-WEBKIT-PB2-2024, SRC-WEBKIT-SAFARI26, SRC-WEBKIT-SAFARI27, SRC-FIREFOX-ETP-MATRIX], date: "2024–2026", grade: A}
    - {claim: "ChatGPT has tagged citation links with utm_source=chatgpt.com since at least June 2025.", src: SRC-SER-CHATGPT-UTM-2025, date: "2025-06-16", grade: C}
    - {claim: "GA4 offers only data-driven and last-click attribution since 2023 (rules-based models removed); a new campaign does not start a new GA4 session — numbers won't match first-touch session attribution.", src: [SRC-GOOGLE-ATTRIBUTION-2023, SRC-GA4-CAMPAIGN-SESSION], date: "2023 / undated", grade: A}
    - {claim: "Chrome keeps third-party cookies (Apr 2025) and retired most Privacy Sandbox APIs (Oct 2025); Firefox Total Cookie Protection is default — irrelevant to first-party same-origin collection, relevant to any third-party tags.", src: [SRC-CHROME-PS-2025, SRC-FIREFOX-TCP-2022], date: "2022–2025", grade: A}
  grade: B
  expected_impact: "Enabling; changes channel allocation decisions, not conversion directly."
  effort: S
  measure: {primary: "direct_share; share of sessions with known source", method: ops}
  not_when: ["Direct traffic mostly lands on the homepage and the brand is known: that is plausibly genuine type-in or bookmark traffic."]

- id: MEAS-SMALL-SAMPLE-RULES
  area: measurement
  title: Apply small-sample rules to every number the engine shows
  trigger: "always (applies to every rate and comparison)"
  threshold_basis: derived
  hypothesis: "Most period-over-period changes on small sites are noise. Acting on them wastes effort and erodes trust."
  intervention:
    - "Show Wilson 95% intervals on every rate. Rank 'good' metrics by lower bound and 'bad' metrics by upper bound."
    - "Compare 28-day windows (whole weeks). Never call a change 'significant' when the intervals overlap substantially."
    - "Before recommending an A/B test, check the MDE table. If the needed n per arm exceeds ~8 weeks of traffic, recommend implement-and-monitor (ba) plus qual instead."
    - "Prefer high-base-rate micro-conversions (cta_clicked, form_started, checkout_started) for measurement. They are detectable at small n, but always check one step downstream."
    - "Decompose any site-wide change into traffic-mix vs within-segment rate (Simpson's paradox)."
  evidence:
    - {claim: "Computed (two-proportion z, α=.05 two-sided, power .8): to detect +20% relative on a 2% baseline needs ~21,100 sessions per arm. +50% on 2% needs ~3,800/arm. +20% on 20% needs ~1,700/arm. +10% on 40% needs ~2,400/arm. The Kohavi rule of thumb n≈16σ²/δ² gives similar figures.", src: [SRC-KOHAVI-BUSTERS-2022, SRC-EVANMILLER-PEEK-2010, SRC-THIS-DOC-COMPUTED], date: "2026-11-09", grade: A}
    - {claim: "Computed MDE (relative) with n sessions per period: n=1,000 → 108% at 2% base, 62% at 5%, 41% at 10%, 20% at 30%; n=3,000 → 57% / 34% / 23% / 11%.", src: SRC-THIS-DOC-COMPUTED, date: "2026-11-09", grade: A}
    - {claim: "Computed Wilson 95% CI: 20 conversions out of 1,000 sessions (2.0%) → 1.3%–3.1% (±44% relative); 10/500 → 1.1%–3.6%.", src: SRC-THIS-DOC-COMPUTED, date: "2026-11-09", grade: A}
    - {claim: "A/B tests need 'at least, thousands of active users, preferably tens of thousands'. Example: 3.7% baseline, 10% MDE → 41,642 users per variant. A test with ~80 users/variant had ~3% power. At 10% prior success and 20% power, more than half of 'significant' wins are false.", src: SRC-KOHAVI-BUSTERS-2022, date: "2022-08", grade: B}
    - {claim: "Duolingo rule of thumb: ≥100,000 DAU to run an A/B test; new apps should focus on tests that bring 20–30%+ increases.", src: SRC-DUOLINGO-FRR-2017, date: "2017-07-17", grade: C}
    - {claim: "Peeking after every observation and stopping at first p<.05 gives a 26.1% false-positive rate.", src: SRC-EVANMILLER-PEEK-2010, date: "2010-04-18", grade: B}
    - {claim: "Sort by Wilson lower bound, not raw average, to avoid ranking small-n items by noise.", src: SRC-EVANMILLER-WILSON-2009, date: "2009-02-06", grade: C}
    - {claim: "Simpson's paradox: treatment better on both days but worse pooled when allocation changed between days.", src: SRC-CROOK-PITFALLS-2009, date: "2009", grade: B}
    - {claim: "GA4 silently withholds rows below undisclosed data thresholds (system-defined, not adjustable) — another reason small sites see unstable breakdowns.", src: SRC-GA4-THRESHOLDS, date: "undated", grade: A}
  grade: A
  expected_impact: "Prevents false recommendations. This is the main fix for 'stale and minor' advice driven by noise."
  effort: S
  measure: {primary: "share of shown deltas with CIs", method: ops}
  not_when: []

- id: MEAS-BEFORE-AFTER-PROTOCOL
  area: measurement
  title: Ship-and-measure protocol when A/B testing is underpowered
  trigger: "a play is shipped AND the MDE gate fails (typical for <10k sessions/month)"
  threshold_basis: derived
  hypothesis: "A disciplined before/after with change markers and controls beats both 'ship and forget' and an underpowered A/B test."
  intervention:
    - "Record a change_marker (date, pages, description)."
    - "Pre-register the primary metric, the guardrails and the expected direction before shipping."
    - "Compare the 28 days before vs the 28 days after (skip the deploy week if a cache or crawl lag exists). Show Wilson CIs."
    - "Use untouched pages or segments as controls (e.g. desktop when the change is mobile-only; other templates). Report difference-in-differences."
    - "If ≥8 weeks of history exists, a CausalImpact-style counterfactual using unaffected series is acceptable. State its assumptions."
    - "Label results 'observational'. Do not claim causal lifts."
  evidence:
    - {claim: "CausalImpact (Bayesian structural time series) estimates a counterfactual from control series. It requires controls 'not affected by the intervention' and a stable pre-period relationship. It is a 'non-experimental method'.", src: SRC-CAUSALIMPACT-2015, date: "2015", grade: B}
    - {claim: "Observational (exposed vs unexposed) estimates overstated true RCT lift >5x (416% vs 77%) across 15 Facebook ad RCTs.", src: SRC-GORDON-FB-2019, date: "2019", grade: A}
    - {claim: "Novelty: MSN feature feedback fell from 20% (day 1) to 4% (week 2) to 2% (weeks 3–4). Google's ad-load learning half-life was ~60 days, and the first 14 days captured ~60% of the long-term effect.", src: [SRC-KOHAVI-RULES-2014, SRC-HOHNHOLD-2015], date: "2014 / 2015", grade: "B / A-"}
    - {claim: "Georgiev risk–reward: when risk/reward is unfavourable to testing, implementing directly can beat even an optimal experiment.", src: SRC-GEORGIEV-RISKREWARD, date: "undated", grade: C}
    - {claim: "When you cannot reach power, 'use industry best practices and replicate designs from larger companies'.", src: SRC-KOHAVI-MDE-2023, date: "2023-11-06", grade: C}
    - {claim: "Switchback designs (alternate treatment over time periods) give exact randomisation inference for site-wide changes that can't be split per user; still power-limited.", src: SRC-BOJINOV-SWITCHBACK-2023, date: "2023", grade: "A/B"}
  grade: B
  expected_impact: "Enabling. Makes outcomes of other plays interpretable."
  effort: S
  measure: {primary: "the shipped play's own metric", method: ba, min_duration: "≥2 full weeks after the change, ideally 4; discount anything measured in <2 weeks (novelty)"}
  not_when: ["Concurrent big changes (redesign plus pricing plus campaign) in the same window: attribution is impossible, so say so."]

- id: MEAS-EXPERIMENT-CADENCE
  area: measurement
  title: For sites that CAN A/B test, run bold multi-variant tests on the biggest leak
  trigger: "human_sessions_28d >= 20000 AND top_leak entrants support MDE <= 20% within 4 weeks"
  threshold_basis: derived
  hypothesis: "Win rates are low and typical lifts small, so test fewer, bolder, multi-variant ideas aimed at the largest leak, with pre-registered metrics."
  intervention:
    - "Pre-register the MDE, duration (whole weeks, ≥1–2 weeks), primary metric (OEC) and guardrails."
    - "Run 3–4 variants of one idea rather than micro-tweaks. Use a 50/50 (or equal) split."
    - "Run a chi-square SRM check on every test. Do not peek, or use always-valid/sequential methods."
    - "Treat any lift >10–20% as suspect (Twyman). Replicate or use α=0.01 before acting."
  evidence:
    - {claim: "Win rates: Microsoft ~33%; Bing ~10–20% (15% in KDD'22 table); Booking/Google Ads/Netflix ~10%; Airbnb Search 8%. False positive risk at 80% power: 5.9% / 15% / 22% / 26.4%.", src: [SRC-KOHAVI-MS-2009, SRC-KOHAVI-RULES-2014, SRC-KOHAVI-BUSTERS-2022], date: "2009–2022", grade: B}
    - {claim: "Optimizely, 127k experiments (2018–2023): ~12% win on primary metric. Win rate rises with variants: 2 arms 10.1% → 4 arms 20.1%; expected impact 1.57% → 5.50%.", src: SRC-OPTIMIZELY-127K-2023, date: "2023", grade: "B- [vendor]"}
    - {claim: "Spotify: win rate ~12%, 'learning rate' ~64%.", src: SRC-SPOTIFY-WINRATE-2026, date: "2026-07-03", grade: "B- [vendor-adjacent]"}
    - {claim: "Fat tails at Bing: top 2% of ideas produced 74.8% of historical gains; testing more ideas beats bigger tests at Bing's scale (~20M users per test).", src: SRC-AZEVEDO-2020, date: "2020", grade: B}
    - {claim: "~70% of tested effects are truly null; FDR 18–25% at 5% significance in 2,766 Optimizely experiments. Recommends two-stage multi-variant designs.", src: SRC-BERMAN-VDB-2022, date: "2022", grade: "A-"}
    - {claim: "SRM in ~6% of experiments; invalidates results.", src: SRC-FABIJAN-SRM-2019, date: "2019", grade: B}
    - {claim: "Always-valid (mSPRT) p-values control Type I error under any stopping rule; naive continuous monitoring can inflate Type I error fivefold even with 10,000 samples.", src: SRC-JOHARI-2022, date: "2022", grade: A}
    - {claim: "CUPED cuts variance ~50% on Bing metrics with a 1–2 week pre-period, but gives <5% on revenue and nothing for users without pre-period data (most small-site visitors are new).", src: SRC-DENG-CUPED-2013, date: "2013", grade: "A-/B"}
    - {claim: "Flat-prior Bayesian tests are no protection: they produce at least frequentist-level false claims and many premature '>97.5% to beat control' stops; informed priors fix this.", src: SRC-EPPO-PRIORS-2025, date: "2025-04-29", grade: "C [vendor]"}
    - {claim: "Guardrail taxonomy: data-quality metrics (SRM, data loss), OEC metrics, and guardrails such as page load time, crash rate, abandonment; typical test duration 7 days.", src: SRC-MS-EXP-PATTERNS-2021, date: "2021-01-25", grade: C}
  grade: B
  expected_impact: "Program-level: expect ~1 in 8 tests to win, with diluted wins of ~0.1–1% each (Bing), so the value comes from cadence and big swings."
  effort: M
  measure: {primary: "OEC", guardrails: ["SRM", "LCP p75", "errors", "downstream conversion"], method: ab}
  not_when: ["Below the MDE gate (most Permagent sites): use MEAS-BEFORE-AFTER-PROTOCOL."]

- id: MEAS-RUM-WEB-VITALS
  area: measurement
  title: Collect field Core Web Vitals in the snippet
  trigger: "cwv_p75 unavailable (no web_vital events) — CrUX typically has no origin data for small sites"
  threshold_basis: definitional
  hypothesis: "Performance problems on real mobile devices go undiagnosed when only lab (Lighthouse) data exists."
  intervention: ["Add web-vitals (attribution build) to the snippet: LCP, INP and CLS with element attribution, sent on visibilitychange (Part D.2)."]
  evidence:
    - {claim: "CrUX only includes origins above an undisclosed popularity threshold (and excludes iOS browsers); a noindex root page excludes the whole origin. When data is insufficient PageSpeed Insights shows no field data.", src: SRC-CRUX-METHODOLOGY, date: "2024-06-20", grade: A}
    - {claim: "Lab (Lighthouse) and field disagree: Lighthouse vs page-level CrUX correlations were weak-to-medium (LCP r=0.49, CLS r=0.37; 7.28M URLs, 2021); INP cannot be measured in the lab.", src: [SRC-VISCOMI-LH-CRUX-2021, SRC-WEBDEV-LAB-FIELD], date: "2021 / undated", grade: B}
    - {claim: "Safari 26.2 shipped LCP and Event Timing, so own RUM now covers iOS Safari (CrUX still does not).", src: SRC-WEBKIT-SAFARI262, date: "2025-12-12", grade: A}
    - {claim: "SPAs: soft-navigation measurement is on by default from Chrome 151; CrUX publishes experimental soft-nav metrics from Sept 2026 and plans to graduate them in May 2027 (Search Console then switches).", src: SRC-WEBDEV-SOFTNAV-2026, date: "2026-10-13", grade: B}
  grade: A
  expected_impact: "Enabling for PERF-*."
  effort: S
  measure: {primary: "web_vital events from ≥75% of sessions", method: ops}
  not_when: []

- id: MEAS-ERROR-AND-FRUSTRATION-CAPTURE
  area: measurement
  title: Capture JS errors, form errors, rage clicks and dead clicks
  trigger: "no js_error / form_error / rage_click events defined"
  threshold_basis: definitional
  hypothesis: "Broken experiences are the highest-prior fixes, and they are invisible in pageview analytics."
  intervention: ["Add js_error, rage_click (≥3 clicks, each <1s and <30px from the previous one) and dead_click (no DOM mutation in 2.5s) to the snippet; add form_error events in site forms (Part D)."]
  evidence:
    - {claim: "PostHog rage click = 3 clicks each within 30px and 1,000ms of the previous; dead click = no DOM mutation within 2,500ms and no scroll/selection change within 100ms (code-level).", src: SRC-POSTHOG-AUTOCAPTURE, date: "2026", grade: "A (as a definition)"}
    - {claim: "Definitions are not comparable across tools (Contentsquare 3 clicks in <2s; Sentry 3 within 7s on dead buttons only; Clarity/FullStory/LogRocket publish no thresholds). Cross-tool benchmarks are invalid.", src: [SRC-SENTRY-REPLAY, SRC-CLARITY-METRICS, SRC-FULLSTORY, SRC-LOGROCKET], date: "2025–2026", grade: C}
  grade: C
  expected_impact: "Enabling for UX-FRUSTRATION-SIGNALS and UX-JS-ERRORS-FUNNEL."
  effort: S
  measure: {primary: "events flowing", method: ops}
  not_when: []

- id: MEAS-CONSENT-AND-ADBLOCK-GAP
  area: measurement
  title: Quantify how much traffic analytics cannot see
  trigger: "site uses a consent banner OR a third-party collector domain OR audience is technical"
  threshold_basis: heuristic
  hypothesis: "Consent refusals and ad blockers remove a non-random slice of visitors, which biases rates and trends."
  intervention:
    - "Prefer same-origin collection (the Permagent relay design)."
    - "Count key conversions server-side."
    - "Compare server-log human pageviews with JS pageviews once a month to estimate the gap."
    - "Flag trend breaks that coincide with banner changes."
  evidence:
    - {claim: "Randomised (n=3,947, France): refusal ranged from 4% (no first-layer decline) to 47% ('consequences' wording) depending only on banner design; neutral banner ~17% refuse.", src: SRC-BIELOVA-2024, date: "2024-08", grade: "A (design effect)"}
    - {claim: "Vendor consent rates 2025: 75.1% (Western Europe) to 89.3% (Eastern Europe); opt-in/banner-shown 55.7–67.6%.", src: SRC-DIDOMI-2026, date: "2026-03-19", grade: "B/D [vendor]"}
    - {claim: "1.1bn ad-blocking users (~30% of internet users) in Q4 2025; country rates US 33%, UK 27%, DE 31%, FR 29%, JP 15%.", src: SRC-EYEO-2026, date: "2026-05", grade: "B- [vendor]"}
    - {claim: "GA4 consent-mode modelling needs ≥1,000 denied events/day for 7 days AND ≥1,000 granted daily users on 7 of 28 days. Small sites never qualify.", src: SRC-GA4-MODELLING, date: "undated", grade: A}
    - {claim: "Consent Mode basic sends nothing when denied; advanced sends cookieless pings.", src: SRC-GOOGLE-CONSENT-MODE, date: "undated", grade: A}
    - {claim: "Removing 'reject' from the first layer raised consent 22–23 pp; only 11.8% of UK CMP designs met minimal legal requirements (2020).", src: SRC-NOUWENS-2020, date: "2020", grade: "A/B"}
    - {claim: "On a tech audience GA (UA) missed 58.7% of visitors vs proxied first-party collection; <10% on food/lifestyle sites (one competitor-run study, 2021).", src: SRC-PLAUSIBLE-ADBLOCK-2021, date: "2021 (upd. 2026-05-12)", grade: "D [vendor]"}
  grade: B
  expected_impact: "Enabling; can explain 'lost' conversions of 15–50% between analytics and DB."
  effort: S
  measure: {primary: "server-log vs JS pageview ratio", method: ops}
  not_when: []
```

### B.2 Qualitative research plays (the valid diagnosis at small-site scale)

```yaml
- id: QUAL-SESSION-REPLAY
  area: research
  title: Watch replays of sessions that dropped at the top leak
  trigger: "top_leak identified AND (human_sessions_28d < 10000 OR leak cause unknown)"
  threshold_basis: heuristic
  hypothesis: "The reason for a drop-off is visible in behaviour (confusion, errors, missed CTAs) long before it is statistically measurable."
  intervention:
    - "Install a free replay tool (e.g. Microsoft Clarity) or use existing replays. Filter to sessions that reached step i and not i+1."
    - "Watch them in batches of ~10 until no new issue appears. Tag issues and count recurrences."
    - "Use frustration filters (rage, dead, error clicks) to prioritise."
  evidence:
    - {claim: "No authoritative guidance exists on how many replays to review (searched; none found). The 'until saturation' rule is borrowed from interview research: saturation at ~9–17 interviews for homogeneous groups.", src: [SRC-HENNINK-2022, SRC-GUEST-2006], date: "2006 / 2022", grade: C}
    - {claim: "Frustration signals cluster: Contentsquare finds frustration in 35.2% of sessions on large sites (2026).", src: SRC-CONTENTSQUARE-2026, date: "2026-04-01", grade: "B [vendor]"}
  grade: C
  expected_impact: "Diagnostic. Turns 'step 3 leaks' into a specific fixable cause."
  effort: S
  measure: {primary: "issues found per batch until saturation", method: qual}
  not_when: ["Sensitive data pages (payments, health) unless replay masking is verified."]

- id: QUAL-USABILITY-5
  area: research
  title: Run 5-user task tests on the primary journey, then iterate
  trigger: "conversion or activation is the bottleneck (A.3 R3–R5) OR before any redesign"
  threshold_basis: sourced
  hypothesis: "A few observed users reveal most severe usability problems on the core task."
  intervention:
    - "Recruit 5 target users per user group. Give them the core task (buy, sign up, reach first value). Think-aloud, moderated or unmoderated."
    - "Fix, then run another round of 5. Prefer 3 rounds of 5 over 1 of 15."
  evidence:
    - {claim: "Nielsen: 5 users find ~85% of problems (model with L=31%); run iterative rounds; ≥3 users per group with multiple groups.", src: SRC-NNG-5USERS-2000, date: "2000-03-18", grade: C}
    - {claim: "Faulkner (n=60): random 5-user sets found between 55% and 99% of problems (mean 85%); 10 users → worst set 80%; 20 users → 95%.", src: SRC-FAULKNER-2003, date: "2003", grade: C}
    - {claim: "Spool & Schroeder: on 4 e-commerce sites, the first 5 users found ~35% of problems; some purchase-blocking issues surfaced only at users 13–15 (secondary report).", src: SRC-SPOOL-2001, date: "2001", grade: "C (secondary)"}
    - {claim: "Quantitative usability metrics need ~40 users for ±15% margin at 95% (binary); 20–25 is the minimum to start.", src: SRC-NNG-QUANT-N-2021, date: "2021-07-25", grade: C}
    - {claim: "NN/g ROI case collection: average KPI improvement 83% after usability redesigns (72 cases, outliers excluded) — self-selected cases, publication bias.", src: SRC-NNG-ROI-2008, date: "2008-01-21", grade: "C/D"}
  grade: C
  expected_impact: "Diagnostic. The NN/g redesign ROI collection reports large KPI gains (average 83% in 2008), but it is a self-selected case collection [grade D]."
  effort: M
  measure: {primary: "task success, severe issues found", method: qual, min_sample: "5 per round per user group"}
  not_when: ["Measuring a rate (use quant)", "Complex multi-audience products: run 3–4 per group instead."]

- id: QUAL-EXIT-SURVEY
  area: research
  title: Ask one question at the drop-off point
  trigger: "a step with abs_loss in top 3 AND ≥300 entrants/28d"
  threshold_basis: heuristic
  hypothesis: "Users who are about to leave will often state the blocker (price, trust, missing info) directly."
  intervention:
    - "One open question ('What, if anything, is stopping you from <goal> today?'), event-triggered on the step (not exit-intent), centred placement."
    - "Code the answers into categories and map them to plays."
  evidence:
    - {claim: "Popup surveys: median response 7.3% (IQR 2.6–17.5%). Event-triggered 11.7% and centred 13.7%, vs exit-intent 3.8%.", src: SRC-SURVICATE-2026, date: "2026-08-13", grade: "B/D [vendor]"}
  grade: C
  expected_impact: "Diagnostic. At 7% response, 300 entrants → ~20 answers/month, enough to rank blockers."
  effort: S
  measure: {primary: "answers coded per category", method: qual}
  not_when: ["Checkout payment step (adds friction at the most sensitive point). Ask on order confirmation or cart instead."]

- id: QUAL-CUSTOMER-INTERVIEWS
  area: research
  title: Interview recent converters and recent drop-outs/churners
  trigger: "diffuse conversion problem (R5) OR retention bottleneck (R2) OR PMF unknown"
  threshold_basis: sourced
  hypothesis: "The offer, audience or positioning, not page friction, is the real constraint."
  intervention: ["8–12 interviews per segment (converted vs churned). Ask about the job they hired the product for, alternatives, the moment of doubt, and what almost stopped them."]
  evidence:
    - {claim: "Saturation within the first 12 interviews (metathemes by 6) in a homogeneous sample.", src: SRC-GUEST-2006, date: "2006", grade: C}
    - {claim: "Review of 23 studies: saturation at 9–17 interviews for homogeneous populations and narrow objectives.", src: SRC-HENNINK-2022, date: "2022", grade: "B/C"}
  grade: C
  expected_impact: "Diagnostic; often redirects effort from UI tweaks to offer/positioning (the larger lever)."
  effort: M
  measure: {primary: "themes reaching saturation", method: qual, min_sample: "~12 per segment"}
  not_when: []

- id: QUAL-PMF-SURVEY
  area: research
  title: Run the Sean Ellis "very disappointed" survey on active users
  trigger: "RETENTION bottleneck (R2) AND identified active users >= 40"
  threshold_basis: sourced
  hypothesis: "Retention is weak because the product is not a must-have for most of the current audience. A must-have segment may exist."
  intervention:
    - "Ask active users 'How would you feel if you could no longer use <product>?' (very / somewhat / not disappointed)."
    - "Segment the 'very disappointed' group, then narrow targeting and roadmap to them."
  evidence:
    - {claim: "Under 40% 'very disappointed' = struggling to find growth (Ellis heuristic). Superhuman went 22% → 33% by segmenting → 58% over ~3 quarters; ~40 responses is directionally sufficient.", src: SRC-VOHRA-PMF-2018, date: "2018-11-12", grade: D}
    - {claim: "A flattening retention curve is the behavioural PMF signal; the survey is a complement.", src: SRC-BALFOUR-PMF-2013, date: "2013-12-11", grade: C}
  grade: D
  expected_impact: "Diagnostic. The 40% bar is a heuristic, not a validated threshold."
  effort: S
  measure: {primary: "% very disappointed (with Wilson CI)", method: qual, min_sample: "≥40 responses"}
  not_when: ["Pre-launch or <40 active users", "Transactional one-off products"]

- id: QUAL-FIRST-IMPRESSION-TEST
  area: research
  title: Test whether the landing page communicates what/for whom/why within ~10 seconds
  trigger: "landing page with entry_share >= 0.2 AND bounce upper-CI above the site median"
  threshold_basis: heuristic
  hypothesis: "Visitors leave because they can't tell what the product is or whether it's for them."
  intervention: ["Show the page for 5–10 s to 5–10 target users; ask what it is, who it's for, and what they'd do next. Compare their answers with the intended message."]
  evidence:
    - {claim: "Exit probability is highest in the first ~10 s and the curve flattens after ~30 s; 99% of pages show 'negative aging' (205,873 pages, >2B dwell times).", src: SRC-LIU-DWELL-2010, date: "2010 / NN/g 2011-09-11", grade: B}
    - {claim: "Lindgaard 2006 '50 ms first impression' is often cited but could not be verified here.", src: UNVERIFIED, grade: "—"}
  grade: C
  expected_impact: "Diagnostic for CRO-VALUE-PROP."
  effort: S
  measure: {primary: "% of testers who correctly state what/for whom", method: qual}
  not_when: []
```

### B.3 Conversion plays (landing, signup, checkout, pricing)

```yaml
- id: CRO-VALUE-PROP
  area: conversion
  stage: landing
  title: Rewrite the first screen so it states what it is, who it's for and the outcome
  trigger: "landing page with entry_share >= 0.2 AND (bounce upper-CI > site median OR cta_clicked rate lower-CI < 0.5x best landing page) AND QUAL-FIRST-IMPRESSION-TEST shows <50% correct answers"
  threshold_basis: heuristic
  hypothesis: "Visitors leave in the first ~10 s because they cannot tell what the product is or whether it is for them."
  intervention:
    - "Headline names the outcome for a specific audience. The subhead says how. One primary CTA. Proof (logos, numbers, reviews) is near the CTA."
    - "Write plainly: short sentences (15–20 words), 6th–8th-grade reading level for general audiences, fewer difficult words. Cut copy rather than adding it."
    - "Keep the value proposition and primary CTA inside the first screen on mobile and desktop."
  evidence:
    - {claim: "Exit probability is highest in the first ~10 s of a page visit (205,873 pages, >2B dwell times).", src: SRC-LIU-DWELL-2010, date: "2010 / 2011-09-11", grade: B}
    - {claim: "57% of viewing time is above the fold; 74% in the first two screenfuls (eyetracking, 120 participants).", src: SRC-NNG-SCROLL-2018, date: "2018-04-15", grade: B}
    - {claim: "Concise +58%, scannable +47%, objective +27%, all three +124% measured usability vs promotional copy (51 users).", src: SRC-NNG-CONCISE-1997, date: "1997", grade: C}
    - {claim: "Pages written at a 5th–7th-grade level converted 11.1% vs 5.3% for professional-level copy; difficult words correlate −24.3% with conversion (41k pages; correlational; financial services is an exception).", src: SRC-UNBOUNCE-2024, date: "2024", grade: "B-/D [vendor]"}
    - {claim: "Optimizely: experiments with a 'Clarify Value' hypothesis win 41% of the time. This is implausibly high next to the 12% base rate.", src: SRC-OPTIMIZELY-173K-2026, date: "2026", grade: "D [vendor]"}
  grade: C
  expected_impact: "No reliable controlled effect size. It addresses the stage where most visitors are lost; use the funnel-math opportunity, not a % promise."
  effort: "S–M"
  measure: {primary: "cta_clicked / landing sessions (high base rate, measurable at ~1–3k sessions per period)", guardrails: ["downstream conversion", "bounce"], method: ba, min_duration: "28d vs 28d"}
  not_when: ["Traffic on that page is mostly bots or mismatched sources (fix ACQ-MESSAGE-MATCH or MEAS-BOT-FILTER first)", "Financial-services audiences may prefer more detailed copy (Unbounce exception)"]

- id: CRO-PRIMARY-CTA
  area: conversion
  stage: landing
  title: Make one primary action unmistakable (not a colour or wording tweak)
  trigger: "dead_click clusters on non-interactive hero elements OR cta_clicked rate < 0.5x site median for comparable pages OR scroll_depth shows <50% reach the only CTA"
  threshold_basis: heuristic
  hypothesis: "Users can't find or don't recognise the action, or the page competes with itself (several equal-weight CTAs)."
  intervention:
    - "One primary CTA per screen, visible without scrolling, labelled with the outcome ('Start free trial', not 'Submit')."
    - "Make elements that users try to click (dead clicks) clickable, or restyle them so they no longer look clickable."
    - "Remove competing equal-weight CTAs. Keep a secondary option visually subordinate."
  evidence:
    - {claim: "In 2,600 categorised e-commerce experiments, colour changes averaged 0.0% RPV, button changes −0.2% and CTA wording −0.3%. Cosmetic changes don't move revenue.", src: SRC-QUBIT-2017, date: "2017-06-22", grade: "B [vendor]"}
    - {claim: "Link labels are the strongest information-scent cue. 'Learn more' has low scent.", src: SRC-NNG-SCENT-2020, date: "2020-02-02", grade: C}
    - {claim: "Shifting clicks is easy, reducing abandonment is hard: an ad background-colour change cost −12% revenue with abandonment flat.", src: SRC-KOHAVI-RULES-2014, date: "2014", grade: B}
  grade: C
  expected_impact: "CTA click-through can move substantially (Optimizely: CTA-click goals show 8.9% expected impact vs 0.4% for revenue), but downstream conversion often doesn't. Always measure one step further."
  effort: S
  measure: {primary: "next-step conversion (not CTA clicks alone)", guardrails: ["cta_clicked", "downstream conversion"], method: ba}
  not_when: ["The proposal is only a colour, corner-radius or synonym swap. That is classed as cosmetic (Part C)."]

- id: CRO-SOCIAL-PROOF
  area: conversion
  stage: "landing|product|pricing"
  title: Put genuine proof (reviews, ratings, customer evidence) at the decision point
  trigger: "decision page (product, pricing, signup) has no reviews/testimonials OR key products have <5 reviews"
  threshold_basis: sourced
  hypothesis: "Uncertainty about quality or legitimacy blocks the decision. Real peer evidence reduces it."
  intervention:
    - "Show ratings and review counts on product and listing pages. Collect reviews post-purchase until each key product has ≥5. Show a verified-buyer badge. Don't suppress negatives."
    - "For SaaS and services: specific testimonials with name and role, customer logos and usage numbers next to the CTA."
  evidence:
    - {claim: "Social-proof treatments: mean +2.3% revenue per visitor, 82% probability of a positive effect (Bayesian meta-analysis of e-commerce A/B tests).", src: SRC-QUBIT-2017, date: "2017-06-22", grade: "A-/B [vendor]"}
    - {claim: "Randomised (n=3,777): a social-proof message raised acceptance from 14.8% to 22.1% (p<0.001).", src: SRC-LUGURI-2021, date: "2021", grade: "A-"}
    - {claim: "A product with 5 reviews has 270% higher purchase likelihood than one with 0 (+190% lower-priced, +380% higher-priced). Most of the gain comes from the first 5–10 reviews. Purchase likelihood peaks at average ratings of 4.0–4.7. Verified-buyer badge: +15% odds (observational, with PowerReviews).", src: SRC-SPIEGEL-REVIEWS-2017, date: "2017", grade: B}
  grade: B
  expected_impact: "Low single-digit % RPV in controlled e-commerce tests (Qubit +2.3% mean). The large Spiegel figures are observational and not causal."
  effort: "S–M"
  measure: {primary: "conversion on pages with vs without reviews (before/after)", guardrails: ["return rate"], method: ba}
  not_when: ["Fabricated or incentivised-without-disclosure reviews (illegal under UK DMCC 2024 and FTC rules)", "Very early product with no customers: use founder story or guarantee instead"]

- id: CRO-CHECKOUT-TOTAL-COST
  area: conversion
  stage: "product|cart|checkout"
  title: Show the full price (shipping, tax, fees) before checkout
  trigger: "e-commerce/ticketing AND (checkout_started→payment drop upper-CI > 0.5 OR shipping_cost_shown first fires at the shipping/payment step) OR exit-survey mentions price/shipping"
  threshold_basis: sourced
  hypothesis: "Surprise costs at checkout are the most-cited abandonment reason."
  intervention:
    - "Show a shipping-cost or total estimate on product and cart pages (by country or postcode), plus delivery dates rather than 'speed'."
    - "Include mandatory fees in the headline price."
    - "Consider changing the offer (free-shipping threshold, absorbing fees) rather than only the display (CRO-OFFER-NOT-PAGE)."
  evidence:
    - {claim: "Of US shoppers who abandoned (excluding 'just browsing'), 40% cited extra costs too high, 12% couldn't see the total up front, 20% delivery too slow. Self-reported survey, likely 2025, N≈1,026. The 2024 wave showed 48% for extra costs; don't mix the waves.", src: SRC-BAYMARD-ABANDON-2026, date: "2026-10-28", grade: B}
    - {claim: "67% of sites don't show a total-cost estimate near the buy section; 48% show shipping speed instead of a delivery date.", src: [SRC-BAYMARD-PRODUCT-PAGE-2026, SRC-BAYMARD-CHECKOUT-UX-2026], date: "2026", grade: B}
    - {claim: "Legal: UK DMCC Act (from 2025-04-06) requires mandatory fees in the headline price. The first CMA fine (2026-04-15) was £4.2M for a £3 booking fee left out. The US FTC fee rule (effective 2025-05-12) covers only live-event tickets and short-term lodging.", src: [SRC-UK-DMCC-2026, SRC-FTC-FEES-2024], date: "2024–2026", grade: "A (law)"}
    - {claim: "Hidden information raised acceptance of a dubious offer from 14.8% to 30.1% in a controlled study. This is also why regulators target it.", src: SRC-LUGURI-2021, date: "2021", grade: "A-"}
  grade: B
  expected_impact: "No reliable controlled lift figure for showing costs earlier. It addresses the #1 stated reason (40% of non-browsing abandoners). Baymard's +35.26% is a modelled ceiling for a full checkout redesign, not for this change alone."
  effort: "S–M"
  measure: {primary: "cart→order completion", guardrails: ["AOV", "add-to-cart rate (may drop slightly as costs are revealed earlier)"], method: ba}
  not_when: ["Costs are already shown on the product page"]

- id: CRO-CHECKOUT-GUEST
  area: conversion
  stage: checkout
  title: Make guest checkout the most prominent option; offer an account after the purchase
  trigger: "checkout requires login/account before payment OR guest option is a text link/below the first mobile viewport"
  threshold_basis: sourced
  hypothesis: "Forced or prominent account creation makes first-time buyers abandon."
  intervention: ["Guest checkout as the primary button. Ask for a password on the confirmation page ('save your details'), with the email pre-filled."]
  evidence:
    - {claim: "18% of non-browsing abandoners cite 'site wanted me to create an account' (latest wave; 24–26% in earlier waves). In 2022, 24% of US shoppers abandoned at least one order in a quarter solely because of forced account creation (N=4,384).", src: [SRC-BAYMARD-ABANDON-2026, SRC-BAYMARD-GUEST-2023], date: "2023–2026", grade: B}
    - {claim: "47% of sites don't make guest checkout the most prominent option; 84% don't offer account creation on the confirmation step; in tests, guest options shown as text links or below the fold were missed.", src: [SRC-BAYMARD-GUEST-2023, SRC-BAYMARD-FLOW-STATS-2024], date: "2023–2024", grade: "B/C"}
  grade: B
  expected_impact: "Removes a stated blocker for ~18% of abandoners (survey). No public controlled lift figure."
  effort: "S–M"
  measure: {primary: "checkout_started→order_completed", guardrails: ["account signups after purchase", "repeat purchase rate (via order DB)"], method: ba}
  not_when: ["Subscription or regulated products that legally require an account; then minimise fields and use passkeys or email links."]

- id: CRO-CHECKOUT-FIELDS
  area: conversion
  stage: "checkout|signup|lead"
  title: Cut the form to the fields you truly need, and make the rest obviously optional
  trigger: "checkout form > 8 fields OR > ~12–14 form elements, OR lead/signup form with textareas or dropdowns not required for qualification, OR phone required without explanation"
  threshold_basis: sourced
  hypothesis: "Unnecessary or confusing fields add effort and cause errors and abandonment."
  intervention:
    - "Target ≤8 checkout fields (combine name, hide 'address line 2', use postcode lookup)."
    - "Mark optional fields '(optional)' (don't use asterisks for required fields)."
    - "Make phone optional or explain why it is needed."
    - "Use a single column, with logical groups (city/postcode, expiry/CVC) allowed on one row."
    - "Remove fields that confuse people. Expedia's 'Company' field confused users into entering bank addresses."
  evidence:
    - {claim: "Average checkout has 11.3 fields and 5.1 steps (2024; 12.7 in 2019). Most sites need only 8.", src: SRC-BAYMARD-CHECKOUT-FIELDS-2024, date: "2024-06-26", grade: B}
    - {claim: "17% of non-browsing abandoners cite a too long or complicated checkout.", src: SRC-BAYMARD-ABANDON-2026, date: "2026-10-28", grade: B}
    - {claim: "50% of sites don't mark both required and optional fields; when only optional fields were marked, 32% of test participants missed at least one required field. 68% of shoppers are reluctant to give a phone number; 47% of sites don't explain why it's needed.", src: SRC-BAYMARD-CHECKOUT-UX-2026, date: "2026-11-03", grade: B}
    - {claim: "Single-column forms completed ~13% faster than multi-column (102.3 s vs 117.8 s; n=702; time only; 2016).", src: SRC-CXL-COLUMNS-2016, date: "2016-10-17", grade: "B-"}
    - {claim: "HubSpot (40k+ landing pages): conversion falls only slightly per added text field; textareas and dropdowns are associated with larger drops (observational).", src: SRC-HUBSPOT-FIELDS, date: "c.2011 (updated 2025)", grade: C}
    - {claim: "Folklore check: Imagescape '11→4 fields, +120%' was a before/after with 10 vs 26 submissions; Expedia's '$12M' is a conference anecdote about a confusing field.", src: [SRC-IMAGESCAPE-2008], date: "2008", grade: D}
  grade: B
  expected_impact: "No reliable controlled % for field cuts; per-field effects are small unless the field confuses users or causes errors. Baymard's 35.26% is a modelled full-redesign ceiling."
  effort: S
  measure: {primary: "form_started→form_completed", guardrails: ["lead quality / order validity", "form_error rate"], method: ba}
  not_when: ["Lead-gen where qualification fields filter out bad leads that cost sales time. Measure qualified leads, not raw submits."]

- id: CRO-FORM-VALIDATION
  area: conversion
  stage: "checkout|signup|lead"
  title: Validate on blur, put errors next to the field, never clear the user's input
  trigger: "form_error_rate[form] > 0.2 OR any field with >=3 repeated errors in a session OR form_started→completed lower than peer forms"
  threshold_basis: "sourced (3+ repeated errors = NN/g signal) / heuristic (20%)"
  hypothesis: "Users fail at error recovery, not at the form itself."
  intervention:
    - "Inline validation on blur (not while typing). Clear the error as soon as the input becomes valid."
    - "Message adjacent to the field, with icon plus colour, saying the specific problem and the fix."
    - "State format rules (e.g. password) before entry. Preserve all input after a server error."
  evidence:
    - {claim: "Best inline-validation variant: +22% success, −22% errors, +31% satisfaction, −42% completion time vs validate-on-submit. 'After' (blur) validation was faster than 'while typing' (n=22, lab).", src: SRC-WROBLEWSKI-INLINE-2009, date: "2009-09-01", grade: C}
    - {claim: "Forms rewritten to 20 guidelines (format rules up front, errors next to fields, optional vs required marked) produced faster completion and more first-time-successful submissions (controlled lab, n=65).", src: SRC-SECKLER-FORMS-2014, date: "2014-07-14", grade: "B-/C"}
    - {claim: "31% of sites lack inline validation; observed problems: premature validation, stale errors, forms reset after error.", src: SRC-BAYMARD-INLINE-VALIDATION-2024, date: "2024-01-09", grade: "B/C"}
    - {claim: "3+ repeated errors on a field signals a design problem.", src: SRC-NNG-FORMERRORS-2019, date: "2019 (rev. 2024-12-12)", grade: C}
  grade: C
  expected_impact: "Lab evidence of large completion/error improvements; no reliable field conversion figure."
  effort: S
  measure: {primary: "form_completed / form_started", guardrails: ["form_error rate"], method: ba}
  not_when: ["Form has no measurable error problem (form_error_rate low)"]

- id: CRO-FORM-MOBILE-INPUTS
  area: conversion
  stage: "checkout|signup"
  title: Make mobile forms type-less, with autocomplete attributes, input types and address lookup
  trigger: "conv_rate[mobile] / conv_rate[desktop] < 0.5 at a form step OR form_error_rate[mobile] > 1.5x desktop"
  threshold_basis: heuristic
  hypothesis: "Mobile typing and keyboard friction drive step abandonment on small screens."
  intervention:
    - "Set autocomplete attributes (name, email, tel, street-address, postal-code, cc-*) and correct input types/inputmode."
    - "Allow paste. Add address lookup. Make error messages adaptive (specific to the error)."
    - "Use 44×44 px targets."
  evidence:
    - {claim: "93% of mobile sites don't use adaptive validation error messages; 54% have no address validator/lookup (150+ sites).", src: SRC-BAYMARD-MOBILE-2026, date: "2026-07-14", grade: B}
    - {claim: "autocomplete='tel' (and related tokens) is needed to meet WCAG 2.2 SC 1.3.5 Identify Input Purpose.", src: SRC-GOVUK-DS, date: "undated", grade: C}
    - {claim: "'Autocomplete makes forms 30% faster (Google)' has no primary source found. Do not cite a number.", src: UNVERIFIED, grade: "—"}
  grade: C
  expected_impact: "No reliable figure; targets the mobile gap (mobile ≈70% of visits and converts ~0.6x desktop in large-site data)."
  effort: S
  measure: {primary: "mobile form completion rate", guardrails: ["desktop rate (control)"], method: "ba with desktop as control (diff-in-diff)"}
  not_when: []

- id: CRO-PASSWORD-AND-LOGIN
  area: conversion
  stage: "signup|login|checkout"
  title: Remove password composition rules; add show-password, magic links or passkeys, and painless reset
  trigger: "signup form shows complexity rules OR login/password-reset pages appear in top drop-off paths for returning users"
  threshold_basis: sourced
  hypothesis: "Password friction blocks both new signups and returning buyers."
  intervention: ["Minimum length only, no composition rules, allow paste and password managers, show/hide toggle, correct autocomplete (new-password/current-password). Consider passwordless email links or passkeys. Make reset one step and return users to where they were."]
  evidence:
    - {claim: "NIST SP 800-63B rev 4: SHALL NOT impose composition rules or periodic changes; SHALL allow password managers/paste; SHOULD offer show-password.", src: SRC-NIST-800-63B-R4, date: "2025-08-26", grade: "A (standard)"}
    - {claim: "82% of sites impose unnecessarily complex password rules. Up to ~19% checkout abandonment among existing-account users was caused solely by password-reset problems (Amazon/ASOS tests).", src: SRC-BAYMARD-PASSWORD-2022, date: "2022-11-29", grade: C}
    - {claim: "Social login: no reliable figure found.", src: UNVERIFIED, grade: "—"}
  grade: C
  expected_impact: "No reliable field % figure. Baymard's ~19% is a lab-observed abandonment share among password-reset users."
  effort: S
  measure: {primary: "signup completion; login success rate", guardrails: ["account-takeover / fraud signals"], method: ba}
  not_when: []

- id: CRO-CHECKOUT-TRUST
  area: conversion
  stage: "checkout payment"
  title: Make the payment step look secure and legitimate
  trigger: "drop between payment-step view and order upper-CI > 0.3 OR exit-survey mentions trust/scam"
  threshold_basis: heuristic
  hypothesis: "Users don't trust an unfamiliar small site with card details."
  intervention: ["Visually enclose the card fields (border/background, lock icon, 'secure payment' label, recognisable payment logos). Use a well-known processor's hosted fields or wallets. Show a returns policy and contact details near the payment step."]
  evidence:
    - {claim: "19% of non-browsing abandoners 'didn't trust the site with credit-card information' (N≈1,026, 2025).", src: [SRC-BAYMARD-ABANDON-2026, SRC-BAYMARD-PAYMENT-SECURITY-2023], date: "2026", grade: B}
    - {claim: "Perceived-security study (2023): Norton still dominates seal recognition, and a homemade seal outperformed every SSL-vendor seal except Norton. Visual cues around payment fields raise perceived security.", src: SRC-BAYMARD-PAYMENT-SECURITY-2023, date: "2023", grade: "C (stated preference)"}
  grade: C
  expected_impact: "No reliable controlled figure; stated reason for ~19% of abandoners."
  effort: S
  measure: {primary: "payment-step → order", method: ba}
  not_when: ["Payment already via a recognised wallet/hosted checkout (Shopify, Stripe Checkout) where the trust cue is the brand"]

- id: CRO-CHECKOUT-PAYMENT-METHODS
  area: conversion
  stage: "checkout payment"
  title: Offer the payment methods your traffic expects (wallets; local methods)
  trigger: "conv at payment step for a country with share >= 20% of checkouts is below other countries (non-overlapping CI) OR exit-survey cites payment method"
  threshold_basis: heuristic
  hypothesis: "Missing preferred methods (Apple Pay/Google Pay, PayPal, local bank methods) cause abandonment at payment."
  intervention: ["Add wallets and the top local method for each major market (via the processor's payment-method settings)."]
  evidence:
    - {claim: "9% of non-browsing abandoners cite 'not enough payment methods'; 10% card declined.", src: SRC-BAYMARD-ABANDON-2026, date: "2026-10-28", grade: B}
  grade: B
  expected_impact: "Stated reason for ~9% of abandoners. No independent controlled lift figure verified (processor claims are vendor)."
  effort: S
  measure: {primary: "payment-step completion by country/device", method: ba}
  not_when: ["Single domestic market already served by the main methods"]

- id: CRO-ABANDONMENT-RECOVERY
  area: conversion
  stage: "post-abandonment"
  title: Send cart/checkout reminders, but after a delay (24–72 h), not immediately
  trigger: "e-commerce with captured emails at checkout AND no abandonment reminder, OR reminder sent < 1 h after abandonment"
  threshold_basis: sourced
  hypothesis: "A well-timed reminder recovers some abandoners. Immediate reminders feel pushy and backfire."
  intervention: ["Send 1 reminder at ~24 h (optionally a second at ~72 h) to users who consented, with the cart contents, the total cost and the returns policy. Keep a 10% holdout to measure incrementality."]
  evidence:
    - {claim: "Two randomised field experiments (40,500+ and 23,900 customers): reminders sent within 30–60 minutes of cart abandonment REDUCED purchase vs control. Reminders 1–3 days later had a positive incremental effect. Both effects were amplified for larger, higher-priced carts.", src: SRC-LI-CART-RETARGETING-2021, date: "2021 (online 2020)", grade: "A-"}
    - {claim: "Abandonment-recovery treatments: mean +1.1% RPV, 71% probability positive.", src: SRC-QUBIT-2017, date: "2017-06-22", grade: "B [vendor]"}
  grade: "A-"
  expected_impact: "Small positive incremental effect (Qubit ~+1% RPV). Immediate sends can be net-negative."
  effort: S
  measure: {primary: "incremental orders vs holdout", guardrails: ["unsubscribe rate", "spam complaint rate <0.1%"], method: "holdout (randomised) — feasible because it's per-user"}
  not_when: ["No consent for marketing email (EU/UK: check the lawful basis)", "Low cart volume (<~50 abandoned carts/month: the holdout can't read; ship the 24 h timing anyway)"]

- id: CRO-SIGNUP-DEFER
  area: conversion
  stage: "signup|onboarding"
  title: Let users experience value before asking them to sign up
  trigger: "SaaS/app where signup is required before any product use AND landing→signup_completed < band OR signup_started→completed upper-CI < 0.6"
  threshold_basis: heuristic
  hypothesis: "Gating value behind signup loses users who would have converted after experiencing the product."
  intervention: ["Move signup after the first value moment (try the tool, see a result, build a first item). Use soft prompts ('save your work') before any hard wall."]
  evidence:
    - {claim: "Duolingo: moving the sign-up screen back a few steps → ~20% increase in DAU. Three soft walls (optional signup prompts) → +8.2% DAU. Hard walls performed significantly worse without soft walls first.", src: SRC-DUOLINGO-FRR-2017, date: "2017-07-17", grade: "B- (company A/B tests; no CIs published)"}
  grade: "B-"
  expected_impact: "Large in one well-known case (~20% DAU); highly product-dependent."
  effort: "M–L"
  measure: {primary: "visitors → activated users (not signups alone)", guardrails: ["signup rate", "spam/abuse of anonymous usage"], method: ba}
  not_when: ["Product has no value without identity (banking, health records)", "Abuse risk from anonymous usage outweighs the benefit"]

- id: CRO-PRICING-TRANSPARENT
  area: conversion
  stage: pricing
  title: Make plans and prices legible; show prices unless sales-led by necessity
  trigger: "pricing page is a top-3 exit page for sessions that viewed it OR 'contact us' is the only price path for a self-serve-size product OR exit-survey mentions price confusion"
  threshold_basis: heuristic
  hypothesis: "Visitors who can't work out what it costs or which plan fits will leave rather than ask."
  intervention: ["Show prices and what each plan includes in plain language. Highlight one recommended plan. Show the total including mandatory fees. Use an FAQ for billing questions."]
  evidence:
    - {claim: "Showing prices vs 'contact sales', annual defaults: no reliable controlled figure found (searched).", src: UNVERIFIED, grade: "—"}
    - {claim: "In a randomised test, a 'Recommended' label alone had no significant effect (18.1% vs 16.7%, p=0.39). Don't expect labels to do the work.", src: SRC-LUGURI-2021, date: "2021", grade: "A-"}
    - {claim: "Decoy/attraction effects are fragile: in replications with realistic (non-numeric) descriptions the effect largely disappears (11 of 91 attempts reliable).", src: SRC-DECOY-REPLICATION-2014, date: "2014", grade: "A/B (contested)"}
  grade: C
  expected_impact: "No reliable figure. Treat as removing a blocker surfaced by qual, not as a lift prediction."
  effort: "S–M"
  measure: {primary: "pricing view → signup/checkout", method: ba}
  not_when: ["Enterprise deals with custom pricing where price disclosure harms negotiation (still describe the starting price)"]

- id: CRO-TRIAL-MODEL
  area: conversion
  stage: "pricing|signup"
  title: Choose the trial/freemium model by paying customers per 1,000 visitors, not by signup rate
  trigger: "SaaS AND (signup→paid below band for its model OR visitor→signup below band) AND ≥ 3 months of trial cohorts"
  threshold_basis: sourced
  hypothesis: "The acquisition model (card-required trial vs no-card trial vs freemium) sets a trade-off between volume and intent. Optimising either rate alone misleads."
  intervention: ["Compute paying customers per 1,000 visitors for the current model. If it's well below the reference for the alternative model, test the alternative on a slice of traffic or for a time-boxed period."]
  evidence:
    - {claim: "Survey of 200 products (Jan 2026): visitor→signup ~3.5% (card-required trial), 4.5% (no-card trial), 9% (freemium). Signup→paid 30% / 8% / 5.5%. ≈10.5 / 3.6 / 5 paying per 1,000 visitors.", src: SRC-CHARTMOGUL-CONVERSION-2026, date: "2026-03-18", grade: "C [vendor, self-reported]"}
    - {claim: "Opt-in trial: 8.5% visitor→trial, 18.2% trial→paid. Opt-out (card): 2.5% and 48.8%. Freemium: 13.3% and 2.6% (86 clients, 2022–2025).", src: SRC-FIRSTPAGESAGE-TRIAL-2025, date: "2025-09-05", grade: "C/D [vendor]"}
    - {claim: "Free-to-paid good/great: freemium self-serve 3–5% / 6–8%; free trial 8–12% / 15–25% (1,000+ B2B products).", src: SRC-LENNY-FREE2PAID-2023, date: "2023-08-01", grade: C}
  grade: C
  expected_impact: "Model-level differences of ~2–3x in paying customers per visitor in survey data. Highly context-dependent."
  effort: L
  measure: {primary: "paying customers per 1,000 visitors (cohort-matched)", guardrails: ["refunds/chargebacks", "month-2 retention of paid"], method: "ba by cohort (time-boxed)", min_duration: "≥1 full trial length + 30 days"}
  not_when: ["<~100 trial starts per month (can't read signup→paid reliably; decide from qual + references)"]

- id: CRO-CHARM-PRICING
  area: conversion
  stage: pricing
  title: Test 9-endings and left-digit thresholds on new price points
  trigger: "new product or price change being set AND price just above a round number (e.g. 20.00 vs 19.00)"
  threshold_basis: sourced
  hypothesis: "Left-digit bias raises demand for prices just below a round threshold."
  intervention: ["When setting a new price, consider a 9-ending or a price just below the left-digit threshold."]
  evidence:
    - {claim: "Three randomised mail-order field experiments: $9 endings increased demand in all three; strongest for new items, weaker alongside 'Sale' cues.", src: SRC-ANDERSON-SIMESTER-2003, date: "2003", grade: "A-/B"}
    - {claim: "Left-digit bias in 22M+ used-car sales: discontinuous price drops at each 10,000-mile threshold.", src: SRC-LACETERA-2012, date: "2012", grade: B}
  grade: "A-/B"
  expected_impact: "Real but modest; no reliable % for digital products. Do not promise a number. Classified as minor unless price is otherwise being changed."
  effort: S
  measure: {primary: "conversion and revenue per visitor", method: ba}
  not_when: ["Premium/luxury positioning where round prices signal quality (no strong evidence either way; use judgement)"]

- id: CRO-NO-DARK-PATTERNS
  area: conversion
  stage: all
  title: Remove fake urgency, fake scarcity, hidden fees and obstruction (guard play)
  trigger: "countdown timers or 'only N left' not tied to real inventory/deadlines; pre-ticked add-ons; fees added late; cancellation harder than signup"
  threshold_basis: sourced
  hypothesis: "Deceptive patterns create legal risk and erode trust. Fake urgency didn't even lift conversion in the best controlled test."
  intervention: ["Replace fake timers and scarcity with real information (actual stock, real sale end dates). Disclose all fees up front. Make cancellation as easy as signup."]
  evidence:
    - {claim: "Randomised (n=3,777): scarcity/countdown 14.3% vs 14.8% control (p=0.78, no effect); hidden information 30.1% vs 14.8%; obstruction 23.6% vs 16.7%. Aggressive patterns caused a backlash in mood.", src: SRC-LUGURI-2021, date: "2021", grade: "A-"}
    - {claim: "Qubit: scarcity +2.9% and urgency +1.5% RPV, but these were REAL stock/deadline messages sold by the vendor. This supports honest urgency only.", src: SRC-QUBIT-2017, date: "2017-06-22", grade: "B [vendor]"}
    - {claim: "1,818 dark-pattern instances on 1,254 of ~11k shopping sites; 234 outright deceptive; 22 vendors sell them as turnkey products.", src: SRC-MATHUR-2019, date: "2019", grade: B}
    - {claim: "FTC 2022 staff report names fake countdown timers. UK DMCC Act enables direct CMA fines up to 10% of turnover; the CMA is investigating misleading time-limited offers. The US click-to-cancel rule was vacated (8th Cir., 2025-07-08), but ROSCA is still enforced.", src: [SRC-FTC-DARKPATTERNS-2022, SRC-UK-DMCC-2026, SRC-FTC-CLICK2CANCEL-VACATED-2025], date: "2022–2026", grade: "A (law)"}
  grade: "A-"
  expected_impact: "Risk reduction. Expect no conversion loss from removing fake timers (no effect measured)."
  effort: S
  measure: {primary: "conversion (expect flat)", guardrails: ["refund/chargeback rate", "complaints"], method: ba}
  not_when: []

- id: CRO-MOBILE-GAP
  area: conversion
  stage: all
  title: Run a mobile-specific audit when mobile converts far below desktop
  trigger: "device_mix.mobile >= 0.4 AND conv_rate[mobile] / conv_rate[desktop] < 0.5 (Wilson CIs non-overlapping) — large-site reference ratio ≈0.6"
  threshold_basis: "sourced (reference ratio) / heuristic (0.5 cut-off)"
  hypothesis: "Some mobile-specific friction (layout, inputs, performance, hidden navigation) is suppressing mobile conversion beyond the normal intent gap."
  intervention:
    - "Find the step where the mobile/desktop gap opens (funnel by device)."
    - "Watch mobile replays of that step. Check PERF-* on mobile p75, CRO-FORM-MOBILE-INPUTS, UX-TOUCH-TARGETS and sticky elements covering CTAs."
  evidence:
    - {claim: "Large-site benchmark (99bn sessions, Q4 2025): desktop converts 3.4% vs mobile ~2.0%; mobile ≈70% of visits; returning 2.9% vs new 1.7%.", src: SRC-CONTENTSQUARE-2026, date: "2026-02/04", grade: "B [vendor]"}
    - {claim: "Some mobile sites convert less than half as many visitors as desktop; 62% of 138 mobile sites rated mediocre or worse, none 'good'.", src: SRC-BAYMARD-MOBILE-2026, date: "2026", grade: "B/C"}
    - {claim: "Mobile reading comprehension equalled desktop (n=276), so 'mobile users can't read' is not the explanation.", src: SRC-NNG-MOBILE-READ-2016, date: "2016-12-11", grade: "B/C"}
    - {claim: "Worldwide page-view share Oct 2026: mobile 59.9%, desktop 38.5%, tablet 1.6%.", src: SRC-STATCOUNTER-2026, date: "2026-10", grade: B}
  grade: B
  expected_impact: "Closing a gap to the reference ratio is a sizable opportunity because mobile is the majority of traffic; size it with A.6."
  effort: M
  measure: {primary: "conv_rate[mobile] with desktop as control", method: "ba diff-in-diff"}
  not_when: ["The mobile gap matches the reference ratio (~0.6). Part of the gap is intent (research on mobile, buy on desktop)."]

- id: CRO-SITE-SEARCH
  area: conversion
  stage: "browse|product discovery"
  title: Fix zero-result and failed searches
  trigger: "search_zero_result_rate > 0.1 OR searchers' exit rate after a search > non-searchers' OR site has >~50 products/docs and no visible search box"
  threshold_basis: heuristic
  hypothesis: "Users who search have high intent. When search fails, they leave."
  intervention:
    - "Visible search box (not an icon link) on content-heavy sites."
    - "Support synonyms, misspellings, product types and use-case queries. Review the top zero-result queries weekly."
    - "Zero-result page: restate the query, suggest alternatives and categories."
  evidence:
    - {claim: "Sites with search issues by query type: exact 12%, product type 20%, symptom 37%, feature 39%, use-case 43%, compatibility 44%, abbreviation 54%, non-product 66%. 28% of mobile sites offer no autocomplete for misspellings.", src: [SRC-BAYMARD-SEARCH-2026, SRC-BAYMARD-MOBILE-2026], date: "2026", grade: B}
    - {claim: "Old NN/g data: success on first query 51%; almost half of users whose first search failed gave up; replacing a search link with a box raised search use 91%.", src: SRC-NNG-SEARCH-2001, date: "2001-05-12", grade: C}
    - {claim: "'Searchers convert 1.8x' traces to an unlocatable Econsultancy figure via vendor blogs and is a selection effect: it is not evidence that adding search raises conversion.", src: SRC-ADDSEARCH-CLAIM, date: "undated", grade: D}
  grade: "B/C"
  expected_impact: "No reliable causal figure; size by searches × zero-result rate × searcher conversion."
  effort: "S–M"
  measure: {primary: "search → product view → conversion; zero-result rate", method: ba}
  not_when: ["Small catalogues (<~30 items) where navigation is enough"]

- id: CRO-PRODUCT-PAGE-ESSENTIALS
  area: conversion
  stage: product
  title: Answer the buying questions on the product page (cost, delivery date, returns, specs)
  trigger: "product_viewed→cart_item_added below band OR many product pages exit to /returns /shipping /faq"
  threshold_basis: heuristic
  hypothesis: "Shoppers leave to look for missing information and don't come back."
  intervention: ["Add the delivery-date estimate, a link to the returns policy, a total-cost estimate, key specs and size/compatibility details near the buy button."]
  evidence:
    - {claim: "60% of users look for return-policy information on the product page; 44% of sites don't link it from main content; 67% show no total-cost estimate near buy; product pages are mediocre or worse on 52% of desktop sites and 62% of mobile sites.", src: SRC-BAYMARD-PRODUCT-PAGE-2026, date: "2026-03-18", grade: B}
    - {claim: "13% of non-browsing abandoners cite an unsatisfactory returns policy; 20% slow delivery.", src: SRC-BAYMARD-ABANDON-2026, date: "2026-10-28", grade: B}
  grade: B
  expected_impact: "No reliable controlled figure."
  effort: S
  measure: {primary: "product view → add-to-cart", method: ba}
  not_when: []

- id: CRO-OFFER-NOT-PAGE
  area: conversion
  stage: "pricing|checkout"
  title: When the leak is diffuse, test the offer (price, shipping, guarantee, bundle), not the page
  trigger: "A.3 R5 (conversion below band, no single concentrated leak) AND qual/exit-survey points to price/value"
  threshold_basis: heuristic
  hypothesis: "Conversion is limited by the offer's value relative to alternatives, not by UI friction."
  intervention: ["Test a stronger offer: free shipping over a threshold, a risk-free guarantee, a first-order discount for new visitors, a bundle or an entry-level plan. Time-box it and track margin."]
  evidence:
    - {claim: "Meta-analysis of 2,732 tests across 252 e-commerce firms: price promotions and listing/category-page tests have the largest effects. Price promotions work best early in the funnel, shipping promotions late.", src: SRC-MILLER-HOSANAGAR-2020, date: "2020-03", grade: "B (numeric effects not verified here)"}
    - {claim: "Conflicting: Qubit's 'free delivery' category averaged −0.2% RPV. Effects depend on margin and how the offer is presented.", src: SRC-QUBIT-2017, date: "2017-06-22", grade: "B [vendor]"}
    - {claim: "Extra costs are the #1 stated abandonment reason (40%).", src: SRC-BAYMARD-ABANDON-2026, date: "2026-10-28", grade: B}
  grade: B
  expected_impact: "Potentially the largest CRO lever; margin trade-off must be modelled."
  effort: "M (business decision)"
  measure: {primary: "contribution margin per visitor (not conversion alone)", guardrails: ["AOV", "repeat purchase", "refunds"], method: ba}
  not_when: ["Margins can't absorb it", "The problem is comprehension (fix CRO-VALUE-PROP first)"]
```

### B.4 UX/UI plays

```yaml
- id: UX-FRUSTRATION-SIGNALS
  area: ux
  title: Fix the elements where rage clicks or dead clicks cluster
  trigger: "a selector with rage_click or dead_click in >= 2% of sessions viewing that page AND >= 10 distinct sessions in 28d"
  threshold_basis: heuristic
  hypothesis: "Clustered repeated or ineffective clicks mark broken, slow or misleading UI."
  intervention:
    - "Watch 5–10 replays for the selector."
    - "Typical fixes: make the element clickable, or stop it looking clickable; add loading/disabled states; fix slow handlers (INP); fix JS errors behind it."
  evidence:
    - {claim: "Detection definition (adopted): rage = 3 clicks each within 1 s and 30 px of the previous; dead = no DOM mutation within 2.5 s.", src: SRC-POSTHOG-AUTOCAPTURE, date: "2026", grade: "A (definition)"}
    - {claim: "Frustration appears in 35.2% of sessions on large sites (2025 data; 40% in 2024). Cutting rage clicks/page by 1.5 pp is associated with +1 pageview/session (observational).", src: [SRC-CONTENTSQUARE-2026, SRC-CONTENTSQUARE-2025], date: "2025–2026", grade: "B [vendor]"}
    - {claim: "Harrods: checkout rage clicks −50%, abandonment −8% after fixes. Single uncontrolled case.", src: SRC-CONTENTSQUARE-RAGE-BLOG, date: "2025-11-09", grade: "D [vendor]"}
    - {claim: "Lab: induced negative emotion increased cursor distance and DECREASED speed. Speed-based 'thrashed cursor' heuristics may misfire.", src: SRC-HIBBELN-2017, date: "2017", grade: C}
  grade: C
  expected_impact: "Bug-fix class: high prior of improvement for the affected element; magnitude depends on the element's place in the funnel."
  effort: S
  measure: {primary: "rage/dead click rate on the selector", guardrails: ["step conversion"], method: ba}
  not_when: ["Clicks are on intentionally multi-click UI (steppers, carousels, games)"]

- id: UX-JS-ERRORS-FUNNEL
  area: ux
  title: Fix JavaScript errors that occur on funnel pages, especially browser-specific ones
  trigger: "js_error_session_share on a funnel step > 2x site average OR a browser_family with step conversion ~0 while others convert"
  threshold_basis: heuristic
  hypothesis: "Errors break the journey for a subset of users. The counterfactual is 'broken', so fixes have a high prior."
  intervention: ["Group errors by msg_hash × page_type × browser. Fix the ones that co-occur with step exits first."]
  evidence:
    - {claim: "17% of non-browsing abandoners cite 'website had errors/crashed'.", src: SRC-BAYMARD-ABANDON-2026, date: "2026-10-28", grade: B}
    - {claim: "JS errors → conversion: no reliable independent figure (searched).", src: UNVERIFIED, grade: "—"}
    - {claim: "Contentsquare 2026: API errors up 16% YoY; 7.8% of frustrated sessions involve API errors.", src: SRC-CONTENTSQUARE-2026, date: "2026-04-01", grade: "B [vendor]"}
  grade: C
  expected_impact: "Bug-fix class; size = sessions with error at step × (normal step rate − errored step rate)."
  effort: "S–M"
  measure: {primary: "step conversion for affected browser/segment", method: ba}
  not_when: ["Errors come from browser extensions or third-party scripts with no user impact (check co-occurrence with exits)"]

- id: UX-BROKEN-LINKS
  area: ux
  title: Redirect or fix 404s that real users and inbound links hit
  trigger: "not_found_rate > 1% of sessions OR any 404 path with >= 10 sessions/28d OR 404s with external referrers"
  threshold_basis: heuristic
  hypothesis: "Dead ends waste acquired traffic (especially from old inbound links and campaigns)."
  intervention: ["301-redirect retired URLs to the closest equivalent. Fix broken internal links. Make the 404 page useful (search plus top links)."]
  evidence:
    - {claim: "Google: links are used for discovery and as a relevance signal; every page you care about should be linked from at least one other page.", src: SRC-GOOGLE-LINKS, date: "undated", grade: "A (platform doc)"}
  grade: C
  expected_impact: "Recovers the sessions currently lost; count them directly."
  effort: S
  measure: {primary: "404 sessions", method: ops}
  not_when: []

- id: UX-HIDDEN-NAV-DESKTOP
  area: ux
  title: Show primary navigation on desktop instead of hiding it in a hamburger
  trigger: "desktop layout hides primary nav behind a menu icon AND key sections get low entry from navigation"
  threshold_basis: sourced
  hypothesis: "Hidden navigation reduces discoverability and slows tasks, most of all on desktop."
  intervention: ["Show the top-level nav items on desktop. On mobile use 'combo' navigation (top 3–4 items visible plus a menu)."]
  evidence:
    - {claim: "179 participants, 6 live sites: navigation used in 27% of desktop cases when hidden vs 48% visible; content discoverability more than 20% lower with hidden nav; at least 39% slower on desktop, 15% slower on mobile. On mobile, combo nav was used 86% vs hidden 57%.", src: SRC-NNG-HAMBURGER-2016, date: "2016-06-26", grade: B}
  grade: B
  expected_impact: "Task-level usability gains; no conversion figure."
  effort: S
  measure: {primary: "sessions reaching key sections from nav", method: ba}
  not_when: ["Single-purpose landing pages with no navigation need"]

- id: UX-SCANNABLE-CONTENT
  area: ux
  title: Make key pages scannable and plain-language
  trigger: "high-entry content or landing pages with > ~600 words before the first CTA OR scroll_depth median < 50% with the CTA below it OR reading level above grade 9 for a general audience"
  threshold_basis: "sourced (reading level, NN/g) / heuristic (600 words)"
  hypothesis: "Users read ~20% of words. Dense copy hides the value and the next step."
  intervention: ["Meaningful headings (front-load the first two words), bullets, short paragraphs (≤5 sentences), sentences ≤20–25 words, the main point first. Cut, don't add."]
  evidence:
    - {claim: "Users read at most 28% of words on an average page; ~20% is more realistic; half the text is read only on pages of ≤111 words.", src: SRC-NNG-READ-2008, date: "2008-05-05", grade: "B/C"}
    - {claim: "F-pattern scanning is a failure mode caused by unformatted text, not a layout to design for.", src: SRC-NNG-FPATTERN-2017, date: "2017-11-12 (rev. 2026)", grade: "B/C"}
    - {claim: "28% of US adults (26% OECD average) are at literacy Level 1 or below (PIAAC 2023).", src: SRC-PIAAC-2024, date: "2024-12-10", grade: B}
    - {claim: "Plain-language rewrites raised task success for low-literacy users from 46% to 82% and for high-literacy users from 68% to 93%; recommends 6th-grade reading level for homepages and landing pages, 8th elsewhere.", src: SRC-NNG-LOWLIT-2005, date: "2005-03-13", grade: C}
    - {claim: "GOV.UK guidance: split sentences over 25 words; paragraphs of 5 sentences or fewer. The 'reading age 9' rule is not on current GOV.UK pages.", src: SRC-GOVUK-WRITING, date: "undated", grade: C}
  grade: C
  expected_impact: "Usability gains are well evidenced (lab); conversion correlation only (Unbounce). No reliable causal % figure."
  effort: S
  measure: {primary: "scroll reach to CTA; cta_clicked", method: ba}
  not_when: ["Reference documentation that users search within rather than scan for a decision"]

- id: UX-FIRST-SCREEN
  area: ux
  title: Ensure the first screen carries value plus action, and avoid 'false floors'
  trigger: "on a landing template, the primary CTA or value statement sits below the first viewport on mobile OR a full-bleed hero with no content cue makes the page look finished"
  threshold_basis: sourced
  hypothesis: "Attention drops sharply after the first screen. A false floor stops scrolling entirely."
  intervention: ["Put the value proposition and primary CTA in the first viewport. Show a visual cue that content continues. Don't stuff the fold either: keep the first screen focused."]
  evidence:
    - {claim: "57% of viewing time above the fold, 74% in the first two screenfuls, 81% in the first three; the drop after the fold persists (2018 update; 2010: 80%).", src: SRC-NNG-SCROLL-2018, date: "2018-04-15", grade: B}
  grade: B
  expected_impact: "No conversion figure; directional."
  effort: S
  measure: {primary: "cta_clicked; scroll_depth", method: ba}
  not_when: ["Long-form sales pages for considered purchases, where users who scroll are self-qualifying (still keep a CTA in view)"]

- id: UX-CAROUSEL-AUTOPLAY
  area: ux
  title: Replace auto-advancing hero carousels with one static message
  trigger: "landing hero is an auto-rotating carousel"
  threshold_basis: sourced
  hypothesis: "Rotating panels hide most messages from most users and look like ads."
  intervention: ["Use one static hero with the main value proposition. If several panels are unavoidable, advance them only when the user asks."]
  evidence:
    - {claim: "Each panel is visible only ~20% of the time on a 5-panel auto-carousel; moving content harms users with motor or reading difficulties and resembles advertising (banner blindness).", src: [SRC-NNG-CAROUSEL-2013, SRC-NNG-BANNER-2018], date: "2013 / 2018", grade: C}
  grade: C
  expected_impact: "No reliable figure; low effort."
  effort: S
  measure: {primary: "hero CTA clicks", method: ba}
  not_when: []

- id: UX-ACCESSIBILITY-BASICS
  area: ux
  title: Fix the six automated-detectable accessibility failures (contrast, alt, labels, empty links/buttons, lang)
  trigger: "automated audit finds any of: text contrast < 4.5:1, images without alt, inputs without labels, empty links/buttons, missing lang"
  threshold_basis: "sourced (WCAG)"
  hypothesis: "About 1 in 6 people have a significant disability. Basic failures block them, and in the EU/US they create legal exposure."
  intervention: ["Fix contrast (4.5:1 body text, 3:1 large text and UI components), form labels, alt text, link and button names, and the lang attribute. Don't rely on overlay widgets."]
  evidence:
    - {claim: "95.9% of the top 1M home pages have detectable WCAG failures (avg 56.1 errors). Low contrast 83.9%, missing alt 53.1%, missing form labels 51%, empty links 46.3%, empty buttons 30.6%, missing lang 13.5%; these six are 96% of detected errors.", src: SRC-WEBAIM-2026, date: "2026-03-30", grade: B}
    - {claim: "1.3bn people (16%) experience significant disability.", src: SRC-WHO-DISABILITY-2023, date: "2023-03-07", grade: B}
    - {claim: "Conversion effect: NO controlled evidence found. The best RCT (n=131, AA vs non-conformant shop) found no significant usability/UX difference. Click-Away Pound '69% click away' is a self-reported advocacy survey.", src: [SRC-VOLLENWYDER-2023, SRC-CLICKAWAY-2019], date: "2019–2023", grade: "C / D"}
    - {claim: "EAA applies to B2C e-commerce services in the EU from 2025-06-28 (microenterprises providing services are exempt: <10 staff and ≤€2m turnover). US federal website-accessibility suits: 3,117 in 2025 (+27%).", src: [SRC-EAA-2019, SRC-SEYFARTH-2026], date: "2019 / 2026-03-25", grade: "A (law) / B"}
    - {claim: "Sites using accessibility overlay widgets were still sued ~1,416 times in 2025 (vendor count).", src: SRC-USABLENET-2025, date: "2025-12-15", grade: "D [vendor]"}
  grade: "B (prevalence/legal) / C (conversion)"
  expected_impact: "Reach and legal-risk reduction. Do NOT claim a conversion lift."
  effort: "S–M"
  measure: {primary: "automated error count → 0 for the six types", method: ops}
  not_when: []

- id: UX-TOUCH-TARGETS
  area: ux
  title: Make tap targets large enough and well spaced on mobile
  trigger: "mobile CTAs, nav links or form controls smaller than 24×24 CSS px without spacing, OR rage_click/dead_click clusters next to small targets on mobile"
  threshold_basis: "sourced (WCAG 2.2 / platform guidelines)"
  hypothesis: "Small, crowded targets cause mis-taps and frustration."
  intervention: ["Minimum 24×24 CSS px (WCAG 2.2 AA, with the spacing exception). Aim for 44×44 (WCAG AAA, Apple) or 48×48 dp with 8 dp spacing (Android) on primary actions."]
  evidence:
    - {claim: "WCAG 2.2 SC 2.5.8 Target Size (Minimum) 24×24 CSS px (AA); 2.5.5 Enhanced 44×44.", src: SRC-WCAG22-TARGET, date: "2023-10-05 (ed. 2024-12-12)", grade: "A (standard)"}
    - {claim: "Apple HIG 44×44 pt default; Android 48×48 dp with 8 dp spacing.", src: [SRC-APPLE-HIG, SRC-ANDROID-TARGET], date: "undated", grade: C}
  grade: C
  expected_impact: "No conversion figure; low effort."
  effort: S
  measure: {primary: "mobile rage/dead clicks near targets", method: ba}
  not_when: []
```

### B.5 Performance plays

Thresholds (web.dev, current as of 2026-11-09; no threshold changes in 2024–2026): LCP ≤2.5 s good / >4.0 s poor; INP ≤200 ms / >500 ms; CLS ≤0.1 / >0.25; all at p75 per device. A page passes only if all three are good. INP replaced FID on 2024-03-12 (`SRC-WEBDEV-INP-LAUNCH-2024`). Diagnostics: TTFB ≤0.8 s, FCP ≤1.8 s (not Core Web Vitals). `SRC-WEBDEV-VITALS`

Small-sample guard for field data (derived): don't report a device-segment p75 below ~100 page loads (about ±8.5 pp on the share of good loads); ≥400 loads is decision-grade.

```yaml
- id: PERF-LCP-TRIAGE
  area: performance
  title: Fix slow LCP by its dominant subpart, not by compressing images
  trigger: "cwv_p75.LCP[mobile] > 2500 ms (poor > 4000 ms) with ≥100 loads; prioritise templates with the most entries"
  threshold_basis: sourced
  hypothesis: "Slow main content costs engagement and conversion. The cause is usually server time or late discovery, not image bytes."
  intervention:
    - "Read web-vitals attribution subparts:"
    - "  TTFB > ~40% of LCP or > 0.8 s → caching, CDN or hosting (page cache on WordPress/WooCommerce)."
    - "  Resource load delay > 10% → make the LCP resource discoverable in the HTML (no lazy-load, fetchpriority=high, preload a CSS background)."
    - "  Render delay > 10% → remove render-blocking CSS/JS and client-only rendering of the hero."
    - "  Compress or resize only when load duration dominates."
  evidence:
    - {claim: "Bing slowdown experiment: every 100 ms → ~0.6% revenue.", src: [SRC-KOHAVI-SCALE-2013, SRC-KOHAVI-HBR-2017], date: "2013 / 2017", grade: "A (direction) / C (magnitude transfer)"}
    - {claim: "Google: +100–400 ms delays cut searches/user by 0.2–0.6%; effects grew with exposure and persisted after removal.", src: SRC-BRUTLAG-2009, date: "2009-06-22", grade: A}
    - {claim: "Vodafone A/B (50/50, ~34k visits/day/variant): LCP 8.3 s → 5.7 s (−31%) → +8% sales, +15% lead-to-visit. Both arms were 'poor', so benefits look continuous, not tied to the 2.5 s line.", src: SRC-WEBDEV-VODAFONE, date: "2021-03-17", grade: B}
    - {claim: "Poor-LCP origins: median p75 TTFB 2,270 ms and resource load delay 1,290 ms vs load duration 350 ms; 'image download time is almost never the bottleneck'.", src: SRC-WEBDEV-LCP-MISCONCEPTIONS, date: "2024-08-20", grade: B}
    - {claim: "Only 22.9% of WordPress (12.1% WooCommerce, 15.2% Elementor) origins have good mobile TTFB vs 83.8% Shopify (Sept 2026 CrUX).", src: SRC-HTTPARCHIVE-TECHREPORT-2026, date: "2026-09", grade: "B (descriptive)"}
    - {claim: "Deloitte 'Milliseconds Make Millions' (0.1 s → +8.4% retail conversions) used hourly LAB Lighthouse data, deprecated metrics and log regression on natural fluctuations, and dropped contradictory desktop results. Not causal; do not cite as an effect size.", src: SRC-DELOITTE-2020, date: "2020-03", grade: C}
    - {claim: "Subpart targets: TTFB ~40%, resource load delay <10%, load duration ~40%, render delay <10% of LCP (guidelines, not rules).", src: SRC-WEBDEV-OPTIMIZE-LCP, date: "2025-03-31", grade: C}
    - {claim: "Do-not-cite list: Google/SOASTA 'bounce +32% from 1s→3s' is a neural-net prediction with unpublished method; '24% less abandonment' (Chromium 2020) measures leaving before first paint only.", src: [SRC-GOOGLE-SOASTA-2017, SRC-CHROMIUM-SCIENCE-2020], date: "2017 / 2020", grade: "C-/D"}
    - {claim: "Test on a mid-tier Android profile: low-end Android single-core CPU ~9x slower than current iPhones; p75 network ~9 Mbps / 100 ms RTT.", src: SRC-RUSSELL-GAP-2026, date: "2025-11-24", grade: C}
    - {claim: "Google: CWV 'are used by our ranking systems' but there is 'no single signal'; relevant content wins even with sub-par experience; perfect scores 'just for SEO' may not be the best use of time.", src: SRC-GOOGLE-PAGE-EXPERIENCE, date: "2026-09-22", grade: "C (official)"}
  grade: "A (that speed matters) / B (fix method)"
  expected_impact: "Direction well established. Magnitude on small sites is unmeasurable (a +10% lift on 2% needs ~78k sessions per arm); report the LCP change as the outcome and the business effect as expected, not proven."
  effort: "S–M"
  measure: {primary: "LCP p75 by device (field RUM)", guardrails: ["conversion", "CLS"], method: ba, min_sample: "≥100 loads per segment per period (≥400 for decisions)"}
  not_when: ["LCP already good on the converting templates: chasing a perfect score 'just for SEO' is discouraged by Google itself"]

- id: PERF-LCP-IMAGE-PRIORITY
  area: performance
  title: Stop lazy-loading the LCP image and give it fetchpriority=high
  trigger: "LCP element is an <img> with loading=lazy OR LCP resource load delay > 10% of LCP"
  threshold_basis: sourced
  hypothesis: "The hero image is discovered or requested late."
  intervention: ["Remove loading=lazy from above-the-fold images; add fetchpriority='high' to the LCP image; ensure it's in the initial HTML (not injected by JS)."]
  evidence:
    - {claim: "~16–17% of pages lazy-load their LCP image; only ~17% use fetchpriority=high on it.", src: SRC-ALMANAC-PERF-2025, date: "2026-01-15", grade: B}
    - {claim: "Controlled lab test (WordPress): not lazy-loading above-the-fold images cut LCP 14–18% on archive pages, ~1% on single posts.", src: SRC-WEBDEV-LCP-LAZY, date: "2021-06", grade: B}
    - {claim: "Etsy: fetchpriority → 4% LCP improvement; Google Flights lab test 2.6 s → 1.9 s.", src: [SRC-OSMANI-FETCHPRIORITY-2022, SRC-WEBDEV-FETCHPRIORITY], date: "2022", grade: "B- / C"}
  grade: B
  expected_impact: "LCP −4% to −18% on affected templates; cheap."
  effort: S
  measure: {primary: "LCP p75", method: ba}
  not_when: ["The LCP element is text (no image)"]

- id: PERF-INP-THIRD-PARTY
  area: performance
  title: Cut main-thread work (third-party tags first) when interactions are slow
  trigger: "cwv_p75.INP[device] > 200 ms (poor > 500 ms) with ≥100 interactions OR dead/rage clicks on controls with slow handlers"
  threshold_basis: sourced
  hypothesis: "Heavy JS (tag managers, chat widgets, consent managers, framework hydration) delays responses to taps and clicks."
  intervention: ["Audit third-party scripts (remove, defer, load on interaction). Break up long tasks (yield to the main thread). Use LoAF attribution to find offending scripts. Check framework hydration cost."]
  evidence:
    - {claim: "Trendyol A/B: INP −50% → +1% CTR to product detail pages.", src: SRC-WEBDEV-TRENDYOL, date: "2023-12-11", grade: "B-"}
    - {claim: "Lab main-thread time per page: GTM ~1,066 ms, Intercom ~1,433 ms, Hotjar ~732 ms, consent managers ~398–763 ms; third parties ≈57% of script execution time.", src: SRC-THIRD-PARTY-WEB-2024, date: "2024-07", grade: "B (lab)"}
    - {claim: "Next.js origins pass CWV on mobile only 35.7% (INP good 59.7%) vs WordPress 48.3% (INP good 90.3%), Sept 2026. Descriptive and confounded.", src: SRC-HTTPARCHIVE-TECHREPORT-2026, date: "2026-09", grade: B}
    - {claim: "redBus INP 870 → ~360 ms → 'sales +7%' (method not described).", src: SRC-WEBDEV-REDBUS, date: "2023-05-10", grade: "C/D"}
    - {claim: "Median page ships 632 KB of JS on mobile (2025); 90%+ of pages use third parties.", src: SRC-ALMANAC-PAGEWEIGHT-2025, date: "2026-01-15", grade: B}
  grade: B
  expected_impact: "Small but real interaction-level gains in the one A/B case (+1% CTR); larger when INP is 'poor'."
  effort: M
  measure: {primary: "INP p75 by device (field only — lab TBT is a weak proxy)", method: ba}
  not_when: ["INP already good; desktop-only sites (97.6% of origins good on desktop)"]

- id: PERF-CLS-RESERVE-SPACE
  area: performance
  title: Stop layout shifts by sizing media and reserving space for late content
  trigger: "cwv_p75.CLS[device] > 0.1 (poor > 0.25) — check desktop separately (desktop CLS is worse than mobile)"
  threshold_basis: sourced
  hypothesis: "Content jumping under the user's finger causes mis-clicks and abandonment."
  intervention: ["width/height or aspect-ratio on all images and video; reserve slots for ads, embeds, banners and consent bars; avoid inserting content above existing content; use font-display and fallback font metrics."]
  evidence:
    - {claim: "Rakuten 24 A/B (1 month, 50/50, one landing page): CLS −92.7% (plus small FCP/TTFB gains) → revenue/visitor +53.4%, conversion +33.1%. Statistics not reported.", src: SRC-WEBDEV-RAKUTEN, date: "2022-08-24", grade: "B-"}
    - {claim: "Yahoo! JAPAN News: CLS ~0.2 → 0 → +15.1% pageviews/session (before/after).", src: SRC-WEBDEV-YAHOOJP, date: "2021-03-09", grade: C}
    - {claim: "62% of mobile pages have ≥1 unsized image; desktop CLS good on 74.6% of origins vs 83.4% mobile.", src: [SRC-ALMANAC-PERF-2025, SRC-HTTPARCHIVE-TECHREPORT-2026], date: "2026", grade: B}
  grade: "B-"
  expected_impact: "One A/B with very large reported lifts (treat with Twyman's-law caution); usually modest."
  effort: S
  measure: {primary: "CLS p75 by device", method: ba}
  not_when: []

- id: PERF-BFCACHE
  area: performance
  title: Make pages eligible for the back/forward cache
  trigger: "site uses unload handlers OR sends Cache-Control: no-store on public HTML"
  threshold_basis: sourced
  hypothesis: "Back/forward navigations (common on listing→detail browsing) reload from scratch instead of restoring instantly."
  intervention: ["Remove unload handlers (use pagehide/visibilitychange); drop no-store on public pages. Keep the snippet's pageshow(persisted) handling so restores still count."]
  evidence:
    - {claim: "1 in 10 desktop and 1 in 5 mobile navigations are back/forward; main blockers are unload handlers and Cache-Control: no-store.", src: SRC-WEBDEV-BFCACHE, date: "2026-10-16", grade: "B (Chrome telemetry)"}
    - {claim: "no-store on 23% of sites; unload handlers on ~10% (20–28% of top-1k sites).", src: SRC-ALMANAC-PERF-2025, date: "2026-01-15", grade: B}
  grade: B
  expected_impact: "Instant back navigations for up to ~20% of mobile navigations; no conversion figure."
  effort: S
  measure: {primary: "share of back_forward navigations restored from bfcache (RUM nav_type)", method: ops}
  not_when: ["Pages showing sensitive per-user data where no-store is a deliberate security choice"]

- id: PERF-SPECULATION-RULES
  area: performance
  title: Prefetch likely next pages with Speculation Rules (multi-page sites)
  trigger: "multi-page site (not SPA) without speculation rules AND funnel steps are separate page loads"
  threshold_basis: sourced
  hypothesis: "Prefetching the next page on hover or pointerdown removes most of its load time."
  intervention: ["Add a speculation-rules script (prefetch, 'moderate' eagerness) for same-site links; exclude logout, add-to-cart and other state-changing URLs. WordPress 6.8+ and Shopify include this already."]
  evidence:
    - {claim: "Shopify moving from conservative to moderate prefetch: desktop median LCP −228 ms, TTFB −285 ms; mobile LCP only ~−24 ms; HTML requests +14%.", src: SRC-SHOPIFY-SPECULATION-2026, date: "2026-05-04", grade: B}
    - {claim: "The Permagent snippet already waits for prerenderingchange, so prerendered pages aren't counted until activated.", src: SRC-PERMAGENT-CODE, date: "2026", grade: "—"}
  grade: B
  expected_impact: "~0.2 s faster desktop navigations; little on mobile."
  effort: S
  measure: {primary: "LCP p75 for navigations from prefetch", method: ba}
  not_when: ["SPAs (client routing already)", "Pages with side effects on GET"]

- id: PERF-PLATFORM-HOSTING
  area: performance
  title: Fix server response time (hosting, page cache, CDN) on self-hosted CMS sites
  trigger: "TTFB p75 > 800 ms OR TTFB > 40% of LCP, especially on WordPress/WooCommerce"
  threshold_basis: sourced
  hypothesis: "Uncached server rendering on shared hosting is the dominant LCP cost."
  intervention: ["Full-page caching for anonymous users, a CDN in front of HTML, Early Hints/preconnect for critical origins, a hosting upgrade if needed."]
  evidence:
    - {claim: "WordPress origins: good mobile TTFB 22.9% vs Shopify 83.8% (Sept 2026).", src: SRC-HTTPARCHIVE-TECHREPORT-2026, date: "2026-09", grade: B}
    - {claim: "Field: Shopify Early Hints preloads p75 LCP −100 ms; auto-preconnect −36 ms (vs the commonly claimed 100–500 ms).", src: SRC-SHOPIFY-EARLYHINTS-2026, date: "2026-08-28", grade: B}
  grade: B
  expected_impact: "Often the largest single LCP fix on WordPress (TTFB median 2.27 s in poor-LCP origins)."
  effort: "S–M"
  measure: {primary: "TTFB and LCP p75", method: ba}
  not_when: ["Hosted platforms with good TTFB (Shopify, Wix): look elsewhere"]
```

### B.6 Retention, activation and stickiness plays

All RET-* plays require `user_id` (MEAS-IDENTITY-FOR-RETENTION). Without it the engine must say "retention not measurable" and recommend that play instead.

```yaml
- id: RET-DEFINE-ACTIVATION
  area: retention
  title: Find the activation milestone that predicts retention, then manage to it
  trigger: "identified_users >= ~200 signups AND no activation_reached event defined"
  threshold_basis: "sourced (2x retention rule) / derived (cohort size)"
  hypothesis: "A specific early action (first project created, first order received, 2nd order, invite sent) separates retained from churned users. Driving more users to it improves retention."
  intervention:
    - "Brainstorm 5–10 candidate early actions. For each, compare 30–60-day retention of users who did it within 7–10 days with those who didn't. Pick an action whose users retain ≥2x better AND that the product team can influence."
    - "Treat it as a hypothesis: correlation can be selection (motivated users do everything). Validate by making the action easier and checking that retention follows."
  evidence:
    - {claim: "Activation = % of signups reaching the milestone; a good milestone predicts retention (users who hit it retain ≥2x better) and is actionable. Time-bound definitions: median 10 days, mode 7. Ecommerce example: customers with 2+ orders retained 2x better.", src: [SRC-LENNY-ACTIVATION-RATE-2022, SRC-LENNY-ACTIVATION-METRIC-2022], date: "2022-10-25 / 2022-11-08", grade: C}
    - {claim: "'A good activation metric is causal for your retention, not just correlative.' Method: regress retention on candidates, then experiment.", src: SRC-LENNY-ACTIVATION-METRIC-2022, date: "2022-11-08", grade: C}
    - {claim: "Folklore magic numbers are correlational: Facebook '7 friends in 10 days' (talk, no experiment published); Twitter '~30 follows' (cohort correlation + interviews, no causal test); Slack '2,000 messages' has no primary source.", src: [SRC-TWITTER-ELMAN-2017], date: "2017", grade: D}
    - {claim: "Derived: cohort CI at 20% retention is ±8 pp at n=100, ±4 pp at n=400. Don't pick a metric from cohorts < ~200 users per arm.", src: SRC-THIS-DOC-COMPUTED, date: "2026-11-09", grade: A}
  grade: C
  expected_impact: "Enabling; focuses onboarding work."
  effort: M
  measure: {primary: "activation_rate; retention of activated vs not", method: "cohort analysis"}
  not_when: ["< ~200 signups in the analysis window: choose the milestone from interviews (QUAL-CUSTOMER-INTERVIEWS) and revisit later"]

- id: RET-TIME-TO-VALUE
  area: retention
  stage: onboarding
  title: Shorten the path from signup to first value
  trigger: "activation_rate below band (A.4) OR median hours_since_signup at activation > natural usage interval OR top_leak is between signup_completed and activation_reached"
  threshold_basis: sourced
  hypothesis: "New users churn before they ever experience the core value."
  intervention:
    - "Remove or defer setup steps (sensible defaults, templates, sample data, import)."
    - "Design empty states that show status, teach the next action and link directly to it."
    - "Send the user straight to the activation action after signup."
  evidence:
    - {claim: "Activation benchmarks: median 25% (all products), 30% (SaaS); 60th percentile = good, 80th = great (500+ products, self-reported). Most common levers: simpler onboarding UI, reducing friction, emails/follow-ups, showing value earlier.", src: SRC-LENNY-ACTIVATION-RATE-2022, date: "2022-10-25", grade: C}
    - {claim: "Early retention predicts later retention: 69% of top day-7 performers were also top 3-month performers. Half of products lose >98% of new users by week 2 (2,600+ companies).", src: SRC-AMPLITUDE-BENCH-2025, date: "2025-09/12", grade: "B [vendor]"}
    - {claim: "Empty-state guidelines: communicate status, provide learning cues, give direct paths to key tasks.", src: SRC-NNG-EMPTYSTATE-2021, date: "2021-09-19", grade: C}
    - {claim: "Duolingo: in-app coach +7.2% day-14 retention; moving signup later +~20% DAU.", src: SRC-DUOLINGO-FRR-2017, date: "2017-07-17", grade: "B-"}
  grade: "B-/C"
  expected_impact: "No general figure; activation-rate moves of several points are the realistic target."
  effort: M
  measure: {primary: "activation_rate (7–10 day window), cohort-on-cohort", guardrails: ["D30 retention of activated users (don't 'activate' via a hollow action)"], method: "ba by weekly cohort"}
  not_when: ["Activation already at or above the 60th percentile and retention is still poor → RET-CURVE-NOT-FLATTENING"]

- id: RET-ONBOARDING-TOUR-SHORT
  area: retention
  stage: onboarding
  title: If you use product tours, make them short (≤5 steps) and user-triggered
  trigger: "product tour exists with > 5 steps OR auto-launches on first load"
  threshold_basis: sourced
  hypothesis: "Long, forced tours are skipped; short user-triggered guidance gets completed."
  intervention: ["Cut to ≤4–5 steps focused on the activation action; trigger from a launcher or checklist; add a progress indicator."]
  evidence:
    - {claim: "Tours >5 steps lose >half of users; 4-step tours complete best; self-triggered tours get ~2x engagement; launcher-started tours 67% vs 31% completion; progress indicators +12% completion.", src: SRC-CHAMELEON-2025, date: "2025", grade: "D [vendor]"}
  grade: D
  expected_impact: "Tour completion, not retention; weak evidence that it moves retention."
  effort: S
  measure: {primary: "activation_rate (not tour completion)", method: ba}
  not_when: ["Product is self-explanatory: no tour beats a short tour"]

- id: RET-ACTIVATION-NUDGE
  area: retention
  stage: onboarding
  title: Send a behaviour-triggered message to signups who haven't activated
  trigger: "signups without activation_reached after 24–48 h >= 30% of cohort AND email consent exists"
  threshold_basis: heuristic
  hypothesis: "A timely, specific reminder to complete the first value step recovers some stalled users."
  intervention: ["1–3 triggered emails over the first week, each with one specific next action (deep link). Stop as soon as the user activates. Keep a 10% holdout."]
  evidence:
    - {claim: "'Emails and follow-up communications' are among the most common activation levers reported (survey).", src: SRC-LENNY-ACTIVATION-RATE-2022, date: "2022-10-25", grade: C}
    - {claim: "Measure clicks/actions, not opens: Apple Mail Privacy Protection (from 2021-09-20) preloads tracking pixels; Apple Mail had ~49.8% of opens in Aug 2021.", src: SRC-LITMUS-MPP, date: "2021", grade: B}
    - {claim: "Volume harms: see RET-MESSAGING-VOLUME-GUARD.", src: SRC-LINKEDIN-EMAIL-2016, date: "2016", grade: B}
  grade: C
  expected_impact: "No reliable public controlled figure; measure via holdout."
  effort: S
  measure: {primary: "activation_rate treated vs holdout", guardrails: ["unsubscribe rate", "spam complaints <0.1%"], method: "holdout (per-user randomised)", min_sample: "≥ ~200 users per arm to see ~10 pp differences"}
  not_when: ["No email consent", "Users activate within the first session anyway"]

- id: RET-MESSAGING-VOLUME-GUARD
  area: retention
  title: Cap email and push volume and judge messaging by total active users, not message-attributed sessions
  trigger: "unsubscribe rate per send > ~0.5% OR spam complaints >= 0.1% OR more than 1 promotional message/day to active users OR push opt-outs/uninstalls rising after volume increases"
  threshold_basis: "sourced (0.1/0.3% Gmail/Yahoo) / heuristic (others)"
  hypothesis: "Over-messaging trades short-term clicks for long-term disengagement and deliverability loss."
  intervention: ["Reduce volume to engaged users (they come back anyway). Prioritise high-value messages. Batch notifications. Keep a long-running 1–5% holdout. Evaluate on total weekly active users."]
  evidence:
    - {claim: "LinkedIn: the send-all bucket had 45% more negative responses (unsubscribes and spam reports) than a bucket where ~half the emails were randomly dropped, which lost only 2.6% of page views. Optimiser then sent 22% of emails to daily actives (previously 76%).", src: SRC-LINKEDIN-EMAIL-2016, date: "2016-06/07", grade: B}
    - {claim: "Meta: cutting to fewer, higher-value notifications initially lost visitation, which recovered and became a net gain over ~a year.", src: SRC-META-NOTIF-2022, date: "2022-12-19", grade: "B (via repost)"}
    - {claim: "Randomised (17,500 retail-app users, 5 frequency arms, 7 weeks): higher push frequency → more uninstalls, lower direct open rate.", src: SRC-WOHLLEBE-2021, date: "2021", grade: "B-"}
    - {claim: "Batching notifications 3x/day improved attention and well-being (RCT n=237); removing all notifications raised anxiety/FOMO.", src: SRC-FITZ-2019, date: "2019", grade: "B-"}
    - {claim: "Notification-driven growth lowers DAU/MAU (grows MAU faster than DAU).", src: SRC-CHEN-DAUMAU-2018, date: "2018-07-23", grade: C}
    - {claim: "Pinterest ML notification-volume control (production mid-2017) reduced volume while improving CTR and site engagement (no numbers in abstract).", src: SRC-PINTEREST-NOTIF-2018, date: "2018", grade: "B (abstract)"}
  grade: B
  expected_impact: "Protects deliverability and long-term engagement; short-term click dip of a few % is expected and is not a loss."
  effort: S
  measure: {primary: "weekly active users (all channels) vs holdout", guardrails: ["spam complaint rate", "unsubscribes", "push opt-out"], method: "holdout", min_duration: "≥ 8 weeks (effects emerge slowly)"}
  not_when: ["Transactional messages (receipts, security) — never cap those"]

- id: RET-EMAIL-DELIVERABILITY-COMPLIANCE
  area: retention
  title: Meet Gmail/Yahoo sender rules (authentication, one-click unsubscribe, complaint rate)
  trigger: "site sends marketing/lifecycle email AND (no SPF/DKIM/DMARC alignment OR no RFC 8058 one-click unsubscribe OR complaint rate >= 0.1%)"
  threshold_basis: "sourced (policy)"
  hypothesis: "Non-compliant mail lands in spam, silently killing every email-based retention play."
  intervention: ["SPF + DKIM, DMARC (at least p=none) aligned with From:; List-Unsubscribe one-click; honour within 2 days; keep spam rate < 0.1% and never ≥ 0.3%."]
  evidence:
    - {claim: "Gmail bulk senders (≈5,000+/day to Gmail; status permanent): SPF+DKIM, DMARC ≥ p=none aligned, spam rate < 0.10% target and never ≥ 0.30%, one-click unsubscribe by 2024-06-01, honour within 48 h; enforcement ramps up from Nov 2025.", src: SRC-GMAIL-SENDERS, date: "2024 (updated)", grade: "A (policy)"}
    - {claim: "Yahoo: same core rules; spam < 0.3%; honour unsubscribes within 2 days.", src: SRC-YAHOO-SENDERS, date: "2024", grade: "A (policy)"}
  grade: A
  expected_impact: "Prerequisite; non-compliance can zero out email reach."
  effort: S
  measure: {primary: "Postmaster spam rate; authentication pass rate", method: ops}
  not_when: ["Strict requirements apply above ~5k/day to Gmail; still good practice below"]

- id: RET-HABIT-STREAKS
  area: retention
  title: For daily/weekly-use products, add forgiving habit mechanics (streaks, reminders at the user's usual time)
  trigger: "product's natural frequency is daily or weekly AND CURR-style retention of current users is the weakest state transition"
  threshold_basis: sourced
  hypothesis: "Reinforcing a routine for already-active users compounds into more active users."
  intervention: ["Streak with forgiveness (freeze or earn-back), a reminder near the time of the last session (~23.5 h), milestone celebrations; don't punish a single miss."]
  evidence:
    - {claim: "Duolingo: CURR had ~5x the DAU impact of the next-best lever; leaderboards +17% learning time; share of DAU on 7+ day streaks rose ~3x. Referral program added only +3% new users.", src: SRC-DUOLINGO-LENNY-2023, date: "2023-02-28", grade: B}
    - {claim: "Streak experiments: separating daily goal from streak +3.3% D14 retention; Streak Wager +14% D7; two Streak Freezes +0.38% DAL. 600+ streak experiments run.", src: [SRC-DUOLINGO-STREAK-2020, SRC-DUOLINGO-STREAK-2017, SRC-DUOLINGO-STREAK-2022], date: "2017–2022", grade: B}
    - {claim: "Habit automaticity median 66 days (range 18–254); one missed day didn't materially affect formation (n=82, 39 with good fit). A 2024 review: medians 59–66 days.", src: [SRC-LALLY-2010, SRC-SINGH-2024], date: "2010 / 2024", grade: "C / B-"}
  grade: B
  expected_impact: "Individual mechanics: low single-digit % on retention/DAU in Duolingo's tests; cumulative over many iterations."
  effort: M
  measure: {primary: "current-user retention (active yesterday → active today/this week)", guardrails: ["notification opt-out", "complaints"], method: "holdout where feasible; else ba"}
  not_when: ["Episodic products (tax, travel, B2B monthly workflows): habit loops don't fit their natural frequency"]

- id: RET-CURVE-NOT-FLATTENING
  area: retention
  title: If cohort retention never flattens, stop scaling acquisition and find the retained segment
  trigger: "≥3 monthly cohorts AND period-over-period drop over the last 3 periods not within CI of zero by month 3 (or below the A.4 category band)"
  threshold_basis: "sourced (flattening) / derived (CI test)"
  hypothesis: "There is no product–market fit for the current audience overall, but a sub-segment may retain."
  intervention: ["Segment cohorts by source, use-case, plan and activation. Interview retained users (QUAL-CUSTOMER-INTERVIEWS) and run QUAL-PMF-SURVEY. Narrow targeting/positioning to the segment that flattens. Pause paid acquisition expansion until a segment flattens."]
  evidence:
    - {claim: "'If it flattens off at some point, you have probably found product market fit for some market or audience.'", src: SRC-BALFOUR-PMF-2013, date: "2013-12-11", grade: C}
    - {claim: "Curves usually begin to flatten around M3; rebase to M3 (M12/M3) when early months are noisy; a curve still declining after M3 is a warning sign.", src: SRC-A16Z-RETENTION-2025, date: "2025-09-10", grade: C}
    - {claim: "No meaningful correlation between how well products acquire users and how well they keep them (2,600+ companies).", src: SRC-AMPLITUDE-BENCH-2025, date: "2025-10-02", grade: "B [vendor]"}
    - {claim: "Low retention can be acceptable when acquisition is near-free (SEO, word of mouth).", src: SRC-LENNY-RETENTION-2020, date: "2020-06-09", grade: C}
  grade: C
  expected_impact: "Strategic; prevents spending on acquisition that churns."
  effort: L
  measure: {primary: "retention curve shape per segment", method: "cohort analysis", min_sample: "≥200–400 users per cohort before reading shape; pool weekly→monthly"}
  not_when: ["One-off-purchase businesses where repeat use isn't the model", "Cohorts < ~100 users (read interviews, not curves)"]

- id: RET-COHORT-BY-SOURCE
  area: retention
  title: Compare retention and value by acquisition source and shift effort to sources that keep users
  trigger: "≥2 sources each with ≥100 identified signups in the window AND D30 (or natural-period) retention differs with non-overlapping CIs"
  threshold_basis: derived
  hypothesis: "Channels differ in user intent; optimising for signups favours channels that churn."
  intervention: ["Report per-source signups, activation, D30 retention and revenue per signup. Re-weight content/campaign effort toward retaining sources; fix landing-message match for low-intent ones."]
  evidence:
    - {claim: "Acquisition performance doesn't predict retention (Amplitude 2025).", src: SRC-AMPLITUDE-BENCH-2025, date: "2025-10-02", grade: "B [vendor]"}
    - {claim: "Product–channel fit: 'Products are built to fit with channels. Channels do not mold to products.'", src: SRC-BALFOUR-FOURFITS, date: "undated (c.2017)", grade: C}
  grade: C
  expected_impact: "Reallocation; size via (retained users per signup) × signups by source."
  effort: S
  measure: {primary: "retained users per 100 sessions, by source", method: "cohort analysis"}
  not_when: ["< 100 identified signups per source"]

- id: RET-INVOLUNTARY-CHURN-DUNNING
  area: retention
  title: Recover failed subscription payments (smart retries, card updater, dunning emails)
  trigger: "subscription business AND (payment_failed events untracked OR failed_payment_share of churn > ~20% OR retries/dunning not enabled)"
  threshold_basis: sourced
  hypothesis: "A large slice of churn is customers who never chose to leave."
  intervention: ["Enable processor smart retries and automatic card updater; send a 3–5 email dunning sequence with a one-click update link; in-app banner for past-due accounts; pre-dunning email before card expiry."]
  evidence:
    - {claim: "Involuntary churn ≈ 1.25 of 3.60 points of total churn (≈35%; 33–38% by industry), Recurly network, July 2026 (labels inconsistent: 'annual' but values look monthly).", src: SRC-RECURLY-CHURN-2026, date: "2026-07", grade: "C/D [vendor]"}
    - {claim: "Involuntary = 22% of SaaS churn (B2C 24%, B2B 16%, 35% for prices < $10); Stripe Smart Retries alone recover ~51% of failed payments; dunning emails 1–5 each recover ~1.5–2.8%.", src: SRC-CHURNKEY-2025, date: "2025-11-14", grade: "B-/D [vendor]"}
    - {claim: "Stripe: 'recover 55% of failed payments on average'; default up to 8 retries within 2 weeks; hard declines need a new payment method.", src: [SRC-STRIPE-BILLING, SRC-STRIPE-SMART-RETRIES], date: "2026", grade: "D (claim) / A (docs)"}
    - {claim: "Subscription apps: billing errors cause 28.2% of cancellations on Google Play, 15.1% on App Store.", src: SRC-REVENUECAT-2025, date: "2025", grade: "B [vendor]"}
  grade: C
  expected_impact: "Vendor data put involuntary churn at ~16–38% of churn with ~half recoverable — often the cheapest retention win. Treat magnitudes as vendor claims."
  effort: S
  measure: {primary: "recovered failed payments / failed payments", method: ops}
  not_when: ["Non-subscription businesses"]

- id: RET-ANNUAL-PLAN-OFFER
  area: retention
  title: Offer an annual plan (with a real discount) alongside monthly
  trigger: "subscription with monthly-only billing AND month-1/month-2 churn high"
  threshold_basis: heuristic
  hypothesis: "Annual commitment reduces the number of churn decision points and fits customers who already intend to stay."
  intervention: ["Add an annual option (commonly ~2 months free) with clear renewal reminders; don't auto-default customers into annual without clear disclosure."]
  evidence:
    - {claim: "1-year retention: yearly plans 44.1%, monthly 17.0%, weekly 3.4% (75k apps). Strong SELECTION effect — committed users choose annual; ~30% of annual subscriptions are cancelled (auto-renew off) in month 1.", src: SRC-REVENUECAT-2025, date: "2025", grade: "C [vendor, selection-biased]"}
    - {claim: "ChartMogul: drop at months 11–12 from annual-plan churn.", src: SRC-CHARTMOGUL-RETENTION-2023, date: "2023-11-01", grade: "B [vendor]"}
  grade: C
  expected_impact: "Cash-flow and churn-timing benefit; the causal retention effect is unknown (selection)."
  effort: S
  measure: {primary: "share of new subs on annual; 12-month revenue retention by cohort", method: "ba by cohort"}
  not_when: ["Product's value is uncertain at signup (annual-first raises refunds and complaints)"]

- id: RET-CANCEL-FLOW
  area: retention
  title: Offer pause/downgrade at cancellation — without obstruction
  trigger: "subscription with cancellation as a single button and no alternatives OR cancellation reasons uncollected"
  threshold_basis: heuristic
  hypothesis: "Some cancellers want a cheaper or temporary option; asking 'why' also feeds the roadmap."
  intervention: ["One-question reason survey; pause and downgrade options; then a cancel button as easy as signup."]
  evidence:
    - {claim: "Save-offer and pause effectiveness: no verified figures found.", src: UNVERIFIED, grade: "—"}
    - {claim: "Obstruction raised uptake of a dubious offer in a controlled study (23.6% vs 16.7%), which is exactly why it is regulated; US ROSCA still enforced after click-to-cancel was vacated (2025-07-08); UK DMCC enables CMA fines.", src: [SRC-LUGURI-2021, SRC-FTC-CLICK2CANCEL-VACATED-2025, SRC-UK-DMCC-2026], date: "2021–2026", grade: "A-/A(law)"}
  grade: D
  expected_impact: "No reliable figure."
  effort: S
  measure: {primary: "cancellation completion vs pause/downgrade take-up; reasons distribution", method: ops}
  not_when: ["Any design that makes cancelling harder than signing up"]

- id: RET-RIGHT-ENGAGEMENT-METRIC
  area: retention
  title: Measure stickiness at the product's natural frequency, not DAU/MAU by default
  trigger: "DAU/MAU is the headline engagement metric AND the product isn't a daily-use product"
  threshold_basis: sourced
  hypothesis: "DAU/MAU mislabels healthy weekly/monthly products as failing and rewards notification spam."
  intervention: ["Pick the natural frequency (daily/weekly/monthly); report WAU/MAU or L-ness histograms (days active in last 7/28), plus growth accounting (new, retained, resurrected, churned; quick ratio)."]
  evidence:
    - {claim: "DAU/MAU >20% good, ≥50% world-class for daily products; categories have a natural cadence that rarely changes; wrong metric for episodic high-value products.", src: SRC-CHEN-DAUMAU-2018, date: "2018-07-23", grade: C}
    - {claim: "Choose DAU/WAU/MAU by expected frequency; rolling 28-day windows; L5+/7 and L21+/28; growth = new + resurrected − churned; quick ratio >1; a drop in sessions is the earliest leading indicator of a DAU drop.", src: SRC-SEQUOIA-HEALTH, date: "undated (c.2018)", grade: C}
    - {claim: "Power-user curve (L30 histogram): a 'smile' indicates a daily core.", src: SRC-CHEN-POWERUSER-2018, date: "2018", grade: C}
    - {claim: "Mixpanel 2023 data: average DAU/MAU 37% (Technology 41%, Gaming 27%) — definitions differ from Chen's; don't mix.", src: SRC-MIXPANEL-2024, date: "2024-01-17", grade: "B [vendor]"}
  grade: C
  expected_impact: "Diagnostic correctness."
  effort: S
  measure: {primary: "chosen frequency metric", method: ops}
  not_when: []

- id: RET-GROWTH-ACCOUNTING
  area: retention
  title: Decompose active users into new, retained, resurrected and churned each period
  trigger: "identified active users >= ~100/month (monthly) or >= ~300/week (weekly)"
  threshold_basis: heuristic
  hypothesis: "Flat topline usage can hide high churn offset by acquisition; the decomposition shows which lever is failing."
  intervention: ["Compute per period: new, retained, resurrected, churned; quick ratio = (new + resurrected) / churned. Route: churned large → RET-*; new small → ACQ-*/CRO-*; resurrected small → re-engagement."]
  evidence:
    - {claim: "Growth accounting and the quick ratio (needs > 1 to grow; enterprise SaaS revenue quick ratio > 4 preferred; < 2 suggests high churn).", src: [SRC-HSU-GROWTH-ACCOUNTING, SRC-SEQUOIA-HEALTH], date: "c.2018 (date unverified)", grade: C}
  grade: C
  expected_impact: "Diagnostic."
  effort: S
  measure: {primary: "quick ratio", method: ops}
  not_when: ["No identity (MEAS-IDENTITY-FOR-RETENTION first)"]
```

### B.7 Acquisition plays (kept brief on purpose)

```yaml
- id: ACQ-INDEXATION-FIX
  area: acquisition
  title: Make sure the pages that should earn search traffic are indexable and linked
  trigger: "key landing pages return non-200, carry noindex, are blocked by robots.txt, or have no internal links; OR Search Console shows important pages 'Discovered/Crawled – currently not indexed'"
  threshold_basis: "sourced (platform docs)"
  hypothesis: "Pages Google can't crawl or index get zero organic traffic regardless of quality."
  intervention: ["Fix status codes, noindex, canonical errors and robots rules; link every important page from at least one other page; submit a sitemap."]
  evidence:
    - {claim: "'Every page you care about should have a link from at least one other page on your site.'", src: SRC-GOOGLE-LINKS, date: "undated", grade: "A (platform doc)"}
    - {claim: "AI features have no extra requirements beyond being indexable and eligible for snippets.", src: SRC-GOOGLE-AI-FEATURES, date: "undated", grade: "A (platform doc)"}
    - {claim: "A noindex on the root page also removes the whole origin from CrUX.", src: SRC-CRUX-METHODOLOGY, date: "2024-06-20", grade: A}
  grade: A
  expected_impact: "Binary for affected pages (0 → eligible); needle-moving only if those pages target queries with demand."
  effort: S
  measure: {primary: "indexed key pages; organic landings on them", method: ba}
  not_when: []

- id: ACQ-DEMAND-LED-CONTENT
  area: acquisition
  title: Create or improve pages for queries with demonstrated demand and intent you can satisfy
  trigger: "organic share < ~20% for a content-led business OR Search Console shows impressions with low position (8–20) on relevant queries OR no page targets the main commercial/problem queries"
  threshold_basis: heuristic
  hypothesis: "Most pages get no search traffic because nobody searches for them, they lack links, or they mismatch intent."
  intervention: ["Pick queries with impressions/demand (Search Console, keyword tools) that match what the product solves; build one strong page per intent (comparison, alternative-to, how-to, tool/calculator); earn a few relevant referring domains."]
  evidence:
    - {claim: "96.55% of ~14bn pages get zero Google traffic; causes: no search demand, no backlinks, mismatched intent.", src: SRC-AHREFS-ZERO-TRAFFIC-2023, date: "2023-12-01", grade: "B [vendor]"}
    - {claim: "76.1% of AI Overview citations rank in Google's top 10 — ordinary rankings remain the route into AI answers.", src: SRC-AHREFS-AIO-CITATIONS-2025, date: "2025-07-21", grade: "B [vendor]"}
    - {claim: "Content length alone doesn't matter for ranking; E-E-A-T isn't a ranking factor itself.", src: SRC-GOOGLE-SEO-STARTER, date: "undated", grade: "A (platform doc)"}
    - {claim: "Google AI-search guidance: unique content that meets people's needs, crawlable/indexable pages, good page experience; measure the value of visits not just clicks. Helpful-content system folded into core ranking (Mar 2024).", src: [SRC-GOOGLE-AI-GUIDE-2025, SRC-GOOGLE-RANKING-SYSTEMS], date: "2025-05-21 / 2025-12-10", grade: "A (platform)"}
  grade: B
  expected_impact: "Compounding but slow (months); size from query impressions × achievable CTR (discounted for AI Overviews)."
  effort: "M–L"
  measure: {primary: "organic sessions to new pages; their conversion", method: ba, min_duration: "8–12 weeks"}
  not_when: ["Conversion or retention is the bottleneck (A.3): more traffic into a leaking funnel"]

- id: ACQ-AIO-EXPOSURE
  area: acquisition
  title: Discount informational-query traffic and shift to queries where a click is still needed
  trigger: "organic clicks falling while impressions stable/rising on informational queries OR organic share > 50% concentrated on how-to/definition pages"
  threshold_basis: sourced
  hypothesis: "AI Overviews/AI Mode answer informational queries on the results page, reducing clicks."
  intervention: ["Re-weight content toward transactional, comparison, tool and brand queries; make informational pages lead to a product action; build brand/navigational demand (newsletter, community, PR)."]
  evidence:
    - {claim: "Users clicked a traditional result on 8% of visits with an AI summary vs 15% without; 1% clicked a link in the summary; 26% ended browsing vs 16%; AI summary on ~18% of searches (900 US adults, Mar 2025).", src: SRC-PEW-AIO-2025, date: "2025-07-22", grade: B}
    - {claim: "Position-1 CTR 34.5% lower with AIO (Mar 2025) → ~58% lower (Dec 2025 update).", src: [SRC-AHREFS-AIO-CTR-2025, SRC-AHREFS-AIO-CTR-2026], date: "2025-04-17 / 2026-02-04", grade: "B [vendor]"}
    - {claim: "Seer: organic CTR on AIO queries 1.76% → 0.61% (−61%) Jun 2024→Sep 2025; also −41% without AIO; brands cited in AIO got 35% more organic clicks (correlational).", src: SRC-SEER-AIO-CTR-2025, date: "2025-11-04", grade: "B/C"}
    - {claim: "AIO prevalence: Semrush 6.5% (Jan 2025) → 24.6% peak (Jul) → 15.7% (Nov 2025); informational share of AIO triggers fell 91% → 57%. Conductor 25.1% (US, Sep–Oct 2025).", src: [SRC-SEMRUSH-AIO-2025, SRC-CONDUCTOR-2026], date: "2025-12-15", grade: "B [vendor]"}
    - {claim: "Google: total organic clicks 'relatively stable' with 'slightly more quality clicks' (no data).", src: SRC-GOOGLE-REID-2025, date: "2025-08-06", grade: "D (self-interested)"}
    - {claim: "Reach: AI Overviews 2bn+ monthly users in 200+ countries (Q2 2025); AI Mode 75M+ DAU, global in 40 languages (Q3 2025).", src: SRC-GOOGLE-EARNINGS-2025-26, date: "2025-07-23 / 2025-10-29", grade: "A (claim)"}
    - {claim: "Users still default to Google and cross-check AI answers (qualitative, n=9); AI summaries 'answer the question before you ever reach the source'.", src: [SRC-NNG-AISEARCH-2025, SRC-NNG-STATEUX-2026], date: "2025-08-15 / 2026-01-16", grade: C}
    - {claim: "Publisher example: Chegg non-subscriber traffic −49% YoY in Jan 2025, attributed by Chegg to AI Overviews.", src: SRC-CHEGG-2025, date: "2025-02-24", grade: C}
  grade: B
  expected_impact: "Protects against a 35–60% CTR erosion on exposed informational queries."
  effort: M
  measure: {primary: "organic clicks by query intent class", method: ba}
  not_when: ["Site's organic traffic is mostly brand/navigational"]

- id: ACQ-AI-REFERRALS
  area: acquisition
  title: Track AI-assistant referrals as a channel; earn citations through ordinary rankings and clear facts
  trigger: "ai_referral_share > 0 OR competitor/category queries in assistants mention rivals"
  threshold_basis: heuristic
  hypothesis: "AI assistants are a small but growing, often high-intent referral source."
  intervention: ["Classify (MEAS-ATTRIBUTION-HYGIENE); ensure pages that answer 'best X for Y' / pricing / comparison questions are indexable, factual and current. Do not buy 'GEO' gimmicks (llms.txt, special schema)."]
  evidence:
    - {claim: "AI referrals: 0.17% of visitors on average (3,000 sites, Feb 2025); 1.08% of sessions (1,215 enterprise domains, May–Sep 2025); ChatGPT ≈50–87% of them.", src: [SRC-AHREFS-AITRAFFIC-2025, SRC-CONDUCTOR-2026], date: "2025–2026", grade: "B [vendor]"}
    - {claim: "Adobe retail: AI referrals converted 38% worse (Mar 2025) → 42% better (Mar 2026); +393% YoY in Q1 2026.", src: SRC-ADOBE-AI-2026, date: "2026-04-16", grade: "B [vendor]"}
    - {claim: "Google: 'no additional requirements… no special schema.org structured data… don't need to create new machine readable files, AI text files'.", src: SRC-GOOGLE-AI-FEATURES, date: "undated", grade: "A (platform doc)"}
    - {claim: "Crawl-to-refer ratios (Cloudflare, Jul 2025): Anthropic ~38,000:1, OpenAI ~1,100:1, Perplexity ~195:1, Google ~5:1 — AI crawling far exceeds referral value.", src: SRC-CLOUDFLARE-CRAWL-2025, date: "2025-08-29", grade: "B [vendor]"}
  grade: B
  expected_impact: "Small volume (≈0.2–1% of sessions); at 1,000 sessions/month that is ~2–11 sessions, too few to judge AI-referral conversion."
  effort: S
  measure: {primary: "AI-referral sessions and conversions (floor)", method: ops}
  not_when: []

- id: ACQ-META-TWEAKS-DEPRIORITISE
  area: acquisition
  title: "Anti-play: don't lead with title/meta-description/keyword tweaks"
  trigger: "candidate recommendation is a title, meta description, keyword or alt-text-for-SEO change on a page that is already indexed"
  threshold_basis: sourced
  hypothesis: "Google rewrites most snippets and titles; such tweaks rarely move traffic."
  intervention: ["Down-rank to 'minor'. Only recommend when (a) a title is missing/duplicated site-wide, (b) titles exceed ~70 chars (rewritten ~99.9%), or (c) a high-impression page has CTR far below its position's norm."]
  evidence:
    - {claim: "Google rewrote 61.6% of 80,959 titles (Q1 2022); rewrites least common at 51–60 chars; ~99.9% above 70 chars.", src: SRC-ZYPPY-TITLES-2022, date: "2022", grade: "B/C"}
    - {claim: "Meta descriptions rewritten 62.78% of the time (20k keywords); Google uses the meta description only 'occasionally'; keywords meta not used.", src: [SRC-AHREFS-META-2020, SRC-GOOGLE-SEO-STARTER], date: "2020 / undated", grade: "B/C / A"}
  grade: B
  expected_impact: "Minor (by evidence)."
  effort: S
  measure: {primary: "Search Console CTR for the page", method: ba}
  not_when: []

- id: ACQ-MESSAGE-MATCH
  area: acquisition
  title: Match the landing page to the promise of the ad, post or link that brought the visitor
  trigger: "a source/campaign with ≥100 sessions whose landing bounce upper-CI is far above the same page's other sources OR conversion lower-CI ~0"
  threshold_basis: heuristic
  hypothesis: "Visitors arriving with a specific expectation leave when the page doesn't confirm it immediately."
  intervention: ["Point campaigns to the most specific page; echo the ad's promise in the headline; or create a dedicated landing page per major campaign."]
  evidence:
    - {claim: "Message match / dedicated landing pages: no controlled or large-sample figure found (searched).", src: UNVERIFIED, grade: "—"}
    - {claim: "First ~10 s carry the highest exit probability.", src: SRC-LIU-DWELL-2010, date: "2010", grade: B}
  grade: D
  expected_impact: "No reliable figure; check source-level bounce gap."
  effort: S
  measure: {primary: "campaign landing → next step", method: ba}
  not_when: []

- id: ACQ-REFERRAL-LOOP
  area: acquisition
  title: Build a product-native sharing/invite loop only once retention is solid
  trigger: "RETENTION not the bottleneck AND product has an inherently shareable output (documents, results, invites, user-generated pages)"
  threshold_basis: heuristic
  hypothesis: "Loops where users' output brings new users compound; bolt-on referral bonuses rarely do."
  intervention: ["Make outputs shareable with attribution (made-with links, invite-to-collaborate, public pages); measure new users per active user per period."]
  evidence:
    - {claim: "Growth loops: fastest-growing products run on 1–2 major loops where output is reinvested as input.", src: SRC-REFORGE-LOOPS-2018, date: "2018-07-31", grade: C}
    - {claim: "Duolingo's referral program added only +3% new users — bolt-on referral incentives are often minor.", src: SRC-DUOLINGO-LENNY-2023, date: "2023-02-28", grade: B}
  grade: C
  expected_impact: "Bolt-on referral: small (Duolingo +3%). Native loops: potentially large but product-specific."
  effort: "M–L"
  measure: {primary: "new users attributed to shares/invites per active user", method: ba}
  not_when: ["Retention curve not flattening (loops amplify churn too)"]
```

---

## Part C — Minor vs needle-moving: how to tell them apart

### C.1 What the controlled-experiment evidence says about effect sizes

| Finding | Number | Source (grade) |
|---|---|---|
| Typical A/B lift is near zero | Median lift 0.08% across 1,001 tests. 33.5% significant winners. Winners' median 7.5% (inflated by selection). | `SRC-GEORGIEV-1001-2022` (B) |
| Most revenue effects are tiny | 90% of 6,700 e-commerce experiments moved revenue less than ±1.2%. Only 8 of 29 treatment types had a >50% chance of a positive effect. | `SRC-QUBIT-2017` (B, vendor) |
| Cosmetic changes average zero or below | Colour 0.0%, buttons −0.2%, CTA wording −0.3%, back-to-top −0.4%, sticky nav −0.7%, mobile nav changes −1.7% (mean RPV) | `SRC-QUBIT-2017` (B, vendor) |
| Psychology and value changes do better | Scarcity (real) +2.9%, social proof +2.3%, urgency (real) +1.5%, abandonment recovery +1.1% | `SRC-QUBIT-2017` (B, vendor) |
| Most ideas fail even at the best companies | 8–33% success; ~12% on the Optimizely and Spotify platforms | `SRC-KOHAVI-BUSTERS-2022`, `SRC-OPTIMIZELY-127K-2023`, `SRC-SPOTIFY-WINRATE-2026` (B) |
| Wins are small once diluted | Bing successes improve key metrics 0.1–1.0%. Airbnb's average successful test ≈ +0.3% conversion. | `SRC-KOHAVI-RULES-2014`, `SRC-KOHAVI-MDE-2023` (B/C) |
| Big wins exist but are rare | Bing: ~1 in 500 experiments has a big impact; the +12% ad-title change happens "once every few years". Fat tails: the top 2% of ideas produced 74.8% of the gains. | `SRC-KOHAVI-RULES-2014`, `SRC-KOHAVI-HBR-2017`, `SRC-AZEVEDO-2020` (B) |
| Bolder and multi-variant tests win more often | Expected impact 1.57% (2 arms) → 5.50% (4 arms). The top 5% of uplifts involve larger code changes (correlational). | `SRC-OPTIMIZELY-127K-2023` (B−/C, vendor) |
| Clicks move; outcomes resist | "Reducing abandonment is hard, shifting clicks is easy". CTA-click goals show 8.9% expected impact vs 0.4% for revenue. | `SRC-KOHAVI-RULES-2014` (B), `SRC-OPTIMIZELY-127K-2023` (B−) |
| Famous huge lifts don't replicate | Rounded button corners "+55% CTR" retested with >2,000× the users: about 100× smaller, CI includes 0. A "337%" case was 3 vs 12 conversions. | `SRC-KOHAVI-CORNERS-2026` (A), `SRC-KOHAVI-BUSTERS-2022` (B) |
| Fake urgency doesn't work even short-term | Countdown/scarcity 14.3% vs 14.8% control (p = 0.78) | `SRC-LUGURI-2021` (A−) |
| Existing-user retention dominates growth | Duolingo: improving current-user retention had ~5× the DAU impact of the next lever. The referral programme added +3%. | `SRC-DUOLINGO-LENNY-2023` (B) |
| Speed is small per unit but universal | Bing: −0.6% revenue per +100 ms. Google: −0.2% to −0.6% searches per +100–400 ms, growing with exposure. | `SRC-KOHAVI-SCALE-2013`, `SRC-BRUTLAG-2009` (A) |

### C.2 Leverage rubric (encode this)

The rubric is an engine heuristic built from C.1. It is not itself a validated scale (grade C). Each factor cites the evidence behind it.

```yaml
leverage_rubric:
  factors:
    removes_blocker:            # broken/erroring element, impossible or confusing step, forced account, surprise cost, unusable mobile layout, poor LCP/INP, 404 on a used path
      weight: +2
      why: "Counterfactual is 'broken', so the prior of improvement is high (bug-fix class). Baymard: errors 17%, forced account 18%, surprise costs 40% of stated abandonment."
    targets_top_leak:           # the step with the largest absolute loss (A.6), not the worst-looking rate
      weight: +2
      why: "Rule #2 dilution: a 10% gain on a 1% segment ≈ 0.1% overall (Kohavi 2014)."
    changes_offer_or_value:     # price, shipping policy, trial model, guarantee, what the product does, time-to-value, signup gating
      weight: +2
      why: "Price/shipping promotions and listing-page changes have the largest effects (Miller & Hosanagar 2020). Duolingo's deferred signup gave ~+20% DAU. Trial model ~2–3× paying customers per visitor (survey)."
    improves_existing_user_retention:
      weight: +2
      why: "Compounds (Duolingo CURR); acquisition and retention are uncorrelated (Amplitude 2025)."
    breadth_majority_of_sessions: # site-wide template, mobile when mobile ≥50%, every checkout
      weight: +1
      why: "Dilution rule (Kohavi 2014)."
    detectable_or_strong_prior:   # expected effect ≥ site MDE (A/B or before/after) OR evidence grade A/B for the intervention
      weight: +1
      why: "Otherwise the owner can never learn whether it worked (MDE table)."
    cosmetic_only:              # colour, corner radius, synonym CTA copy, stock-image swaps, font tweaks, carousel reordering, meta-description/title rewrites on indexed pages, schema 'for AI', llms.txt, fake timers
      weight: -3
      why: "Qubit cosmetic categories ≈0 or negative; Google rewrites ~62% of descriptions and ~62% of titles; Google says no special AI markup is needed; countdown timers had no effect."
  classification:
    needle_moving: "score >= 4"
    worthwhile: "score 2–3"
    minor: "score <= 1  → never shown as a top recommendation; may appear in a 'tidy-ups' list"
```

### C.3 Things that are usually minor (and the evidence)

| Usually minor | Why | When it is NOT minor |
|---|---|---|
| Button colour, shape or corner radius; CTA synonym swaps | Qubit colour 0.0%, buttons −0.2%, CTA copy −0.3%; rounded-corner claim failed to replicate | The CTA is invisible (contrast below 3:1) or doesn't look clickable (dead clicks): that is a blocker |
| Meta descriptions, title polish, keyword meta | Rewritten ~62–63% of the time; keywords meta unused | The page is missing a title, uses duplicates site-wide, has titles over 70 characters, or is a high-impression page with CTR far below its position |
| "AI/GEO optimisation" (llms.txt, special schema) | Google: "no special optimizations", no AI text files or markup needed | — |
| Countdown timers, "only N left" (fake) | No effect in an RCT; legal risk | Real deadlines or inventory (Qubit +1.5–2.9%) |
| Adding a product tour | Vendor-only evidence; completion ≠ retention | — |
| Generic "improve page speed" when CWV already pass | Google: perfect scores "just for SEO" are not a good use of time | LCP or INP poor on converting templates (removes_blocker) |
| Carousel tweaks | Each panel is seen ~20% of the time; replace the carousel rather than tune it | — |
| Accessibility "for conversion" | No controlled evidence of conversion lift | Legal or reach reasons (EAA, ADA suits): needle-moving for risk, not CRO |
| Bolt-on referral bonuses | Duolingo +3% new users | Product output is natively shareable (loop) |
| Gamification badges or points | Duolingo badges +2.4% DAU; streak freeze +0.38% | Many iterations compound for daily-use products |

### C.4 ICE / RICE and why the engine replaces them

- RICE = Reach × Impact × Confidence ÷ Effort, with Impact on a 3/2/1/0.5/0.25 scale. It was built to "curb enthusiasm for exciting but ill-defined ideas" (`SRC-RICE-INTERCOM`, page dated 2018-01-05; 2016 origin unverified). ICE comes from Sean Ellis (origin secondary only).
- **Criticisms.**
  - Impact and Confidence are guesses; "We're very bad at estimating both [impact and effort]" (`SRC-GILAD-CONFIDENCE`).
  - The experimental base rate shows that experts' "high-impact" ideas fail 67–92% of the time (C.1).
  - Gilad's Confidence Meter ties confidence to evidence type: opinion 0.1, anecdote 0.5, qualitative research ~3, MVP or usage data ~6.5.
- **Replacement (A.6).**
  - Reach × Impact becomes **funnel math**: entrants at the step × (target − current) × downstream value. This uses the site's own data, not a 1–3 guess.
  - Confidence becomes **the evidence grade of the play plus a fix-broken bonus**. Opinion-only ideas never get high confidence.
  - Effort stays (S/M/L).
  - A **measurability flag** is added: can the owner ever see the effect?

### C.5 The "local vs global" trap

A play that improves a click-through (hero CTA clicks, tour completion, email opens) is reported as a win **only if** the next step's absolute count also rises.
- Kohavi rule #5: a background-colour change cost 12% of revenue while abandonment stayed flat.
- Optimizely: click goals show ~20× the expected impact of revenue goals.
- Opens became unreliable after Apple Mail Privacy Protection (2021).

The engine always pairs a local metric with a downstream guardrail.

### C.6 Big swings at small scale

- At 1,000 sessions a month and a 2% conversion rate, a before/after can only detect changes of about +108% or more (MDE table). Micro-optimisations are therefore **unknowable** for most Permagent sites.
- What experts recommend:
  - Kohavi: "start-ups typically… initially looking for big effects", and "replicate designs from larger companies".
  - Duolingo: new apps should "focus on A/B tests that bring a 20–30% increase".
  - Optimizely: bolder, multi-variant changes win more often.
- The trade-off: a bundled big change tells you *that* something worked, not *what*. Pair it with qualitative evidence (replays, 5-user tests) to understand why.
- Engine rule: at small scale, prefer plays scoring ≥4 on the rubric. Measure them with high-base-rate micro-conversions plus one downstream guardrail. Present the expected effect as a direction with its evidence grade, never as a forecast percentage.

### C.7 How to phrase impact honestly (templates)

- **Grade A/B with a measured effect:** "In controlled tests, <intervention> changed <metric> by <effect> (<source>, <date>). Your traffic can detect changes of about <MDE>, so expect to see it only if the effect is that large."
- **Survey-only (Baymard-style):** "<X>% of shoppers who abandon cite <reason> (survey, <date>). There is no reliable controlled figure for how much fixing it lifts conversion."
- **Vendor-only:** "Vendor data suggests <claim> (<vendor>, <date>; vendor claim, not independently verified)."
- **Unknown:** "No reliable figure. Recommended because it removes a blocker we can see in your sessions: <evidence from the site's own replays, errors or frustration signals>."

---

## Part D — Instrumentation the engine needs

What exists today (from `crates/goose-server/src/routes/analytics_snippet.js` v2 and the relay brief in `first_party_analytics.rs`):

- pageviews, deduplicated per pathname, with the SPA history hooks, prerender and bfcache handled;
- the first-pageview referrer;
- allow-listed query parameters (`utm_*`, `ref`, `gclid`, `fbclid`);
- a sessionStorage session id, stitched server-side over a 30-minute window;
- a daily-rotating `visitor_hash`;
- a server-side `is_bot` (User-Agent heuristics plus `navigator.webdriver`);
- an optional `country`;
- custom `permagent.event(name, flatProps)`;
- opt-in `outbound_click`;
- `user_id` in event properties, used for signed-up user counts.

Gaps that block plays in Part B are listed below. Naming follows the existing snake_case `object_action` style (e.g. `list_item_added`). Every event carries the existing envelope (path, session, visitor_hash, is_bot, time).

### D.1 Envelope additions (server-derived, no new client data)

| Field | How | Unblocks |
|---|---|---|
| `device_class` | Parse the User-Agent at collect time into `mobile`/`tablet`/`desktop`. Store the enum only, never the UA. | Device segmentation (A.5), CRO-MOBILE-GAP, every PERF-* play by device |
| `browser_family` | Coarse enum (chrome/safari/firefox/edge/samsung/other) | UX-JS-ERRORS-FUNNEL (browser-specific breakage); ITP-affected share |
| `is_landing` | Server-side: first row of a stitched session | Landing-page bounce without client work |
| `page_type` | Optional `data-page-type` on `<body>`, read by the snippet (`home`, `product`, `pricing`, `signup`, `checkout`, `blog`, `docs`) | Lets plays target templates rather than thousands of paths |
| `change_marker` | Not an event: a project-level log of deploys and content changes (date, pages, description) written by Permagent when it ships or the owner records a change | MEAS-BEFORE-AFTER-PROTOCOL (interrupted time series needs change dates) |

### D.2 Automatic client events (snippet v3 candidates; small, sampled, privacy-safe)

| Event | Properties | Detection | Unblocks |
|---|---|---|---|
| `web_vital` | `metric` (LCP/INP/CLS), `value`, `rating`, `nav_type`, `lcp_element_kind` (img/text/video), `inp_target` (tag#id, truncated) | `web-vitals` library, attribution build, reported on `visibilitychange`; sample 100% when sessions/day < 1,000 | PERF-* (CrUX usually has no data for small origins) |
| `js_error` | `msg_hash`, `source_file` (path only), `line`, `page_type` | `window.onerror` and `unhandledrejection`; dedupe per session; cap 5 per session | UX-JS-ERRORS-FUNNEL |
| `rage_click` | `selector` (tag + id/class, truncated), `count` | ≥3 clicks within 1 s within ~30 px (PostHog/Clarity-style; see Part B UX-FRUSTRATION-SIGNALS) | UX-FRUSTRATION-SIGNALS |
| `dead_click` | `selector` | Click on a non-interactive element with no DOM mutation or navigation within ~1 s | UX-FRUSTRATION-SIGNALS, CRO-PRIMARY-CTA |
| `page_not_found` | `path`, `referrer_host` | The site sets `data-page-type="404"` | UX-BROKEN-LINKS |
| `scroll_depth` | `max_pct` bucket (25/50/75/100) on page hide | Optional; landing pages only | UX-SCANNABLE-CONTENT, CRO-VALUE-PROP (are people reaching the CTA?) |
| `page_engagement` | `visible_ms` bucket (<2 s, 2–10 s, 10–30 s, 30 s+), `interacted` (bool) | One beacon on `visibilitychange`→hidden per page | Distinguishes 0-second bot-like bounces from read-and-leave visits. Enables a GA4-comparable "engaged session" (>10 s, or a key event, or ≥2 pageviews; `SRC-GA4-ENGAGED`). Feeds MEAS-BOT-FILTER and the bounce signals in A.1. |

No keystrokes, no form values and no full URLs with queries. The existing allow-list and flat-properties rules apply.

Detection defaults come from PostHog's published code (`SRC-POSTHOG-AUTOCAPTURE`). Other tools use different thresholds (Contentsquare: 3 clicks in under 2 s; Sentry: 3 within 7 s, dead elements only), so never compare frustration rates across tools.

### D.3 Site-emitted conversion events (minimum tracking plan per model)

**Naming conventions.**
- Vendors disagree on casing: Segment and Amplitude use Title Case `Object Action`; PostHog uses snake_case. Keep Permagent's snake_case `object_action` and be consistent. Consistency matters more than the convention (`SRC-SEGMENT-TRACKING`, `SRC-AMPLITUDE-PLAYBOOK`, `SRC-POSTHOG-BESTPRACTICES`).
- Never put values in event names (`plan_viewed {plan}`, not `pro_plan_viewed`).
- Use a small set of core events with rich properties.


Every model:
- `cta_clicked {cta_id, location}` on the primary call to action of each landing template. This is the cheapest high-base-rate micro-conversion and the one most measurable at small traffic (see the MDE table).
- `form_started {form_id}`, `form_error {form_id, field, error_type}`, `form_submitted {form_id}`, recorded client-side. `form_completed {form_id}` is recorded server-side after validation succeeds.
- `search_performed {results_count, query_len}` (no raw query by default; optionally a hashed or normalised query, to find zero-result terms).

SaaS / app:
- `signup_started {method}`
- `signup_completed {method, user_id}`: **server-side**, the identity anchor
- `activation_reached {user_id, milestone, hours_since_signup}`: the site defines one milestone (see RET-DEFINE-ACTIVATION)
- `core_action {user_id, action}`: the repeatable value action, used for retention curves
- `trial_started {plan, card_required}`, `subscription_started {plan, interval, value}`, `subscription_cancelled {reason}`, `payment_failed {attempt}`, `payment_recovered {}`, all server-side from the billing webhook

E-commerce:
- `product_viewed {product_id, price_band}`
- `cart_item_added {product_id}`
- `checkout_started {}`
- `checkout_step_viewed {step: contact|shipping|payment|review}`
- `shipping_cost_shown {step}`: lets CRO-CHECKOUT-TOTAL-COST check *when* costs first appear
- `order_completed {order_id, value, currency, items}`: **server-side**

Lead generation / content:
- `lead_submitted {form_id}`: server-side
- `newsletter_subscribed {}`
- `content_engaged {page_type}` (≥30 s visible plus a 50% scroll), only if needed

### D.4 Identity and retention (why this matters most)

`visitor_hash` rotates daily by design, so **retention, activation and repeat purchase are measurable only through `user_id`.** `user_id` should be:
- an opaque internal id, never an email;
- sent server-side on signup, login and core actions;
- linked to the session that produced it, so first-touch source attribution flows into cohort analysis (RET-COHORT-BY-SOURCE).

The engine must not show a "returning visitors" metric derived from anonymous traffic (`SRC-PLAUSIBLE-DATA-POLICY`, `SRC-WEBKIT-ITP`, `SRC-WEBKIT-ITP22-2019`). Under a daily-rotating hash, and under Safari ITP's 7-day cap on script-set storage in other tools, such a metric undercounts systematically.

**Anonymous → identified stitching.** At signup, emit `signup_completed` server-side with `user_id` **and** the `session_id` the beacon carried. Earlier anonymous events in that session then join the user, as Mixpanel's ID merge does (`SRC-MIXPANEL-IDMERGE`). Never merge two different user_ids.

### D.5 Server-side truth reconciliation

Once a week, compare `order_completed` / `signup_completed` counts in analytics with the site's own database. A gap above about 10% means one of three things: ad-block or consent losses (third-party collector paths), double-firing, or bot conversions. Flag MEAS-COLLECTION-HEALTH. Same-origin collection (the relay design) minimises ad-blocker loss but does not remove it.

### D.6 What the engine should refuse to compute

- A/B test "winners" when per-arm counts are below the MDE table's requirement. Show the interval instead.
- Retention from anonymous visitors (see D.4).
- Revenue attribution to channels beyond first touch.
- Any "AI visibility score" not grounded in measured AI-referral sessions.

---

## Part E — Sources

All URLs were accessed on **2026-11-09**, by this document's research pass and six parallel research agents.

**Verification column (`Ver`)**
- **V**: the figure was read on the primary page, PDF or API.
- **V2**: confirmed only via an abstract, a secondary report or a search snippet.
- **U**: the primary source could not be accessed. It is cited only as "unverified".

**Grades** follow Part B. A source's grade can differ from the grade of a play that uses it. `[vendor]` marks a source that sells into the area it measures.

### E.1 Experimentation and statistics

| Key | Source | Date | URL | Ver | Grade |
|---|---|---|---|---|---|
| SRC-KOHAVI-MS-2009 | Kohavi, Crook, Longbotham, "Online Experimentation at Microsoft" | 2009 | https://exp-platform.com/Documents/ExP_DMCaseStudies.pdf | V | B |
| SRC-CROOK-PITFALLS-2009 | Crook, Frasca, Kohavi, Longbotham, "Seven Pitfalls to Avoid when Running Controlled Experiments on the Web", KDD | 2009 | https://exp-platform.com/Documents/2009-ExPpitfalls.pdf | V | B |
| SRC-KOHAVI-SCALE-2013 | Kohavi, Deng, Frasca, Walker, Xu, Pohlmann, "Online Controlled Experiments at Large Scale", KDD | 2013 | https://exp-platform.com/Documents/2013%20controlledExperimentsAtScale.pdf | V | A/B |
| SRC-DENG-CUPED-2013 | Deng, Xu, Kohavi, Walker, "Improving the Sensitivity of Online Controlled Experiments (CUPED)", WSDM | 2013 | https://exp-platform.com/Documents/2013-02-CUPED-ImprovingSensitivityOfControlledExperiments.pdf | V | A−/B |
| SRC-KOHAVI-RULES-2014 | Kohavi, Deng, Longbotham, Xu, "Seven Rules of Thumb for Web Site Experimenters", KDD | 2014 | https://exp-platform.com/Documents/2014%20experimentersRulesOfThumb.pdf | V | B |
| SRC-HOHNHOLD-2015 | Hohnhold, O'Brien, Tang, "Focusing on the Long-term: It's Good for Users and Business", KDD (Google) | 2015 | https://www.gwern.net/doc/economics/advertising/2015-hohnhold.pdf | V | A− |
| SRC-KOHAVI-HBR-2017 | Kohavi & Thomke, "The Surprising Power of Online Experiments", HBR | 2017-09 | https://hbr.org/2017/09/the-surprising-power-of-online-experiments | V | B |
| SRC-KOHAVI-BOOK-2020 | Kohavi, Tang, Xu, *Trustworthy Online Controlled Experiments*, ch. 1 | 2020 | https://experimentguide.com/wp-content/uploads/TrustworthyOnlineControlledExperiments_PracticalGuideToABTesting_Chapter1.pdf | V (ch. 1 only) | B/C |
| SRC-KOHAVI-BUSTERS-2022 | Kohavi, Deng, Vermeer, "A/B Testing Intuition Busters", KDD | 2022-08 | https://airbnb.tech/wp-content/uploads/sites/19/2025/10/ABTestingIntuitionBusters.pdf | V | B |
| SRC-KOHAVI-MDE-2023 | Kohavi, "Why 5% should be the upper bound of your MDE in A/B tests" (LinkedIn) | 2023-11-06 | https://www.linkedin.com/pulse/why-5-should-upper-bound-your-mde-ab-tests-ron-kohavi-rvu2c | V | C |
| SRC-KOHAVI-CORNERS-2026 | Kohavi, Linowski, Vermeer, Gelman, Imbens et al., "Power Analysis is Essential…" (rounded-corners non-replication), Econ Journal Watch / arXiv 2512.24521 | 2025-12-30 (v3 2026-04) | https://arxiv.org/abs/2512.24521 | V (abstract) | A |
| SRC-OPTIMIZELY-127K-2023 | Optimizely, "The Evolution of Experimentation" (127k experiments) | 2023 | https://bdjknm.files.cmp.optimizely.com/download/9dbe7b14942111eea7b41a8a51acfb25 | V | B− [vendor] |
| SRC-OPTIMIZELY-173K-2026 | Optimizely, "Top 10 takeaways from running 173,000 experiments" | undated (©2026) | https://www.optimizely.com/insights/top-10-takeaways-from-the-experimentation-playbook/ | V | C/D [vendor] |
| SRC-SPOTIFY-WINRATE-2026 | Spotify Confidence, "Win rate" glossary and "Experiments with Learning" | 2026-07-03 / 2026-05-12 | https://confidence.spotify.com/glossary/win-rate ; https://confidence.spotify.com/blog/experiments-with-learning | V | B− [vendor-adjacent] |
| SRC-GEORGIEV-1001-2022 | Georgiev, "What Can Be Learned From 1,001 A/B Tests?" (Analytics-Toolkit) | 2022-10-18 | https://blog.analytics-toolkit.com/2022/what-can-be-learned-from-1001-a-b-tests/ | V | B |
| SRC-GEORGIEV-RISKREWARD | Analytics-Toolkit glossary, "Risk-reward analysis" | undated | https://www.analytics-toolkit.com/glossary/risk-reward-analysis/ | V | C |
| SRC-QUBIT-2017 | Browne & Swarbrick Jones (Qubit), "What works in e-commerce – a meta-analysis of 6700 online experiments" | 2017-06-22 | http://web.archive.org/web/20170722062326/http://www.qubit.com/sites/default/files/pdf/qubit_meta_analysis.pdf | V | B [vendor] |
| SRC-MILLER-HOSANAGAR-2020 | Miller & Hosanagar, "An Empirical Meta-analysis of E-commerce A/B Testing Practices" (Wharton) | 2020-03 | https://mackinstitute.wharton.upenn.edu/2020/empirical-meta-analysis-e-commerce-a-b-testing-practices/ | V2 (summary; numbers not verified) | B |
| SRC-AZEVEDO-2020 | Azevedo, Deng, Montiel Olea, Rao, Weyl, "A/B Testing with Fat Tails", JPE 128(12) | 2020 | https://ideas.repec.org/a/ucp/jpolec/doi10.1086-710607.html (WP numbers: https://www.gwern.net/doc/statistics/decision/2019-azevedo.pdf) | V (WP) | B |
| SRC-BERMAN-VDB-2022 | Berman & Van den Bulte, "False Discovery in A/B Testing", Management Science 68(9) | 2022 | https://www.gwern.net/doc/statistics/decision/2021-berman.pdf | V | A−/B |
| SRC-EVANMILLER-PEEK-2010 | Evan Miller, "How Not To Run an A/B Test" | 2010-04-18 | https://www.evanmiller.org/how-not-to-run-an-ab-test.html | V | B |
| SRC-EVANMILLER-WILSON-2009 | Evan Miller, "How Not To Sort By Average Rating" | 2009-02-06 | https://www.evanmiller.org/how-not-to-sort-by-average-rating.html | V | C |
| SRC-JOHARI-2022 | Johari, Koomen, Pekelis, Walsh, "Always Valid Inference", Operations Research 70(3) | 2022 | https://arxiv.org/abs/1512.04922 | V | A |
| SRC-FABIJAN-SRM-2019 | Fabijan et al., "Diagnosing Sample Ratio Mismatch…", KDD | 2019 | https://exp-platform.com/Documents/2019_KDDFabijanGupchupFuptaOmhoverVermeerDmitriev.pdf | V | B |
| SRC-GORDON-FB-2019 | Gordon, Zettelmeyer, Bhargava, Chapsky, "A Comparison of Approaches to Advertising Measurement", Marketing Science 38(2) | 2019 | https://www.kellogg.northwestern.edu/faculty/gordon_b/files/kellogg_fb_whitepaper.pdf | V | A |
| SRC-MS-EXP-PATTERNS-2021 | Machmouchi, Gupta, Zhang, "Patterns of Trustworthy Experimentation: During-Experiment Stage" (Microsoft ExP) | 2021-01-25 | https://www.microsoft.com/en-us/research/?p=720145 | V | C |
| SRC-CAUSALIMPACT-2015 | Brodersen et al., "Inferring causal impact using Bayesian structural time-series models", Annals of Applied Statistics 9 | 2015 | https://research.google/pubs/inferring-causal-impact-using-bayesian-structural-time-series-models/ ; https://google.github.io/CausalImpact/CausalImpact.html | V | B |
| SRC-BOJINOV-SWITCHBACK-2023 | Bojinov, Simchi-Levi, Zhao, "Design and Analysis of Switchback Experiments", Management Science 69(7) | 2023 | https://arxiv.org/abs/2009.00148 | V (abstract) | A/B |
| SRC-EPPO-PRIORS-2025 | Eppo (Buffington), "Hidden dangers of non-informative priors in Bayesian A/B testing" | 2025-04-29 | https://www.geteppo.com/blog/hidden-dangers-non-informative-priors-bayesian-ab-testing | V | C [vendor] |
| SRC-THIS-DOC-COMPUTED | Computed in this document: two-proportion z-test (α = .05 two-sided, power .8), Wilson intervals | 2026-11-09 | (formulae in MEAS-SMALL-SAMPLE-RULES) | — | A (math) |

### E.2 Conversion, checkout, forms, pricing, regulation

| Key | Source | Date | URL | Ver | Grade |
|---|---|---|---|---|---|
| SRC-BAYMARD-ABANDON-2026 | Baymard, "Cart Abandonment Rate: 50 Statistics & Why People Abandon (2026)" | updated 2026-10-28 | https://baymard.com/lists/cart-abandonment-rate | V | B |
| SRC-BAYMARD-CHECKOUT-FIELDS-2024 | Baymard, average checkout form fields | 2024-06-26 | https://baymard.com/blog/checkout-flow-average-form-fields | V | B |
| SRC-BAYMARD-FLOW-STATS-2024 | Baymard, checkout flow statistics | 2024-06-26 | https://baymard.com/blog/checkout-flow-statistics | V | B |
| SRC-BAYMARD-CHECKOUT-UX-2026 | Baymard, "Checkout UX 2026" and research hub | 2024-11-13, updated 2026-11-03 | https://baymard.com/blog/current-state-of-checkout-ux ; https://baymard.com/research/checkout-usability | V | B |
| SRC-BAYMARD-GUEST-2023 | Baymard, "Make 'Guest Checkout' the Most Prominent Option (47% Don't)" | 2023-01-17 | https://baymard.com/blog/make-guest-checkout-prominent | V | B/C |
| SRC-BAYMARD-PRODUCT-PAGE-2026 | Baymard, "Product Page UX 2026" | updated 2026-03-18 | https://baymard.com/research-articles/current-state-ecommerce-product-page-ux | V | B |
| SRC-BAYMARD-MOBILE-2026 | Baymard, "Mobile UX Trends 2026" and m-commerce research | updated 2026-07-14 | https://baymard.com/blog/mobile-ux-ecommerce ; https://baymard.com/research/mcommerce-usability | V | B/C |
| SRC-BAYMARD-SEARCH-2026 | Baymard, "Ecommerce Search UX 2026" (query types) | updated 2026-04-29 | https://baymard.com/blog/ecommerce-search-query-types | V | B |
| SRC-BAYMARD-PASSWORD-2022 | Baymard, password requirements and reset | 2022-11-29 | https://baymard.com/blog/password-requirements-and-password-reset | V | C |
| SRC-BAYMARD-INLINE-VALIDATION-2024 | Baymard, inline form validation | 2024-01-09 | https://baymard.com/blog/inline-form-validation | V | B/C |
| SRC-BAYMARD-PAYMENT-SECURITY-2023 | Baymard, perceived security of payment forms (2023 update); 2013 seal survey at /blog/site-seal-trust | 2023 | https://baymard.com/blog/perceived-security-of-payment-form | V | C |
| SRC-WROBLEWSKI-INLINE-2009 | Wroblewski, "Inline Validation in Web Forms", A List Apart | 2009-09-01 | https://alistapart.com/article/inline-validation-in-web-forms/ | V | C |
| SRC-SECKLER-FORMS-2014 | Seckler et al., "Designing usable web forms", CHI 2014 (Google Research blog) | 2014-07-14 | https://research.google/blog/simple-is-better-making-your-web-forms-easy-to-use-pays-off/ | V (blog) / V2 (metrics) | B−/C |
| SRC-CXL-COLUMNS-2016 | Labay (CXL/Speero), single vs multi-column forms | 2016-10-17 | https://speero.com/post/form-field-usability-should-you-use-single-or-multi-column-forms-original-research | V | B− |
| SRC-HUBSPOT-FIELDS | Zarrella (HubSpot), form field types and conversion | c.2011, updated 2025-06-06 | https://blog.hubspot.com/blog/tabid/6307/bid/6746/which-types-of-form-fields-lower-landing-page-conversions.aspx | V (qualitative) | C |
| SRC-IMAGESCAPE-2008 | Moloney (Imaginary Landscape), "Fewer fields…" | 2008-06 | https://imagescape.com/filer/canonical/1455648270/152 | V | D |
| SRC-NIST-800-63B-R4 | NIST SP 800-63B rev. 4 | page stamp 2025-08-26 | https://pages.nist.gov/800-63-4/sp800-63b.html | V | A (standard) |
| SRC-GOVUK-DS | GOV.UK Design System: password input, telephone numbers, question pages | undated | https://design-system.service.gov.uk/components/password-input/ ; https://design-system.service.gov.uk/patterns/telephone-numbers/ | V | C |
| SRC-SPIEGEL-REVIEWS-2017 | Spiegel Research Center (Northwestern) with PowerReviews, "How Online Reviews Influence Sales" | 2017 (page 2025-12-04) | https://spiegel.medill.northwestern.edu/How-Online-Reviews-Influence-Sales | V | B |
| SRC-UNBOUNCE-2024 | Unbounce Conversion Benchmark Report 2024 | 2024 | https://unbounce.com/conversion-benchmark-report/ | V | B−/D [vendor] |
| SRC-CHARTMOGUL-CONVERSION-2026 | ChartMogul (Poyar), SaaS Conversion Report | 2026-02-04 / 2026-03-18 | https://chartmogul.com/reports/saas-conversion-report/ | V | C [vendor] |
| SRC-FIRSTPAGESAGE-TRIAL-2025 | First Page Sage, SaaS free-trial conversion benchmarks | 2025-09-05 | https://firstpagesage.com/seo-blog/saas-free-trial-conversion-rate-benchmarks/ | V | C/D [vendor] |
| SRC-LENNY-FREE2PAID-2023 | Lenny's Newsletter / Poyar, "What is good free-to-paid conversion" | 2023-08-01 | https://www.lennysnewsletter.com/p/what-is-a-good-free-to-paid-conversion | V | C |
| SRC-DECOY-REPLICATION-2014 | Frederick, Lee & Baskin, "The Limits of Attraction", JMR 51(4); Yang & Lynn, JMR 2014; Huber et al. rebuttal | 2014 | (JMR; doi 10.1509/jmr.14.0020) | V2 | A/B (contested) |
| SRC-ANDERSON-SIMESTER-2003 | Anderson & Simester, "Effects of $9 Price Endings on Retail Sales", QME 1 | 2003 | https://www.kellogg.northwestern.edu/academics-research/research/detail/2003/effects-of-9-price-endings-on-retail-sales-evidence/ | V (abstract) | A−/B |
| SRC-LACETERA-2012 | Lacetera, Pope, Sydnor, "Heuristic Thinking and Limited Attention in the Car Market", AER 102(5) | 2012 | (AER) | V2 | B |
| SRC-LUGURI-2021 | Luguri & Strahilevitz, "Shining a Light on Dark Patterns", Journal of Legal Analysis 13 | 2021 | https://academic.oup.com/jla/article/13/1/43/6180579 | V | A− |
| SRC-MATHUR-2019 | Mathur et al., "Dark Patterns at Scale", CSCW | 2019 | https://arxiv.org/abs/1907.07032 | V2 | B |
| SRC-FTC-DARKPATTERNS-2022 | FTC staff report, "Bringing Dark Patterns to Light" | 2022-09-15 | https://www.ftc.gov/news-events/news/press-releases/2022/09/ftc-report-shows-rise-sophisticated-dark-patterns-designed-trick-trap-consumers | V | A (regulatory) |
| SRC-FTC-FEES-2024 | FTC Rule on Unfair or Deceptive Fees (16 CFR 464); effective 2025-05-12 | 2024-12-17 | https://www.ftc.gov/news-events/news/press-releases/2024/12/federal-trade-commission-announces-bipartisan-rule-banning-junk-ticket-hotel-fees | V | A (law) |
| SRC-FTC-CLICK2CANCEL-VACATED-2025 | 8th Circuit vacatur of the FTC Negative Option ("click-to-cancel") amendments | 2025-07-08 | (law-firm notes: NatLawReview, JD Supra) | V2 | A (law) |
| SRC-UK-DMCC-2026 | Jones Day, "Hidden fees, heavy fines: the CMA's consumer protection crackdown" (DMCC Act 2024; first fine 2026-04-15) | 2026-04 | https://www.jonesday.com/en/insights/2026/04/hidden-fees-heavy-fines-the-cmas-consumer-protection-crackdown-gathers-pace | V | A (law) |
| SRC-LI-CART-RETARGETING-2021 | Li, Luo, Lu, Moriguchi, "The Double-Edged Effects of E-Commerce Cart Retargeting: Does Retargeting Too Early Backfire?", Journal of Marketing 85(4):123–140 | 2021 (online 2020) | https://doi.org/10.1177/0022242920959043 | V (abstract and intro) | A− |
| SRC-IRP-2026 | IRP Commerce, e-commerce market data | 2026-09 | https://www.irpcommerce.com/en/gb/ecommercemarketdata.aspx | V | B |
| SRC-LITTLEDATA-2026 | Littledata, average e-commerce conversion rate (Shopify, 438 stores) | 2026-08-03 to 2026-10-31 | https://www.littledata.io/average/ecommerce-conversion-rate-(all-devices) | V | B |
| SRC-STRIPE-BILLING | Stripe Billing page (recovery claims) | 2026 | https://stripe.com/billing | V | D [vendor] |
| SRC-STRIPE-SMART-RETRIES | Stripe docs, Smart Retries | 2026 | https://docs.stripe.com/billing/revenue-recovery/smart-retries | V | A (docs) |
| SRC-RECURLY-CHURN-2026 | Recurly, churn rate benchmarks | 2026-07 | https://recurly.com/research/churn-rate-benchmarks/ | V | C/D [vendor] |
| SRC-CHURNKEY-2025 | Churnkey, involuntary churn benchmarks | 2025-11-14 | https://churnkey.co/blog/involuntary-churn-benchmarks | V | B−/D [vendor] |
| SRC-ADDSEARCH-CLAIM | AddSearch blog repeating "site searchers convert 1.8×" (Econsultancy origin not found) | undated | https://www.addsearch.com/blog/site-search-statistics/ | U (origin) | D |

### E.3 UX, accessibility, frustration, qualitative methods

| Key | Source | Date | URL | Ver | Grade |
|---|---|---|---|---|---|
| SRC-NNG-SCROLL-2018 | Fessenden, "Scrolling and Attention", NN/g | 2018-04-15 | https://www.nngroup.com/articles/scrolling-and-attention/ | V | B |
| SRC-NNG-FPATTERN-2017 | Pernice, "F-Shaped Pattern of Reading on the Web", NN/g | 2017-11-12 (reviewed 2026-08-19) | https://www.nngroup.com/articles/f-shaped-pattern-reading-web-content/ | V | B/C |
| SRC-NNG-READ-2008 | Nielsen, "How Little Do Users Read?", NN/g | 2008-05-05 | https://www.nngroup.com/articles/how-little-do-users-read/ | V | B/C |
| SRC-NNG-CONCISE-1997 | Morkes & Nielsen, "Concise, Scannable, and Objective", NN/g | 1997 | https://www.nngroup.com/articles/concise-scannable-and-objective-how-to-write-for-the-web/ | V | C |
| SRC-NNG-HAMBURGER-2016 | Pernice & Budiu, "Hamburger Menus and Hidden Navigation Hurt UX Metrics", NN/g | 2016-06-26 | https://www.nngroup.com/articles/hamburger-menus/ | V | B |
| SRC-NNG-CAROUSEL-2013 | Nielsen, "Auto-Forwarding Carousels…", NN/g | 2013-01-19 | https://www.nngroup.com/articles/auto-forwarding/ | V | C |
| SRC-NNG-BANNER-2018 | Pernice, "Banner Blindness Revisited", NN/g | 2018-04-22 | https://www.nngroup.com/articles/banner-blindness-old-and-new-findings/ | V | C |
| SRC-NNG-5USERS-2000 | Nielsen, "Why You Only Need to Test with 5 Users", NN/g | 2000-03-18 | https://www.nngroup.com/articles/why-you-only-need-to-test-with-5-users/ | V | C |
| SRC-FAULKNER-2003 | Faulkner, "Beyond the five-user assumption", Behavior Research Methods 35(3) | 2003 | https://pubmed.ncbi.nlm.nih.gov/14587545/ | V2 | C |
| SRC-SPOOL-2001 | Spool & Schroeder, "Testing web sites: five users is nowhere near enough", CHI EA | 2001 | (doi 10.1145/634067.634236; secondary summary https://arxiv.org/pdf/1009.5918) | V2 | C |
| SRC-NNG-QUANT-N-2021 | Budiu & Moran, "How Many Participants for Quantitative Usability Studies", NN/g | 2021-07-25 | https://www.nngroup.com/articles/summary-quant-sample-sizes/ | V | C |
| SRC-NNG-ROI-2008 | Nielsen, "Usability ROI Declining, But Still Strong", NN/g | 2008-01-21 | https://www.nngroup.com/articles/usability-roi-declining-but-still-strong/ | V | C/D |
| SRC-NNG-MOBILE-READ-2016 | Moran, "Reading Content on Mobile Devices", NN/g | 2016-12-11 | https://www.nngroup.com/articles/mobile-content/ | V | B/C |
| SRC-NNG-SEARCH-2001 | Nielsen, "Search: Visible and Simple", NN/g | 2001-05-12 | https://www.nngroup.com/articles/search-visible-and-simple/ | V | C |
| SRC-NNG-SCENT-2020 | Budiu, "Information Scent", NN/g | 2020-02-02 | https://www.nngroup.com/articles/information-scent/ | V | C |
| SRC-NNG-LOWLIT-2005 | Nielsen, "Writing for Lower-Literacy Users", NN/g | 2005-03-13 | https://www.nngroup.com/articles/writing-for-lower-literacy-users/ | V | C |
| SRC-NNG-FORMERRORS-2019 | Krause, "Errors in Forms: Design Guidelines", NN/g | 2019-02-03 (rev. 2024-12-12) | https://www.nngroup.com/articles/errors-forms-design-guidelines/ | V | C |
| SRC-NNG-EMPTYSTATE-2021 | Kaplan, "Designing Empty States in Complex Applications", NN/g | 2021-09-19 | https://www.nngroup.com/articles/empty-state-interface-design/ | V | C |
| SRC-NNG-STATEUX-2026 | Moran, Budiu, Gibbons, "State of UX 2026", NN/g | 2026-01-16 | https://www.nngroup.com/articles/state-of-ux-2026/ | V | C |
| SRC-NNG-AISEARCH-2025 | Moran, Rosala, Brown, "How AI Is Changing Search Behaviors", NN/g (n=9) | 2025-08-15 | https://www.nngroup.com/articles/ai-changing-search-behaviors/ | V | C |
| SRC-LIU-DWELL-2010 | Liu, White, Dumais (MSR), SIGIR 2010, via Nielsen, "How Long Do Users Stay on Web Pages?" | 2010 / 2011-09-11 | https://www.nngroup.com/articles/how-long-do-users-stay-on-web-pages/ | V | B |
| SRC-WCAG22-TARGET | W3C, Understanding SC 2.5.8 Target Size (Minimum) | 2023-10-05 (ed. 2024-12-12) | https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html | V | A (standard) |
| SRC-APPLE-HIG | Apple Human Interface Guidelines, Accessibility | undated | https://developer.apple.com/design/human-interface-guidelines/accessibility | V | C |
| SRC-ANDROID-TARGET | Google Android Accessibility Help, touch target size | undated | https://support.google.com/accessibility/android/answer/7101858 | V | C |
| SRC-WEBAIM-2026 | WebAIM Million 2026 (2025 edition at /million/2025) | 2026-03-30 | https://webaim.org/projects/million/ | V | B |
| SRC-WHO-DISABILITY-2023 | WHO, "Disability and health" fact sheet | 2023-03-07 | https://www.who.int/news-room/fact-sheets/detail/disability-and-health | V | B |
| SRC-CLICKAWAY-2019 | Click-Away Pound 2019 survey (press release) | 2020-02-06 | https://www.clickawaypound.com/downloads/CAP2019PR2.pdf | V | D |
| SRC-EAA-2019 | Directive (EU) 2019/882, European Accessibility Act, arts. 2–4 | 2019; applies 2025-06-28 | https://www.legislation.gov.uk/eudr/2019/882/article/2 | V | A (law) |
| SRC-SEYFARTH-2026 | Seyfarth Shaw, ADA Title III website accessibility filings 2025 | 2026-03-25 | https://www.adatitleiii.com/2026/03/federal-court-website-accessibility-lawsuit-filings-bounce-back-in-2025/ | V | B |
| SRC-USABLENET-2025 | UsableNet, 2025 year-end digital accessibility lawsuit report | 2025-12-15 | https://info.usablenet.com/2025-year-end-digital-accessibility-lawsuit-report-plain-text | V | B/D [vendor] |
| SRC-VOLLENWYDER-2023 | Vollenwyder et al., IJHCS 170:102956 (RCT, n=131) | 2023 | https://hcds.itu.dk/bibliography/vollenwyder_how_2023 | V2 | C |
| SRC-POSTHOG-AUTOCAPTURE | PostHog docs (rage-click and dead-click definitions) and posthog-js source | 2026 | https://posthog.com/docs/product-analytics/autocapture | V | A (definition) |
| SRC-SENTRY-REPLAY | Sentry, Session Replay issue types | 2026 | https://docs.sentry.io/platforms/javascript/session-replay/issue-types | V | C |
| SRC-CLARITY-METRICS | Microsoft Clarity, semantic metrics | updated 2025-12-05 | https://learn.microsoft.com/en-us/clarity/insights/semantic-metrics | V | C |
| SRC-FULLSTORY | FullStory help, frustration signals | undated | https://help.fullstory.com/hc/en-us/articles/360020624154 | V | C |
| SRC-LOGROCKET | LogRocket docs, signals | undated | https://docs.logrocket.com/docs/signals | V | C |
| SRC-CONTENTSQUARE-2026 | Contentsquare 2026 Digital Experience Benchmark (conversion, engagement, frustration) | 2026-02-25 to 2026-04-11 | https://contentsquare.com/guides/digital-experience-benchmark/ ; …/frustration/ | V | B [vendor] |
| SRC-CONTENTSQUARE-2025 | Contentsquare 2025 Digital Experience Benchmarks press release | 2025-01-28 | https://contentsquare.com/press/2025-digital-experience-benchmarks/ | V | B [vendor] |
| SRC-CONTENTSQUARE-RAGE-BLOG | Contentsquare blog, rage clicks (Harrods case) | updated 2025-11-09 | https://contentsquare.com/blog/rage-clicks/ | V | D [vendor] |
| SRC-HIBBELN-2017 | Hibbeln et al., "How Is Your User Feeling?", MIS Quarterly 41(1) | 2017 | https://experts.arizona.edu/en/publications/how-is-your-user-feeling-inferring-emotion-through-human-computer/ | V2 | C |
| SRC-GUEST-2006 | Guest, Bunce, Johnson, "How Many Interviews Are Enough?", Field Methods 18(1) | 2006 | (journal) | V2 | C |
| SRC-HENNINK-2022 | Hennink & Kaiser, "Sample sizes for saturation", Soc Sci Med 292 | 2022 | https://pubmed.ncbi.nlm.nih.gov/34785096/ | V2 | B/C |
| SRC-VOHRA-PMF-2018 | Vohra, "How Superhuman Built an Engine to Find Product/Market Fit", First Round Review | 2018-11-12 | https://review.firstround.com/how-superhuman-built-an-engine-to-find-product-market-fit/ | V | D |
| SRC-SURVICATE-2026 | Survicate, popup survey benchmarks | 2026-08-13 | https://survicate.com/reports/popup-survey-benchmarks/ | V | B/D [vendor] |
| SRC-PIAAC-2024 | NCES, PIAAC 2023 US results | 2024-12-10 | https://nces.ed.gov/surveys/piaac/2023/national_results.asp | V | B |
| SRC-GOVUK-WRITING | GOV.UK publishing guidance: clear language and structure | undated | https://guidance.publishing.service.gov.uk/writing-to-gov-uk-standards/writing-guidelines/clear-language/ | V | C |
| SRC-STATCOUNTER-2026 | StatCounter, desktop vs mobile vs tablet share (Oct 2026: mobile 59.9%) | 2026-10 | https://gs.statcounter.com/platform-market-share/desktop-mobile-tablet | V | B |

### E.4 Performance

| Key | Source | Date | URL | Ver | Grade |
|---|---|---|---|---|---|
| SRC-WEBDEV-VITALS | web.dev, Web Vitals; LCP, INP and CLS articles | 2024-10-31 / 2025-09 | https://web.dev/articles/vitals ; https://web.dev/articles/lcp ; https://web.dev/articles/inp ; https://web.dev/articles/cls | V | A (definition) |
| SRC-WEBDEV-INP-LAUNCH-2024 | Viscomi, "INP is officially a Core Web Vital" | 2024-03-12 | https://web.dev/blog/inp-cwv-launch | V | A |
| SRC-CRUX-RELEASE-NOTES | Chrome UX Report release notes (monthly pass rates; Sept 2026: 55.9% good CWV) | 2026-10 | https://developer.chrome.com/docs/crux/release-notes/ | V | B |
| SRC-CRUX-METHODOLOGY | CrUX methodology (eligibility) | updated 2024-06-20 | https://developer.chrome.com/docs/crux/methodology | V | A |
| SRC-WEBDEV-SOFTNAV-2026 | Sullivan, "Experimental soft navigation metrics now available in CrUX" | 2026-10-13 | https://web.dev/blog/crux-experimental-soft-navs | V2 | B |
| SRC-HTTPARCHIVE-TECHREPORT-2026 | HTTP Archive CWV Technology Report API (Sept 2026 dataset) | 2026-09 | https://httparchive.org/reports/techreport | V | B |
| SRC-ALMANAC-PERF-2025 | Web Almanac 2025, Performance chapter | 2026-01-15 (updated 2026-05-05) | https://almanac.httparchive.org/en/2025/performance | V | B |
| SRC-ALMANAC-PAGEWEIGHT-2025 | Web Almanac 2025, Page Weight chapter | 2026-01-15 | https://almanac.httparchive.org/en/2025/page-weight | V2 | B |
| SRC-BRUTLAG-2009 | Brutlag, "Speed Matters for Google Web Search" | 2009-06-22 | https://services.google.com/fh/files/blogs/google_delayexp.pdf | V | A |
| SRC-WEBDEV-VODAFONE | web.dev case study, Vodafone (A/B) | 2021-03-17 | https://web.dev/case-studies/vodafone | V2 | B |
| SRC-WEBDEV-RAKUTEN | web.dev case study, Rakuten 24 (A/B) | 2022-08-24 | https://web.dev/case-studies/rakuten | V2 | B− |
| SRC-WEBDEV-TRENDYOL | web.dev case study, Trendyol INP (A/B) | 2023-12-11 | https://web.dev/case-studies/trendyol-inp | V2 | B− |
| SRC-WEBDEV-REDBUS | web.dev case study, redBus INP | 2023-05-10 | https://web.dev/case-studies/redbus-inp | V2 | C/D |
| SRC-WEBDEV-YAHOOJP | web.dev case study, Yahoo! JAPAN News CLS | 2021-03-09 | https://web.dev/case-studies/yahoo-japan-news | V2 | C |
| SRC-DELOITTE-2020 | Deloitte and Google, "Milliseconds Make Millions" | 2020-03 | https://www.thinkwithgoogle.com/_qs/documents/9757/Milliseconds_Make_Millions_report_hQYAbZJ.pdf | V | C |
| SRC-GOOGLE-SOASTA-2017 | An, "Find out how you stack up to new industry benchmarks for mobile page speed" (Think with Google) | 2017-02 | https://thinkwithgoogle.com/_qs/documents/57/mobile-page-speed-new-industry-benchmarks.pdf | V | C−/D |
| SRC-CHROMIUM-SCIENCE-2020 | "The Science Behind Web Vitals", Chromium Blog | 2020-05-21 | https://blog.chromium.org/2020/05/the-science-behind-web-vitals.html | V | B−/C |
| SRC-GOOGLE-PAGE-EXPERIENCE | Google Search Central, "Understanding page experience in Google Search results" | updated 2026-09-22 | https://developers.google.com/search/docs/appearance/page-experience | V | C (official) |
| SRC-WEBDEV-LCP-MISCONCEPTIONS | Kenny, "Common misconceptions about how to optimize LCP" | 2024-08-20 | https://web.dev/blog/common-misconceptions-lcp | V2 | B |
| SRC-WEBDEV-OPTIMIZE-LCP | Walton & Pollard, "Optimize LCP" | 2025-03-31 | https://web.dev/articles/optimize-lcp | V | C |
| SRC-WEBDEV-LCP-LAZY | Arntz & Viscomi, "The performance effects of too much lazy-loading" | 2021 | https://web.dev/articles/lcp-lazy-loading | V2 | B |
| SRC-WEBDEV-FETCHPRIORITY | Osmani, Sohoni, Meenan, Pollard, "Optimize resource loading with the Fetch Priority API" | undated | https://web.dev/articles/fetch-priority | V2 | C |
| SRC-OSMANI-FETCHPRIORITY-2022 | Osmani, "Fetch Priority" (Etsy result) | 2022-08-14 | https://addyosmani.com/blog/fetch-priority/ | V2 | B− |
| SRC-WEBDEV-BFCACHE | web.dev, "Back/forward cache" | updated 2026-10-16 | https://web.dev/articles/bfcache | V2 | B |
| SRC-SHOPIFY-SPECULATION-2026 | Krzeszowiak, "Faster storefront navigations with moderate speculation rules" | 2026-05-04 | https://performance.shopify.com/blogs/blog/faster-storefront-navigations-with-moderate-speculation-rules | V2 | B |
| SRC-SHOPIFY-EARLYHINTS-2026 | Krzeszowiak, "Faster Shopify storefronts with automatic Early Hints" | 2026-08-28 | https://performance.shopify.com/blogs/blog/faster-shopify-storefronts-with-automatic-early-hints | V2 | B |
| SRC-THIRD-PARTY-WEB-2024 | Hulce, third-party-web (HTTP Archive, July 2024) | 2024-07 | https://github.com/patrickhulce/third-party-web | V2 | B (lab) |
| SRC-WEBDEV-LAB-FIELD | web.dev, "Why lab and field data can be different" | undated | https://web.dev/articles/lab-and-field-data-differences | V2 | C |
| SRC-VISCOMI-LH-CRUX-2021 | Viscomi, "Correlating Lighthouse scores to page-level CrUX data" | 2021-06-08 | https://discuss.httparchive.org/t/correlating-lighthouse-scores-to-page-level-crux-data/2164 | V2 | B |
| SRC-WEBKIT-SAFARI262 | "WebKit Features for Safari 26.2" (LCP and Event Timing) | 2025-12-12 | https://webkit.org/blog/17640/webkit-features-for-safari-26-2/ | V2 | A |
| SRC-RUSSELL-GAP-2026 | Russell, "The Performance Inequality Gap, 2026" | 2025-11-24 | https://infrequently.org/2025/11/performance-inequality-gap-2026/ | V2 | C |

### E.5 Retention, activation, engagement, messaging

| Key | Source | Date | URL | Ver | Grade |
|---|---|---|---|---|---|
| SRC-LENNY-RETENTION-2020 | Rachitsky & Winters, "What is good retention", Lenny's Newsletter | 2020-06-09 | https://www.lennysnewsletter.com/p/what-is-good-retention-issue-29 | V | C |
| SRC-LENNY-ACTIVATION-RATE-2022 | Rachitsky & Timen, "What is a good activation rate" | 2022-10-25 | https://www.lennysnewsletter.com/p/what-is-a-good-activation-rate | V | C |
| SRC-LENNY-ACTIVATION-METRIC-2022 | Rachitsky, "How to determine your activation metric" (paywalled after intro) | 2022-11-08 | https://www.lennysnewsletter.com/p/how-to-determine-your-activation | V (intro) | C |
| SRC-AMPLITUDE-BENCH-2025 | Amplitude 2025 Product Benchmark Report blog posts (7% rule; B2B; e-commerce; leaky bucket) | 2025-09-30 to 2025-12-18 | https://www.amplitude.com/blog/7-percent-retention-rule ; https://www.amplitude.com/blog/leaky-bucket-problem | V | B [vendor] |
| SRC-AMPLITUDE-2024 | Amplitude, retention rates across industries | 2024-05-13 | https://amplitude.com/blog/retention-rates-across-industries | V | B/D [vendor] |
| SRC-MIXPANEL-2024 | Mixpanel 2024 Benchmarks Report | 2024-01-17 | https://mixpanel.com/wp-content/uploads/2024/01/2024_Benchmarks_Report.pdf | V | B [vendor] |
| SRC-BRAZE-RETENTION-2026 | Braze, mobile app retention (AppsFlyer D30 data) | 2026-07-24 | https://www.braze.com/resources/articles/mobile-app-retention | V | D [vendor] |
| SRC-CHARTMOGUL-RETENTION-2023 | ChartMogul SaaS Retention Report | 2023-11-01 | https://chartmogul.com/reports/saas-retention-report/ | V | B [vendor] |
| SRC-REVENUECAT-2025 | RevenueCat, State of Subscription Apps 2025 | 2025 | https://www.revenuecat.com/state-of-subscription-apps-2025/ | V | B [vendor] |
| SRC-BALFOUR-PMF-2013 | Balfour, "The Never Ending Road To Product Market Fit" | 2013-12-11 | https://www.brianbalfour.com/essays/product-market-fit | V | C |
| SRC-A16Z-RETENTION-2025 | Rodriguez & Immerman (a16z), "Retention Is All You Need" | 2025-09-10 | https://a16z.com/ai-retention-benchmarks/ | V | C |
| SRC-CHEN-POWERUSER-2018 | Jin and Chen, "The Power User Curve" | 2018 | https://andrewchen.com/power-user-curve/ | V | C |
| SRC-CHEN-DAUMAU-2018 | Chen, "DAU/MAU is an important metric… but here's where it fails" | 2018-07-23 | https://andrewchen.com/dau-mau-is-an-important-metric-but-heres-where-it-fails/ | V | C |
| SRC-SEQUOIA-HEALTH | Sequoia Data Science, "Measuring Product Health" | undated (c.2018) | https://articles.sequoiacap.com/measuring-product-health | V | C |
| SRC-HSU-GROWTH-ACCOUNTING | Hsu, "Diligence at Social Capital" parts 1–2 (growth accounting, quick ratio) | c.2018 (date unverified; Medium 403) | https://medium.com/swlh/diligence-at-social-capital-part-1-accounting-for-user-growth-4a8a449fddfc | V2 | C |
| SRC-TWITTER-ELMAN-2017 | Ellis & Brown, *Hacking Growth* excerpt on Mattermark (Twitter "~30 follows") | 2017-04-25 | https://mattermark.com/putting-it-all-together-how-josh-elman-identified-a-growth-driver-at-twitter/ | V | D/C |
| SRC-DUOLINGO-FRR-2017 | First Round Review, "The Tenets of A/B Testing from Duolingo's Master Growth Hacker" (Gotthilf) | 2017-07-17 | https://review.firstround.com/the-tenets-of-a-b-testing-from-duolingos-master-growth-hacker/ | V | B− |
| SRC-DUOLINGO-LENNY-2023 | Mazal, "How Duolingo reignited user growth", Lenny's Newsletter | 2023-02-28 | https://www.lennysnewsletter.com/p/how-duolingo-reignited-user-growth | V | B |
| SRC-DUOLINGO-STREAK-2017 | Loh, Duolingo blog, streaks | 2017-05-10 | https://blog.duolingo.com/how-streaks-keep-duolingo-learners-committed-to-their-language-goals | V | B |
| SRC-DUOLINGO-STREAK-2020 | Yu, Duolingo blog, "Improving the streak" | 2020-11-19 | https://blog.duolingo.com/improving-the-streak | V | B |
| SRC-DUOLINGO-STREAK-2022 | Mansur, Duolingo blog, "How Duolingo streak builds habit" | 2022-01-31 | https://blog.duolingo.com/how-duolingo-streak-builds-habit | V | B/C |
| SRC-CHAMELEON-2025 | Chameleon, product tour benchmark report | 2025 | https://www.chameleon.io/benchmark-report | V | D [vendor] |
| SRC-LALLY-2010 | Lally et al., "How are habits formed", EJSP 40(6) | 2010 | (Wiley; secondary: https://www.thebehavioralscientist.com/articles/how-long-to-form-a-habit) | V2 | C |
| SRC-SINGH-2024 | Singh et al., habit formation review, Healthcare 12(23):2488 | 2024-12 | (MDPI) | V2 | B− |
| SRC-LINKEDIN-EMAIL-2016 | Gupta, "Less Is More: Optimizing Email Volume" parts 1–2 (LinkedIn Engineering); KDD 2016 | 2016-06/07 | https://www.linkedin.com/blog/engineering/archive/less-is-more-optimizing-email-volume-part-1 | V | B |
| SRC-META-NOTIF-2022 | Analytics at Meta, "Notifications: why less is more" (via repost) | 2022-12-19 | https://exde601e.blogspot.com/2023/01/notifications-why-less-is-more.html | V2 | B |
| SRC-PINTEREST-NOTIF-2018 | Zhao et al., "Notification Volume Control and Optimization System at Pinterest", KDD | 2018 | https://www.kdd.org/kdd2018/accepted-papers/view/notification-volume-control-and-optimization-system-at-pinterest | V2 | B |
| SRC-WOHLLEBE-2021 | Wohllebe et al., push notification frequency RCT, Innovative Marketing | 2021 | https://www.businessperspectives.org/index.php/journals/innovative-marketing/issue-382/mobile-apps-in-retail-effect-of-push-notification-frequency-on-app-user-behavior | V2 | B− |
| SRC-FITZ-2019 | Fitz et al., "Batching smartphone notifications…", Computers in Human Behavior 101 | 2019 | (journal) | V2 | B− |
| SRC-GMAIL-SENDERS | Google, Email sender guidelines | 2024 (updated) | https://support.google.com/a/answer/14229414?hl=en | V | A (policy) |
| SRC-YAHOO-SENDERS | Yahoo Sender Hub, best practices | 2024 | https://senders.yahooinc.com/best-practices/ | V | A (policy) |
| SRC-LITMUS-MPP | Litmus, Apple Mail Privacy Protection for marketers | 2021 | https://www.litmus.com/blog/apple-mail-privacy-protection-for-marketers | V | B [vendor] |
| SRC-MAILCHIMP-BENCH | Mailchimp email marketing benchmarks (data to Dec 2023) | 2023-12 | https://mailchimp.com/resources/email-marketing-benchmarks/ | V | D [vendor] |
| SRC-AIRSHIP-2025 | Airship 2025 Push Notification Benchmarks | 2025 | https://growth.airship.com/rs/313-QPJ-195/images/Airship-2025-Push-Notification-Benchmarks-EN.pdf | V | D/B− [vendor] |
| SRC-MCCLURE-AARRR | McClure, "Startup Metrics for Pirates" (origin 2006 vs 2007 disputed) | 2006/2007 | (original offline) | V2 | C |
| SRC-REFORGE-LOOPS-2018 | Balfour, Winters, Kwok, Chen, "Growth Loops are the New Funnels", Reforge | 2018-07-31 | https://www.reforge.com/blog/growth-loops | V | C |
| SRC-BALFOUR-FOURFITS | Balfour, "Four Fits" | undated (c.2017) | https://brianbalfour.com/four-fits-growth-framework | V | C |
| SRC-RICE-INTERCOM | McBride, "RICE: Simple prioritization for product managers", Intercom | page 2018-01-05 | https://www.intercom.com/blog/rice-simple-prioritization-for-product-managers/ | V | C |
| SRC-GILAD-CONFIDENCE | Gilad, "The Tool that Will Help You Choose Better Product Ideas" (Confidence Meter) | undated | https://itamargilad.com/the-tool-that-will-help-you-choose-better-product-ideas/ | V | C |

### E.6 Measurement, privacy, attribution, bots

| Key | Source | Date | URL | Ver | Grade |
|---|---|---|---|---|---|
| SRC-THALES-BOTS-2026 | Thales/Imperva 2026 Bad Bot Report (2025 data) | 2026-04 | https://softprom.com/sites/default/files/materials/Imperva%20-%20Bad%20Bot%20Report%20April%202026.pdf | V | B [vendor] |
| SRC-IMPERVA-BOTS-2025 | Imperva 2025 Bad Bot Report blog (2024 data) | 2025-04-15 | https://www.imperva.com/blog/2025-imperva-bad-bot-report-how-ai-is-supercharging-the-bot-threat/ | V | B [vendor] |
| SRC-CLOUDFLARE-YIR-2025 | Belson, "Cloudflare Radar 2025 Year in Review" | 2025-12-15 | https://blog.cloudflare.com/radar-2025-year-in-review | V | B [vendor] |
| SRC-CLOUDFLARE-CRAWL-2025 | Tomé, "The crawl-to-click gap" | 2025-08-29 | https://blog.cloudflare.com/crawlers-click-ai-bots-training/ | V | B [vendor] |
| SRC-GA4-BOTS | GA4 Help, known bot-traffic exclusion | undated | https://support.google.com/analytics/answer/9888366 | V | A |
| SRC-PLAUSIBLE-BOTTEST-2025 | Shandily (Plausible), "Testing bot traffic filtering in Google Analytics" | 2025-05-22 | https://plausible.io/blog/testing-bot-traffic-filtering-google-analytics | V | D [vendor] |
| SRC-CLICKPORT-2026 | Karpik (Clickport), GA4 bot traffic test | 2026-03 | https://clickport.io/blog/ga4-bot-traffic-test | V | D [vendor] |
| SRC-PLAUSIBLE-BOTDOCS | Plausible docs, bot traffic filtering | 2026-11-06 | https://plausible.io/docs/bot-traffic-filtering | V | C [vendor] |
| SRC-FATHOM-BOTS | Fathom docs, bot detection | undated | https://usefathom.com/docs/features/bot-detection | V | C [vendor] |
| SRC-POSTHOG-BOTS | PostHog docs, bot detection and managing bot traffic | undated | https://posthog.com/docs/web-analytics/bot-detection | V | C [vendor] |
| SRC-WEBKIT-ITP | WebKit, Tracking Prevention in WebKit (living doc); "Full Third-Party Cookie Blocking and More" (2020-03-24) | undated / 2020 | https://webkit.org/tracking-prevention/ ; https://webkit.org/blog/10218/full-third-party-cookie-blocking-and-more/ | V | A |
| SRC-WEBKIT-ITP22-2019 | Wilander, "Intelligent Tracking Prevention 2.2" | 2019-04-24 | https://webkit.org/blog/8828/intelligent-tracking-prevention-2-2/ | V | A |
| SRC-WEBKIT-CNAME-2020 | Wilander, "CNAME Cloaking and Bounce Tracking Defense" | 2020-11-12 | https://webkit.org/blog/11338/cname-cloaking-and-bounce-tracking-defense/ | V | A |
| SRC-WEBKIT-PB2-2024 | WebKit, "Private Browsing 2.0" (Link Tracking Protection, Private Browsing only) | 2024-07-16 | https://webkit.org/blog/15697/private-browsing-2-0/ | V | A |
| SRC-WEBKIT-SAFARI26 | WebKit, Safari 26.0 features | 2025-09-15 | https://webkit.org/blog/17333/webkit-features-in-safari-26-0/ | V | A |
| SRC-WEBKIT-SAFARI27 | WebKit, Safari 27.0 features (no tracking-prevention changes) | 2026-09-17 | https://webkit.org/blog/18325/webkit-features-for-safari-27-0/ | V | A |
| SRC-FIREFOX-TCP-2022 | Mozilla, Total Cookie Protection default | 2022-06-14 | https://blog.mozilla.org/en/products/firefox/firefox-rolls-out-total-cookie-protection-by-default-to-all-users-worldwide/ | V | A |
| SRC-FIREFOX-ETP-MATRIX | Firefox ETP feature matrix (query stripping Strict only) | undated | https://firefox-source-docs.mozilla.org/toolkit/components/antitracking/anti-tracking/etp-matrix/index.html | V | A |
| SRC-FIREFOX-REFERRER-2021 | Mozilla, "Firefox 87 trims HTTP Referrers by default" | 2021-03-22 | https://blog.mozilla.org/security/2021/03/22/firefox-87-trims-http-referrers-by-default-to-protect-user-privacy/ | V | A |
| SRC-CHROME-REFERRER-2020 | Nalpas, "A new default Referrer-Policy for Chrome" | 2020 | https://developer.chrome.com/blog/referrer-policy-new-chrome-default | V | A |
| SRC-CHROME-PS-2025 | Chavez, Privacy Sandbox next steps (2025-04-22) and retirement update (2025-10-17) | 2025 | https://privacysandbox.google.com/blog/privacy-sandbox-next-steps ; https://privacysandbox.google.com/blog/update-on-plans-for-privacy-sandbox-technologies | V | A |
| SRC-PLAUSIBLE-DATA-POLICY | Plausible data policy (daily salt) | updated 2026-11 | https://plausible.io/data-policy | V | A (own behaviour) |
| SRC-FATHOM-SALTS | Fathom docs, hashes and salts | undated | https://usefathom.com/docs/troubleshooting/hashes-salts | V | A (own behaviour) |
| SRC-SIMPLEANALYTICS-UNIQUE | Simple Analytics docs, unique visits | undated | https://docs.simpleanalytics.com/explained/unique-visits | V | A (own behaviour) |
| SRC-GOOGLE-CONSENT-MODE | Google Tag Platform, consent mode concepts | undated | https://developers.google.com/tag-platform/security/concepts/consent-mode | V | A |
| SRC-GA4-MODELLING | GA4 Help, behavioural modelling for consent mode (eligibility) | undated | https://support.google.com/analytics/answer/11161109 | V | A |
| SRC-BIELOVA-2024 | Bielova et al., "The Effect of Design Patterns on (Present and Future) Cookie Consent Decisions", USENIX Security | 2024-08 | https://usenix.org/system/files/usenixsecurity24-bielova.pdf | V | A (design effect) |
| SRC-NOUWENS-2020 | Nouwens et al., "Dark Patterns after the GDPR", CHI | 2020 | https://arxiv.org/abs/2001.02479 | V | A/B |
| SRC-DIDOMI-2026 | Didomi, average consent rate benchmark Europe (2025 data) | 2026-03-19 | https://didomi.io/blog/benchmark-average-consent-rate-europe | V | B/D [vendor] |
| SRC-EYEO-2026 | eyeo, Ad-blocking report 2026 | 2026-05 | https://eyeo.com/wp-content/uploads/2026/05/eyeo_2026-ad-blocking-report.pdf | V | B− [vendor] |
| SRC-PLAUSIBLE-ADBLOCK-2021 | Saric (Plausible), GA blocked by ad blockers (2021 study, updated 2026) | 2021 / 2026-05-12 | https://plausible.io/blog/google-analytics-adblockers-missing-data | V | D [vendor] |
| SRC-GOOGLE-ATTRIBUTION-2023 | Google Ads Help, removal of rules-based attribution models | 2023-04-06 | https://support.google.com/google-ads/answer/13427716 | V | A |
| SRC-GROUPON-2014 | McKenna (Groupon) de-indexing experiment, via SEJ | 2014-07-15 | https://www.searchenginejournal.com/study-shows-organic-search-responsible-64-web-traffic/111791/ | V2 | C |
| SRC-GA4-CAMPAIGN-SESSION | GA4 Help, sessions (a new campaign doesn't start a new session) | undated | https://support.google.com/analytics/answer/9964640 | V | A |
| SRC-GA4-CHANNELS | GA4 Help, default channel group ("AI Assistant") | undated | https://support.google.com/analytics/answer/9756891 | V | A |
| SRC-GA4-ENGAGED | GA4 Help, engaged sessions and bounce rate (>10 s, key event, or ≥2 views) | undated | https://support.google.com/analytics/answer/12195621 | V | A |
| SRC-GA4-THRESHOLDS | GA4 Help, data thresholds | undated | https://support.google.com/analytics/answer/9383630 | V | A |
| SRC-SER-CHATGPT-UTM-2025 | Search Engine Roundtable, ChatGPT adds UTM to links | 2025-06-16 | https://www.seroundtable.com/openai-chatgpt-analytics-update-39590.html | V | C |
| SRC-SER-CHATGPT-UTM-2026 | Search Engine Roundtable, ChatGPT UTM parameters missing (Oct 2026) | 2026-10-15 | https://www.seroundtable.com/utm-parameters-missing-chatgpt-42299.html | V | C |
| SRC-SEER-AI-REFERRALS | Seer Interactive, are AI sites sending you traffic | 2024-12-02, updated 2026-06-22 | https://www.seerinteractive.com/insights/are-ai-sites-like-chatgpt-sending-your-website-traffic | V | C |
| SRC-SEGMENT-TRACKING | Twilio Segment, tracking plan best practices | undated | https://www.twilio.com/docs/segment/protocols/tracking-plan/best-practices | V | C |
| SRC-AMPLITUDE-PLAYBOOK | Amplitude, data planning playbook | undated | https://amplitude.com/docs/data/data-planning-playbook | V | C |
| SRC-POSTHOG-BESTPRACTICES | PostHog, product analytics best practices | undated | https://posthog.com/docs/product-analytics/best-practices | V | C |
| SRC-MIXPANEL-IDMERGE | Mixpanel, Simplified ID Merge | undated | https://docs.mixpanel.com/docs/tracking-methods/id-management/identifying-users-simplified | V | C |
| SRC-PERMAGENT-CODE | Permagent source: `crates/goose-server/src/routes/analytics_snippet.js` (v2), `first_party_analytics.rs` relay brief, `docs/architecture/LOCAL_FIRST_WEB_ANALYTICS.md` | 2026-11-09 (HEAD 524a8cbd4) | (repo) | V | — |

### E.7 Search, AI search and acquisition

| Key | Source | Date | URL | Ver | Grade |
|---|---|---|---|---|---|
| SRC-PEW-AIO-2025 | Chapekis & Lieb, Pew Research Center, clicks with AI summaries | 2025-07-22 | https://www.pewresearch.org/short-reads/2025/07/22/google-users-are-less-likely-to-click-on-links-when-an-ai-summary-appears-in-the-results/ | V | B |
| SRC-AHREFS-AIO-CTR-2025 | Ahrefs, "AI Overviews reduce clicks" | 2025-04-17 | https://ahrefs.com/blog/ai-overviews-reduce-clicks/ | V | B [vendor] |
| SRC-AHREFS-AIO-CTR-2026 | Ahrefs, AI Overviews CTR update | 2026-02-04 | https://ahrefs.com/blog/ai-overviews-reduce-clicks-update/ | V | B [vendor] |
| SRC-SEER-AIO-CTR-2025 | McDonald (Seer), AIO impact on Google CTR, Sept 2025 update | 2025-11-04 | https://www.seerinteractive.com/insights/aio-impact-on-google-ctr-september-2025-update | V | B/C |
| SRC-SEMRUSH-AIO-2025 | Semrush AI Overviews study | 2025-12-15 | https://www.semrush.com/blog/semrush-ai-overviews-study/ | V | B [vendor] |
| SRC-CONDUCTOR-2026 | Conductor, 2026 AEO/GEO Benchmarks (AIO prevalence; AI referral share) | updated 2026-07-06 | https://www.conductor.com/academy/aeo-geo-benchmarks-report/ | V | B [vendor] |
| SRC-GOOGLE-REID-2025 | Reid (Google), "AI in Search is driving more queries and higher quality clicks" | 2025-08-06 | https://blog.google/products/search/ai-search-driving-more-queries-higher-quality-clicks/ | V | D (self-interested) |
| SRC-GOOGLE-EARNINGS-2025-26 | Alphabet earnings remarks (AIO 1.5bn → 2bn+ monthly users; AI Mode 75M+ DAU, Q3 2025; Q3 2026 remarks) | 2025-04-24 to 2026-10-28 | https://blog.google/inside-google/message-ceo/alphabet-earnings-q2-2025/ | V | A (claim) / B (fact) |
| SRC-CHEGG-2025 | Chegg Q4 2024 results (non-subscriber traffic −49%) | 2025-02-24 | https://investor.chegg.com/Press-Releases/press-release-details/2025/Chegg-Reports-2024-Fourth-Quarter-and-Full-Year-Financial-Results/default.aspx | V | C |
| SRC-GOOGLE-AI-GUIDE-2025 | Mueller, "Top ways to ensure your content performs well in Google's AI experiences" | 2025-05-21 | https://developers.google.com/search/blog/2025/05/succeeding-in-ai-search | V | A (platform) |
| SRC-GOOGLE-AI-FEATURES | Google Search Central, AI features and your website | undated | https://developers.google.com/search/docs/appearance/ai-features | V | A (platform) |
| SRC-GOOGLE-RANKING-SYSTEMS | Google, ranking systems guide (helpful content folded into core, Mar 2024) | updated 2025-12-10 | https://developers.google.com/search/docs/appearance/ranking-systems-guide | V | A |
| SRC-GOOGLE-SEO-STARTER | Google, SEO Starter Guide | undated | https://developers.google.com/search/docs/fundamentals/seo-starter-guide | V | A |
| SRC-GOOGLE-LINKS | Google, crawlable links | undated | https://developers.google.com/search/docs/crawling-indexing/links-crawlable | V | A |
| SRC-ZYPPY-TITLES-2022 | Shepard (Zyppy), Google title rewrite study | 2022 | https://zyppy.com/seo/google-title-rewrite-study/ | V | B/C |
| SRC-AHREFS-META-2020 | Ahrefs, meta description rewrite study | 2020-10-09 | https://ahrefs.com/blog/meta-description-study/ | V | B/C [vendor] |
| SRC-AHREFS-ZERO-TRAFFIC-2023 | Ahrefs, search traffic study (96.55% of pages get zero traffic) | 2023-12-01 | https://ahrefs.com/blog/search-traffic-study/ | V | B [vendor] |
| SRC-AHREFS-AIO-CITATIONS-2025 | Linehan (Ahrefs), AI Overview citations vs rankings | 2025-07-21 | https://ahrefs.com/blog/search-rankings-ai-citations/ | V | B [vendor] |
| SRC-AHREFS-AITRAFFIC-2025 | Linehan (Ahrefs), AI traffic study | 2025-02-06 | https://ahrefs.com/blog/ai-traffic-study/ | V | B [vendor] |
| SRC-ADOBE-AI-2026 | Adobe Digital Insights via TechCrunch (Q1 2026 AI referrals +393%, conversion +42% in March) and Digital Commerce 360 (2026-06-17) | 2026-04-16 | https://techcrunch.com/2026/04/16/ai-traffic-to-us-retailers-rose-393-in-q1-and-its-boosting-their-revenue-too/ | V | B [vendor] |

### E.8 Unverified items (do not encode as facts)

- **"53% of mobile visits abandoned if >3 s."** Method undisclosed (DoubleClick, 2016). Grade D; don't use as a threshold.
- **"Amazon: 100 ms = 1% sales."** Slide-level anecdote (Linden, 2006). Grade D.
- **"Akamai: 100 ms = −7% conversion"** (2017). Unverified vendor claim.
- **"Searchers convert 1.8×", "Forrester 2–3×".** Origin not found.
- **Slack "2,000 messages".** No primary source.
- **"Autocomplete makes forms 30% faster."** No primary source.
- **Similarweb "zero-click 56% → 69%".** Not found.
- **Portent "~70% meta descriptions rewritten".** 404.
- **Lindgaard 2006 "50 ms first impression".** Not accessed.
- **The 2019 a16z "smile curve" attribution.**
- **"LCP good is now 2.0 s" (2026 SEO blogs).** Contradicted by web.dev; treat as false.
- **Spool & Schroeder's "35%".** Secondary only.
- **Social login, "contact sales vs show prices", annual-plan defaults, cancellation save offers.** No reliable figure.
- **Paddle/ProfitWell "20–40% of churn is involuntary".** No method given.
- **Safari 27 tracker-blocking claims (IP-based, email-ID).** Not on webkit.org.
- **Cloudflare's alleged native-app referrer caveat.**
- **Exact GA4 rules-model removal date (Sept vs Oct 2023).**
- **Penske/DMG lawsuits against Google.** Not checked.
