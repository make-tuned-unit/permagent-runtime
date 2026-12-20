# Henry release plan · 19 December 2026

## What the owner sees

Home answers three questions in one glance. What is moving? What needs my decision? What happens next? A project can keep working after the owner closes Home. The app distinguishes queued, running, evidence received, accepted, landed and measured. Those claims require different evidence. A green test run alone cannot establish a business improvement.

## Dependencies and ownership

```mermaid
flowchart TD
  A[Recover Gemini work and baseline] --> B[Isolate voice requests and reviewers]
  A --> C[Compact Home and decision review]
  A --> D[CLI capacity and measured spend]
  A --> E[Mesh proofs, consent and split progress]
  B --> F[Phone and watch proposal queue]
  F --> G[Project, notes, research and dispatch]
  F --> H[Guard report refresh and fix requests]
  F --> I[Analytics report]
  C --> J[Live approval and progress on Home]
  D --> J
  G --> J
  H --> J
  I --> J
  J --> K[Lead integration and independent Codex review]
  E --> K
  K --> L[Full merged checks]
  L --> M[Signed candidate and pairing verification]
  M --> N[Idle check, backup, install, health or rollback]
  G --> O[Observe exact landing and measure outcome]
  H --> P[Independent post-fix Guard coverage]
  I --> Q[Owner-defined funnel and attributable revenue]
  O --> R[Supervised project improvement pilot]
  P --> R
  Q --> R
  N --> R
```

The lead owns recovery, Home, the Guard bridge, integration, release checks and rollback. The mobile agent owns authenticated proposals and project execution. The usage agent owns the charts, and the Mesh agent owns peer and runner validation and split progress. An independent Codex reviewer checks the combined patch after the lead reviews each branch. No agent independently installs or publishes.

## Release evidence

- **Voice** — Exercise concurrent typed and voice models including tool inspectors. Test expiration, duplicate approvals, interrupted audio, stop between steps and rejected device credentials. Only an owner action can release a proposed brief. Keep the project's normal review, spend, pause and landing policies.
- **Home** — Verify decisions, scope, checks, stale reads, focus, keyboard navigation, both themes, narrow windows and preserved custom layouts. Separate CLI quotas from measured model spend. Missing readings never count as zero.
- **Guard** — Use existing owner-configured local advisory sources. Report skipped projects, partial delivery and issued goals. Never use the absence of a finding in an imported report as proof of a fix. An independent, complete check of the exact candidate remains necessary for unattended security landing.
- **Mesh** — Exercise both consenting users, expired or revoked consent, stale executors, wrong pins, cancellation and bounded progress on fixture transports. Verify the installed runner and network performance separately on two consenting devices before general release.
- **Release** — Record exact revisions, real test counts and omissions. Verify signing, service management, idle state, backup, daemon health and version before declaring an installation successful. A blocked gate leaves the current installation running.

## Follow-on production gates

1. Match the candidate to its landing commit and deployment. Bind test receipts, responsible agent, review, timestamps, actual cost and rollback target to that change.
2. Require a named conversion event, denominator and window per project. Use attributable captured revenue with an explicit currency and refund policy. Keep daily comparisons comparable and report insufficient data.
3. Run a small, reversible proposal per project with a baseline, expected improvement, guardrail metrics and observation window. Limit concurrent changes and spend. Stop on regressions or stale data. Only promote a result once measurements justify it. Leave destructive actions, publishing and policy changes behind specific approvals.
4. Validate on actual paired devices and measure voice latency, frame time, split throughput, power and recovery under disconnect. Extend the pilot after a sampled audit of agent claims. No guarantee of perfect outcomes or unsupervised blanket access.

## Freefall review

Reviewed [Freefall's planner](https://github.com/walidboulanouar/freefall/blob/main/src/freefall/brain/loop.py), [change detector](https://github.com/walidboulanouar/freefall/blob/main/src/freefall/capture/gate.py) and [input monitor](https://github.com/walidboulanouar/freefall/blob/main/src/freefall/act/interrupt.py). Its bounded loop, stale-plan checks, explicit unverified outcome and interruption model fit Henry. The first application is to interruptible, owner-reviewed operations using native app state. Future Mac control should re-read the target after focus changes and evaluate postconditions before retrying. Retain existing accessibility targeting and consequence gates. The public project was inspected as source only. No external screen service, new input monitor or capture permission was enabled.
