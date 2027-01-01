//! The objective model knowledge base — measured, vendor-neutral attributes for
//! the models a user might have access to, so the router can recommend the best
//! fit per workflow role from DATA, not from vendor preference.
//!
//! ## Why this exists
//!
//! The tiered packs in [`super::packs`] carry a chosen *default* set of models.
//! The standing rule for the recommender is the opposite of a default: **no model is
//! set by default, and the agent must recommend from measured attributes with no
//! bias toward the vendor whose runtime this is.** That recommendation needs an
//! objective, updatable data source — this module.
//!
//! ## What a row is
//!
//! Each [`ModelKnowledge`] row states, for one `provider`/`model`, the objective
//! attributes the [`super::recommend`] recommender scores against:
//!
//! - `edit_format_reliability` (0..1) — how reliably the model emits a correct,
//!   applyable diff/edit. The EDIT role's hard requirement.
//! - `orchestration_strength` (0..1) — long-horizon / agentic / tool-orchestration
//!   capability. The ORCHESTRATE and REVIEW roles' primary metric.
//! - `input_usd_per_mtok` / `output_usd_per_mtok` — published per-token price.
//! - `cache_support` — whether the provider offers prompt caching for this model
//!   (prompt caches are provider+model-scoped; the cache guard uses this).
//! - `context_window` — max input tokens.
//! - `is_local` — runs on-device (Ollama etc.), $0 and private by construction.
//! - `family` — the vendor family, used ONLY to prefer a *different* family for
//!   REVIEW (diversity), never to prefer a particular vendor.
//!
//! ## Sourcing (cite the metric per row)
//!
//! The seed values are drawn from PUBLIC, measured sources and are **approximate
//! and updatable** — the recommender's correctness is in its *logic* (which is
//! unit-tested against synthetic rows), not in any single seed number. Update a
//! row when a fresher measurement lands — and bump [`KB_SNAPSHOT_DATE`], which
//! [`kb_is_stale`] measures against so surfaces can say how old the numbers are.
//! Per-metric sources:
//!
//! - `edit_format_reliability` ← the aider polyglot "percent using correct edit
//!   format" / pass-rate leaderboard (aider.chat/docs/leaderboards). Diff-format
//!   reliability is exactly what that benchmark measures. Leaderboard snapshot
//!   read 2026-07-15.
//! - `orchestration_strength` ← SWE-bench Verified resolved-rate and comparable
//!   agentic/tool-use benchmarks (swebench.com / vals.ai), normalized to 0..1.
//!   Snapshot read 2026-07-15.
//! - pricing ← each vendor's published price list. Anthropic rows follow the
//!   Claude platform price table; MiniMax/Kimi rows agree with the canonical
//!   pricing table `super::cheap` ranks against (MiniMax-M2.5 0.30+1.20,
//!   kimi-k2.5 0.60+3.00) so this KB and the live ledger never disagree. That promise is enforced by
//!   `tests/pricing_coverage.rs`, which compares every priced row here with
//!   what the pricing pipeline bills.
//!
//! NO family preference is baked into the numbers or the logic: locals are
//! cheaper but weaker, frontier models are stronger but dearer, and the strong
//! edit-format / strong orchestration rows are spread across vendors — exactly as
//! the public leaderboards show (2026-07-15 snapshot: Google/Gemini 3 Pro tops
//! the aider edit-format column, Anthropic/Fable 5 tops SWE-bench Verified —
//! different vendors lead different metrics, so no single family is best at all).

/// One model's objective attributes. `&'static str` fields so the seed
/// [`KNOWN_MODELS`] table is a `const` and test rows are cheap literals; every
/// field is `Copy`, so the whole struct is `Copy`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelKnowledge {
    /// Provider id used for routing (matches `providers::create` / the
    /// declarative-provider `name`), e.g. "anthropic", "openai", "ollama".
    pub provider: &'static str,
    /// Concrete model id, e.g. "claude-sonnet-5".
    pub model: &'static str,
    /// Human-readable label for surfaces.
    pub display_name: &'static str,
    /// Vendor family, used ONLY for REVIEW family-diversity (never to prefer a
    /// vendor): "anthropic", "openai", "google", "xai", "moonshot", "minimax",
    /// "ollama".
    pub family: &'static str,
    /// Diff/edit-format reliability, 0..1 (aider polyglot edit-format leaderboard).
    pub edit_format_reliability: f64,
    /// Long-horizon / agentic orchestration capability, 0..1 (SWE-bench Verified).
    pub orchestration_strength: f64,
    /// Published input price, USD per million tokens.
    pub input_usd_per_mtok: f64,
    /// Published output price, USD per million tokens.
    pub output_usd_per_mtok: f64,
    /// Whether the provider offers prompt caching for this model.
    pub cache_support: bool,
    /// Max input context window, tokens.
    pub context_window: u32,
    /// Runs on-device (Ollama, llama.cpp, …) — $0 and private by construction.
    pub is_local: bool,
}

impl ModelKnowledge {
    /// A single blended reference price for ranking: the cost of the fixed
    /// 1M-input + 1M-output reference workload, i.e. `input + output` per MTok.
    /// Same shape as [`super::cheap`]'s ranking workload, so the recommender and
    /// the cheap-cloud ladder order models the same way. Local models are `0.0`.
    pub fn blended_cost_per_mtok(&self) -> f64 {
        if self.is_local {
            0.0
        } else {
            self.input_usd_per_mtok + self.output_usd_per_mtok
        }
    }
}

/// The seed knowledge base. Approximate, cited, and **updatable** — see the
/// module note. Covers the families a user is likely to have configured. NO
/// family is favored: the strong-edit and strong-orchestration rows are spread
/// across vendors, matching the public leaderboards.
pub static KNOWN_MODELS: &[ModelKnowledge] = &[
    // ── Anthropic — pricing per the Claude platform price table ──────────────
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-opus-4-8",
        display_name: "Claude Opus 4.8",
        family: "anthropic",
        // edit: aider well-formed-edit ~0.973–0.987 (Opus-4 proxy, LB 2026-07-15).
        // orch: SWE-bench Verified 88.6% (vals.ai LB 2026-07-15).
        edit_format_reliability: 0.975,
        orchestration_strength: 0.886,
        input_usd_per_mtok: 5.00,
        output_usd_per_mtok: 25.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-sonnet-5",
        display_name: "Claude Sonnet 5",
        family: "anthropic",
        // edit: aider well-formed-edit ~0.973–0.982 (Sonnet-4 proxy, LB 2026-07-15).
        // orch ~0.80: no single SWE-bench Verified row; sources span 0.727 (Anthropic
        // launch) to 0.821 (scaffolded), placed just below Opus 4.8.
        edit_format_reliability: 0.980,
        orchestration_strength: 0.80,
        input_usd_per_mtok: 2.00,
        output_usd_per_mtok: 10.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-haiku-5-5",
        display_name: "Claude Haiku 5.5",
        family: "anthropic",
        // edit 0.945 / orch 0.78: backed by swe-arm-30 / swe-val-30 (22-24/30 @
        // $0.013-$0.017/solve). Pricing matches published_pricing_upper_bound
        // ($0.50/$2.50 long-prompt envelope; short prompts <=100K settle at
        // $0.10/$0.50 via published_exact_settlement).
        edit_format_reliability: 0.945,
        orchestration_strength: 0.78,
        input_usd_per_mtok: 0.50,
        output_usd_per_mtok: 2.50,
        cache_support: true,
        context_window: 200_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-haiku-4-5-20251001",
        display_name: "Claude Haiku 4.5",
        family: "anthropic",
        // edit ~0.905 (Haiku-3.5 proxy 0.911, aider LB 2026-07-15).
        // orch 0.63: no public SWE-bench Verified row for Haiku 4.5 — small-model estimate.
        edit_format_reliability: 0.905,
        orchestration_strength: 0.63,
        input_usd_per_mtok: 1.00,
        output_usd_per_mtok: 5.00,
        cache_support: true,
        context_window: 200_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-fable-5-2",
        display_name: "Claude Fable 5.2",
        family: "anthropic",
        edit_format_reliability: 0.988,
        orchestration_strength: 0.96,
        input_usd_per_mtok: 8.00,
        output_usd_per_mtok: 40.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-opus-5-5",
        display_name: "Claude Opus 5.5",
        family: "anthropic",
        edit_format_reliability: 0.982,
        orchestration_strength: 0.935,
        input_usd_per_mtok: 4.00,
        output_usd_per_mtok: 20.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-sonnet-5-5",
        display_name: "Claude Sonnet 5.5",
        family: "anthropic",
        edit_format_reliability: 0.982,
        orchestration_strength: 0.87,
        input_usd_per_mtok: 2.00,
        output_usd_per_mtok: 10.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "anthropic",
        model: "claude-fable-5",
        display_name: "Claude Fable 5",
        family: "anthropic",
        // edit ~0.985 (Opus-4 no-thinking proxy 0.987, aider LB 2026-07-15).
        // orch: SWE-bench Verified 95.0% — current LB leader (vals.ai 2026-07-15).
        edit_format_reliability: 0.985,
        orchestration_strength: 0.95,
        input_usd_per_mtok: 10.00,
        output_usd_per_mtok: 50.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    // ── OpenAI — approximate published pricing; update from the platform ─────
    ModelKnowledge {
        provider: "openai",
        model: "gpt-6.2-astra",
        display_name: "GPT-6.2 Astra",
        family: "openai",
        edit_format_reliability: 0.985,
        orchestration_strength: 0.955,
        input_usd_per_mtok: 10.00,
        output_usd_per_mtok: 50.00,
        cache_support: true,
        context_window: 1_050_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-6.2-sol",
        display_name: "GPT-6.2 Sol",
        family: "openai",
        edit_format_reliability: 0.978,
        orchestration_strength: 0.90,
        input_usd_per_mtok: 2.00,
        output_usd_per_mtok: 10.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-6.1-terra",
        display_name: "GPT-6.1 Terra",
        family: "openai",
        edit_format_reliability: 0.960,
        orchestration_strength: 0.85,
        input_usd_per_mtok: 1.00,
        output_usd_per_mtok: 5.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-5.6-sol",
        display_name: "GPT-5.6 Sol",
        family: "openai",
        edit_format_reliability: 0.950,
        orchestration_strength: 0.83,
        input_usd_per_mtok: 4.00,
        output_usd_per_mtok: 20.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-5.6-terra",
        display_name: "GPT-5.6 Terra",
        family: "openai",
        edit_format_reliability: 0.940,
        orchestration_strength: 0.80,
        input_usd_per_mtok: 2.00,
        output_usd_per_mtok: 12.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-5.6-luna",
        display_name: "GPT-5.6 Luna",
        family: "openai",
        edit_format_reliability: 0.885,
        orchestration_strength: 0.60,
        input_usd_per_mtok: 0.20,
        output_usd_per_mtok: 1.20,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-5.6",
        display_name: "GPT-5.6",
        family: "openai",
        // Alias / flagship row — Sol pricing when the bare id is used.
        edit_format_reliability: 0.950,
        orchestration_strength: 0.83,
        input_usd_per_mtok: 4.00,
        output_usd_per_mtok: 20.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-5.6-mini",
        display_name: "GPT-5.6 mini",
        family: "openai",
        edit_format_reliability: 0.885,
        orchestration_strength: 0.60,
        input_usd_per_mtok: 1.00,
        output_usd_per_mtok: 6.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "openai",
        model: "gpt-5.4-mini",
        display_name: "GPT-5.4 mini",
        family: "openai",
        // pricing: canonical table $0.75/$4.50 (cache_read $0.075), 2026-03-17.
        // orch 0.62: mini / coding-harness estimate — clears the small-review
        // floor, below the large-diff strong floor. No SWE-bench Verified row.
        edit_format_reliability: 0.885,
        orchestration_strength: 0.62,
        input_usd_per_mtok: 0.75,
        output_usd_per_mtok: 4.50,
        cache_support: true,
        context_window: 400_000,
        is_local: false,
    },
    // ── DeepSeek — peak list price (api-docs.deepseek.com, 2026-10-02) ───────
    // Provider id is the configured declarative name (`custom_deepseek`).
    // `deepseek-chat` aliased to `deepseek-v4-flash` on the live API; DeepSeek's
    // page now lists only `deepseek-flash` / `deepseek-v4-pro` (2026-10-02).
    ModelKnowledge {
        provider: "custom_deepseek",
        model: "deepseek-v4-pro",
        display_name: "DeepSeek V4 Pro",
        family: "deepseek",
        // Peak $1.32/$3.96 from published_prices.rs (1M context).
        edit_format_reliability: 0.965,
        orchestration_strength: 0.86,
        input_usd_per_mtok: 1.32,
        output_usd_per_mtok: 3.96,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "custom_deepseek",
        model: "deepseek-reasoner",
        display_name: "DeepSeek Reasoner",
        family: "deepseek",
        // edit 0.950 / orch 0.84: backed by swe-arm-30 / swe-val-30 (25-27/30 @
        // $0.020/solve). Peak rate $0.30/$1.20 matches published_prices.rs
        // (DEEPSEEK_FLASH_PEAK).
        edit_format_reliability: 0.950,
        orchestration_strength: 0.84,
        input_usd_per_mtok: 0.30,
        output_usd_per_mtok: 1.20,
        cache_support: true,
        context_window: 128_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "custom_deepseek",
        model: "deepseek-chat",
        display_name: "DeepSeek Chat",
        family: "deepseek",
        // edit 0.905: V3-class proxy (aider). orch 0.62: flash / cheap-rung
        // estimate — clears the small-review floor. Peak rate; off-peak is half.
        edit_format_reliability: 0.905,
        orchestration_strength: 0.62,
        input_usd_per_mtok: 0.30,
        output_usd_per_mtok: 1.20,
        cache_support: true,
        context_window: 128_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "custom_deepseek",
        model: "deepseek-v4-flash",
        display_name: "DeepSeek V4 Flash",
        family: "deepseek",
        // Same billed model as `deepseek-chat` on 2026-08-25. Peak $0.30/$1.20
        // from published_prices.rs (the 2026-08-24 $0.00-ledger hole).
        edit_format_reliability: 0.905,
        orchestration_strength: 0.62,
        input_usd_per_mtok: 0.30,
        output_usd_per_mtok: 1.20,
        cache_support: true,
        context_window: 128_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "custom_deepseek",
        model: "deepseek-flash",
        display_name: "DeepSeek Flash",
        family: "deepseek",
        // The third spelling the live API answers to for the SAME billed model
        // as `deepseek-chat` / `deepseek-v4-flash`, and the one it actually
        // returned on 2026-09-18. It had no row, so every reply on it fell to
        // the no-published-price path and was costed at the provider's most
        // expensive known rate: a three-word spoken reply was estimated at
        // $11.11, which would have tripped the spend cap within a handful of
        // turns. Same peak rate as the two rows above, from the same source —
        // this adds a spelling, not a price.
        //
        // The date-suffix alias fallback cannot reach it: `deepseek-flash` and
        // `deepseek-v4-flash` differ by a version segment, not a date.
        edit_format_reliability: 0.905,
        orchestration_strength: 0.62,
        input_usd_per_mtok: 0.30,
        output_usd_per_mtok: 1.20,
        cache_support: true,
        context_window: 128_000,
        is_local: false,
    },
    // ── xAI — approximate ────────────────────────────────────────────────────
    ModelKnowledge {
        provider: "xai",
        model: "grok-4.5",
        display_name: "Grok 4.5",
        family: "xai",
        // pricing: xAI list $2/$6 (≤200K ctx; higher tier >200K), 2026-07-15.
        // edit 0.970 (Grok-4 proxy 0.973, aider LB 2026-07-15).
        // orch: SWE-bench Verified 86.6% (vals.ai LB 2026-07-15).
        edit_format_reliability: 0.970,
        orchestration_strength: 0.866,
        input_usd_per_mtok: 2.00,
        output_usd_per_mtok: 6.00,
        cache_support: false,
        context_window: 256_000,
        is_local: false,
    },
    // ── Google — Dec 2026 published pricing (standard paid tier, <=200k) ────
    ModelKnowledge {
        provider: "google",
        model: "gemini-4-carbon",
        display_name: "Gemini 4 Carbon",
        family: "google",
        edit_format_reliability: 0.986,
        orchestration_strength: 0.94,
        input_usd_per_mtok: 4.00,
        output_usd_per_mtok: 20.00,
        cache_support: true,
        context_window: 1_048_576,
        is_local: false,
    },
    ModelKnowledge {
        provider: "google",
        model: "gemini-4-argon",
        display_name: "Gemini 4 Argon",
        family: "google",
        edit_format_reliability: 0.984,
        orchestration_strength: 0.935,
        input_usd_per_mtok: 4.00,
        output_usd_per_mtok: 20.00,
        cache_support: true,
        context_window: 1_048_576,
        is_local: false,
    },
    ModelKnowledge {
        provider: "google",
        model: "gemini-4-neon",
        display_name: "Gemini 4 Neon",
        family: "google",
        edit_format_reliability: 0.980,
        orchestration_strength: 0.91,
        input_usd_per_mtok: 3.00,
        output_usd_per_mtok: 15.00,
        cache_support: true,
        context_window: 1_048_576,
        is_local: false,
    },
    ModelKnowledge {
        provider: "google",
        model: "gemini-4-hydrogen",
        display_name: "Gemini 4 Hydrogen",
        family: "google",
        edit_format_reliability: 0.955,
        orchestration_strength: 0.83,
        input_usd_per_mtok: 1.50,
        output_usd_per_mtok: 7.50,
        cache_support: true,
        context_window: 1_048_576,
        is_local: false,
    },
    ModelKnowledge {
        provider: "google",
        model: "gemini-3-pro",
        display_name: "Gemini 3 Pro",
        family: "google",
        // pricing: Google list $2/$12 (≤200K ctx; $4/$18 >200K), 2026-07-15.
        // edit 0.990: Gemini 2.5 Pro tops the aider well-formed-edit column at
        // 0.996–1.000 (LB 2026-07-15) — Gemini leads edit-format, at/above Claude;
        // corrected UP from 0.955 (removes the artificial Anthropic-on-top ordering).
        // orch ~0.80: SWE-bench Verified (Gemini 3.1 Pro 80.6%, vals.ai/llm-stats 2026-07-15).
        edit_format_reliability: 0.990,
        orchestration_strength: 0.80,
        input_usd_per_mtok: 2.00,
        output_usd_per_mtok: 12.00,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    // ── Moonshot / Kimi — pricing agrees with the canonical table ───────────
    ModelKnowledge {
        provider: "moonshot",
        model: "kimi-k3.1-pro",
        display_name: "Kimi K3.1 Pro",
        family: "moonshot",
        edit_format_reliability: 0.976,
        orchestration_strength: 0.90,
        input_usd_per_mtok: 2.00,
        output_usd_per_mtok: 10.00,
        cache_support: true,
        context_window: 1_048_576,
        is_local: false,
    },
    ModelKnowledge {
        provider: "moonshot",
        model: "kimi-k2.5",
        display_name: "Kimi K2.5",
        family: "moonshot",
        // edit 0.930 (Kimi-K2 proxy 0.929, aider LB 2026-07-15).
        // orch: SWE-bench Verified 76.8% (llm-stats LB 2026-07-15).
        // price 0.60/3.00 = Moonshot list price, matches canonical super::cheap table.
        edit_format_reliability: 0.930,
        orchestration_strength: 0.77,
        input_usd_per_mtok: 0.60,
        output_usd_per_mtok: 3.00,
        cache_support: false,
        context_window: 256_000,
        is_local: false,
    },
    // ── MiniMax — M4 (Dec 2026 flagship), M3.1-Flash, and legacy M2.5 ────────
    ModelKnowledge {
        provider: "minimax",
        model: "MiniMax-M4",
        display_name: "MiniMax M4",
        family: "minimax",
        // Launched 2026-12-03: 1M context, $0.80/$3.10 per 1M ($0.05 cache read),
        // natively multimodal inputs, thinking always on.
        edit_format_reliability: 0.945,
        orchestration_strength: 0.85,
        input_usd_per_mtok: 0.80,
        output_usd_per_mtok: 3.10,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "minimax",
        model: "MiniMax-M3.1-Flash",
        display_name: "MiniMax M3.1 Flash",
        family: "minimax",
        edit_format_reliability: 0.920,
        orchestration_strength: 0.78,
        input_usd_per_mtok: 0.15,
        output_usd_per_mtok: 0.60,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "minimax",
        model: "MiniMax-M2.5",
        display_name: "MiniMax M2.5",
        family: "minimax",
        // edit 0.910: no aider row; mid open-weight proxy.
        // orch: SWE-bench Verified 80.2% (llm-stats LB 2026-07-15) — corrected up from 0.66.
        // price 0.30/1.20 = MiniMax list price, matches canonical super::cheap table.
        edit_format_reliability: 0.910,
        orchestration_strength: 0.80,
        input_usd_per_mtok: 0.30,
        output_usd_per_mtok: 1.20,
        cache_support: false,
        // 204_800 = the canonical MiniMax-M2.5 window (providers/declarative/minimax.json);
        // corrected from an earlier 1_000_000 that contradicted the shipped provider data.
        context_window: 204_800,
        is_local: false,
    },
    // ── Z.AI / Zhipu GLM — pricing from the Z.AI list price table ───────────
    // All three rows priced from https://docs.z.ai/guides/overview/pricing
    // (fetched 2026-08-24); context/output limits from the per-model guides
    // under https://docs.z.ai/guides/llm/ (same date). Z.AI publishes no
    // SWE-bench Verified row, so `orchestration_strength` below is derived from
    // the nearest agentic benchmark Z.AI does publish and is APPROXIMATE — it is
    // not on the same measured scale as the SWE-bench-derived rows above.
    ModelKnowledge {
        provider: "zai",
        model: "glm-5.2",
        display_name: "GLM-5.2",
        family: "glm",
        // edit 0.940: no aider row; top-of-open-weight coding proxy (Z.AI reports
        // the highest open-source scores across several coding benchmarks).
        // orch 0.81: Terminal-Bench 2.1 81.0 vs Claude Opus 4.8 85.0 (docs.z.ai
        // glm-5.2 guide, 2026-08-24) — agentic proxy, not SWE-bench Verified.
        edit_format_reliability: 0.940,
        orchestration_strength: 0.81,
        input_usd_per_mtok: 1.40,
        output_usd_per_mtok: 4.40,
        cache_support: true,
        context_window: 1_000_000,
        is_local: false,
    },
    ModelKnowledge {
        provider: "zai",
        model: "glm-4.7",
        display_name: "GLM-4.7",
        family: "glm",
        // edit 0.930: no aider row; mid/high open-weight proxy, level with Kimi.
        // orch 0.79: LiveCodeBench V6 84.9 and tau^2-Bench 84.7 for tool
        // invocation (docs.z.ai glm-4.7 guide, 2026-08-24) — agentic proxy.
        edit_format_reliability: 0.930,
        orchestration_strength: 0.79,
        input_usd_per_mtok: 0.60,
        output_usd_per_mtok: 2.20,
        cache_support: true,
        context_window: 204_800,
        is_local: false,
    },
    ModelKnowledge {
        provider: "zai",
        model: "glm-4.5-air",
        display_name: "GLM-4.5 Air",
        family: "glm",
        // edit 0.880 / orch 0.62: ESTIMATES. The 106B Air variant has no public
        // aider or SWE-bench row; scored below the full GLM-4.5 line on the
        // strength of its parameter count alone. Cheapest paid Z.AI rung.
        edit_format_reliability: 0.880,
        orchestration_strength: 0.62,
        input_usd_per_mtok: 0.20,
        output_usd_per_mtok: 1.10,
        cache_support: true,
        context_window: 131_072,
        is_local: false,
    },
    // ── Ollama local ($0, private) ───────────────────────────────────────────
    ModelKnowledge {
        provider: "ollama",
        model: "qwen3-coder",
        display_name: "Qwen3-Coder (local)",
        family: "ollama",
        // edit 0.860 (aider LB 2026-07-15: Qwen3-235B 0.929 / 32B 0.836; local-coder
        // estimate between). orch 0.55: local-variant estimate, no public SWE-bench row.
        edit_format_reliability: 0.860,
        orchestration_strength: 0.55,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 256_000,
        is_local: true,
    },
    ModelKnowledge {
        provider: "ollama",
        model: "qwen3",
        display_name: "Qwen3 (local)",
        family: "ollama",
        // edit 0.760: small local Qwen3 (Qwen3-32B aider 0.836 is the upper bound,
        // LB 2026-07-15). orch 0.48: small-local estimate, no public SWE-bench row.
        edit_format_reliability: 0.760,
        orchestration_strength: 0.48,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 40_960,
        is_local: true,
    },
    // The models this machine's Ollama (:11434) actually has pulled, keyed by
    // the EXACT id `/api/tags` reports. 2026-09-18: the permanent-failure
    // fallback could only reach for the nightly split, which is down all day;
    // these rows are what let `cost_router::fallback` stand one of them in AND
    // let `reservation::is_free_local_pair` pass it as $0 — without a row the
    // spend gate refuses a free local call for want of a paid reservation.
    // All scores are ESTIMATES: no public aider/SWE-bench row exists for these
    // exact quantized pulls. Windows are the `num_ctx` each is served with
    // (`ollama show`: the Modelfile's own num_ctx, else the model's native
    // context_length).
    ModelKnowledge {
        provider: "ollama",
        model: "gemma4:e4b-it-qat",
        display_name: "Gemma 4 E4B (local)",
        family: "ollama",
        // Compact on-device Gemma 4 multimodal instruct pull (QAT).
        edit_format_reliability: 0.740,
        orchestration_strength: 0.45,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 131_072,
        is_local: true,
    },
    ModelKnowledge {
        provider: "ollama",
        model: "qwen2.5:7b",
        display_name: "Qwen2.5 7B (local)",
        family: "ollama",
        // edit 0.62 / orch 0.36: 7B general instruct model with native tool
        // calling; well below the 32B-class qwen3 row (0.76 / 0.48).
        edit_format_reliability: 0.620,
        orchestration_strength: 0.36,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 32_768,
        is_local: true,
    },
    ModelKnowledge {
        provider: "ollama",
        model: "qwen25-16k:latest",
        display_name: "Qwen2.5 7B, 16k window (local)",
        family: "ollama",
        // Same qwen2.5 7B weights as `qwen2.5:7b`, repackaged with a 16k
        // num_ctx and temperature 0 — same capability estimate, smaller window.
        edit_format_reliability: 0.620,
        orchestration_strength: 0.36,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 16_384,
        is_local: true,
    },
    ModelKnowledge {
        provider: "ollama",
        model: "qwen2.5-coder:7b",
        display_name: "Qwen2.5-Coder 7B (local)",
        family: "ollama",
        // edit 0.66: code-tuned, better at diffs than the general 7B. orch
        // 0.34: its tool calls are less reliable than the general instruct
        // model's, so it ranks just below it for driving the agent loop.
        edit_format_reliability: 0.660,
        orchestration_strength: 0.34,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 32_768,
        is_local: true,
    },
    ModelKnowledge {
        provider: "ollama",
        model: "minicpm5-2b-q8:latest",
        display_name: "MiniCPM5 2B Q8 (local)",
        family: "ollama",
        // edit 0.45 / orch 0.28: a 2B model — the harness's MiniCPM5 local
        // tier is being measured precisely because its ceiling is unknown.
        edit_format_reliability: 0.450,
        orchestration_strength: 0.28,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 32_768,
        is_local: true,
    },
    // Fixed local endpoint: MiniCPM5-2B Q4_K_M over llama.cpp RPC, served
    // with a 16K window. This is an exact deployment identity, not a rule
    // inferring a producer from arbitrary OpenAI-compatible aliases.
    ModelKnowledge {
        provider: "local_code_split",
        model: "local-code-split",
        display_name: "MiniCPM5 2B Q4_K_M (Thunderbolt split)",
        family: "openbmb",
        // Conservative capability estimates; passing a fixture rename does
        // not qualify this model to review or orchestrate general coding.
        edit_format_reliability: 0.400,
        orchestration_strength: 0.28,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 16_384,
        is_local: true,
    },
    // Two-machine llama-server split (Librarian endpoint :8081). Q4_K_M 27B;
    // the server is launched with -c 4096, so the harness must treat that as
    // the real window, not the model's paper spec.
    ModelKnowledge {
        provider: "qwen38_split",
        model: "qwen3.8-27b",
        display_name: "Qwen3.8-27B (split)",
        family: "qwen",
        // edit 0.84 / orch 0.52: local-27B estimates between qwen3-coder (0.86)
        // and small qwen3 (0.76). No public aider/SWE-bench row for this GGUF.
        edit_format_reliability: 0.840,
        orchestration_strength: 0.52,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: false,
        context_window: 4_096,
        is_local: true,
    },
    // Local/split llama-server deployment for Qwen4-35B-A3B (35B MoE, 3.8B
    // active, NVMe engram, 128K context window). Calibrated from 22/22 (100%)
    // Attempt-1 coding-harness oracle passes on Colab L4 across Python, TS,
    // Rust, multi-file signature refactors, and Makefile repair (16/16 on
    // UD-IQ2_XXS @ 13.3 GiB VRAM, 6/6 paired on UD-Q3_K_XL @ 19.9 GiB VRAM,
    // 85.7-87.7% KV prompt-cache hit rate with `-np 2 --cache-reuse 256`).
    // Orchestration stays below cloud review/orchestrate floors so unattended
    // runs still pair local edits with an independent cross-family reviewer.
    ModelKnowledge {
        provider: "qwen4_split",
        model: "qwen4-35b-a3b",
        display_name: "Qwen4-35B-A3B (local/split)",
        family: "qwen",
        edit_format_reliability: 0.920,
        orchestration_strength: 0.64,
        input_usd_per_mtok: 0.0,
        output_usd_per_mtok: 0.0,
        cache_support: true,
        context_window: 131_072,
        is_local: true,
    },
];

/// Strip a trailing `-YYYYMMDD` 8-digit date suffix from a model id — e.g. the
/// dated Anthropic form `claude-haiku-4-5-20251001` → `claude-haiku-4-5`. Returns
/// `s` unchanged when there is no such suffix. Used only for the alias fallback in
/// [`lookup`], so a row keyed by the canonical dated id and a query using the
/// undated alias (the id the runtime actually surfaces via
/// `ANTHROPIC_DEFAULT_FAST_MODEL`) resolve to the same row.
fn strip_date_suffix(s: &str) -> &str {
    if let Some((base, tail)) = s.rsplit_once('-') {
        if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
            return base;
        }
    }
    s
}

/// The date the seed numbers were last read from the public leaderboards / price
/// lists (see the module note). The numeric scores are NOT refreshed by code —
/// a scored refresh is a reviewed, cited edit to [`KNOWN_MODELS`]. Exposed so
/// surfaces can show how old the snapshot is ([`kb_is_stale`]).
pub const KB_SNAPSHOT_DATE: &str = "2026-12-31";

/// After this many days the snapshot is considered stale: model releases and
/// price changes land roughly quarterly, so a recommendation built on a snapshot
/// more than 90 days old should carry a "refresh the knowledge base" note rather
/// than be presented as current. Advisory only — nothing stops working.
pub const KB_SNAPSHOT_STALE_AFTER_DAYS: i64 = 90;

/// The snapshot date as a `NaiveDate`. Panics only if the const above is not a
/// valid `YYYY-MM-DD` — guarded by a test.
pub fn kb_snapshot_date() -> chrono::NaiveDate {
    chrono::NaiveDate::parse_from_str(KB_SNAPSHOT_DATE, "%Y-%m-%d")
        .expect("KB_SNAPSHOT_DATE must be a valid YYYY-MM-DD date")
}

/// Whether the seed snapshot is older than [`KB_SNAPSHOT_STALE_AFTER_DAYS`] as of
/// `today`. Pure (the caller passes today's date) so the UI/CLI can show a
/// "knowledge base snapshot is N days old — scores are estimates" note and tests
/// don't depend on the wall clock.
pub fn kb_is_stale(today: chrono::NaiveDate) -> bool {
    (today - kb_snapshot_date()).num_days() > KB_SNAPSHOT_STALE_AFTER_DAYS
}

/// How a [`lookup_with_confidence`] hit was resolved — so a caller can say
/// honestly whether the row's numbers describe the exact model or the nearest
/// known member of its family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LookupConfidence {
    /// Exact `provider`/`model` id (or a case-only difference).
    Exact,
    /// Dated/undated alias of the same model (`claude-haiku-4-5` ↔
    /// `claude-haiku-4-5-20251001`) — the same weights, so the row is exact.
    Alias,
    /// Resolved by family prefix: the query carried an Ollama-style `:tag`
    /// (`qwen3-coder:30b`, `qwen3:latest`) and matched the row for the untagged
    /// base id. The row is an ESTIMATE for that variant — a 30B and a 480B pull
    /// share a family, not a score. Surfaces should label it as such.
    FamilyEstimate,
}

/// Strip an Ollama-style `:tag` (`qwen3-coder:30b` → `qwen3-coder`,
/// `qwen3:latest` → `qwen3`). Returns `s` unchanged when there is no tag.
fn strip_ollama_tag(s: &str) -> &str {
    s.split_once(':').map(|(base, _)| base).unwrap_or(s)
}

/// Strip a trailing `:latest` (case-insensitive) — Ollama's implicit tag.
/// Any other tag is left alone: `:7b` and `:30b` are different weights.
fn strip_latest_tag(s: &str) -> &str {
    match s.rsplit_once(':') {
        Some((base, tag)) if tag.eq_ignore_ascii_case("latest") && !base.is_empty() => base,
        _ => s,
    }
}

/// I1 (harness loop, 2026-09-10, from M10's forensics): alternate provider
/// spellings that carry no row of their OWN in [`KNOWN_MODELS`] but should
/// still resolve through an existing row's real pricing/scores rather than
/// miss the KB entirely — a real distinct provider id (billed differently,
/// with its own row) is deliberately NOT here, only a pure re-spelling.
///
/// `"zai-org"` is the org-qualified id some surfaces report for Z.AI's
/// hosted models (`canonical_models.json`'s registry only ever carries it
/// nested under a THIRD-party host's own id, e.g. `siliconflow/zai-org/...`
/// — never as a bare top-level provider) — aliased to `"zai"`, which
/// `KNOWN_MODELS` already prices directly. `"zai-coding-plan"` (the
/// subscription-plan auth mode) is deliberately EXCLUDED: it already has its
/// own real entry with its own ($0, subscription-included) pricing in the
/// canonical registry, so aliasing it to `"zai"`'s metered rate would
/// silently overbill a subscription-plan session — see
/// `zai_coding_plan_is_not_aliased_to_zais_metered_rate` for the pin.
const PROVIDER_ALIASES: &[(&str, &str)] = &[("zai-org", "zai")];

/// The canonical KB provider key for `provider`, following
/// [`PROVIDER_ALIASES`] (case-insensitive) when `provider` carries no row of
/// its own — `provider` unchanged when it isn't a known alias, so an already-
/// correct caller never has its provider string rewritten.
fn canonical_provider_alias(provider: &str) -> &str {
    PROVIDER_ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(provider))
        .map(|(_, canonical)| *canonical)
        .unwrap_or(provider)
}

/// Look up a `provider`/`model` in the knowledge base. Provider match is exact;
/// model match is exact first, then a case-insensitive fallback so a configured
/// id that differs only in case still resolves, then a dated/undated-alias
/// fallback ([`strip_date_suffix`]) so an id configured as `claude-haiku-4-5`
/// resolves to the row keyed by the canonical `claude-haiku-4-5-20251001` (and
/// vice-versa) instead of falling into `unknown_models`. `None` = not in the KB
/// (the caller reports it as "unknown — add it to be objectively recommended").
///
/// Finally a **family-prefix** fallback strips an Ollama-style `:tag` and matches
/// the untagged base id, so the models an Ollama install actually reports
/// (`qwen3-coder:30b`, `qwen3:latest`) resolve to the nearest known row instead
/// of being unrecommendable. That hit is an estimate — use
/// [`lookup_with_confidence`] to tell the cases apart.
pub fn lookup(provider: &str, model: &str) -> Option<&'static ModelKnowledge> {
    lookup_with_confidence(provider, model).map(|(m, _)| m)
}

/// [`lookup`] plus HOW the row was matched ([`LookupConfidence`]).
pub fn lookup_with_confidence(
    provider: &str,
    model: &str,
) -> Option<(&'static ModelKnowledge, LookupConfidence)> {
    // I1 (harness loop, 2026-09-10, from M10's forensics): a provider spelling
    // with no row of its own (`PROVIDER_ALIASES`) is resolved to its
    // canonical KB provider key BEFORE every lookup below, so a caller
    // configured under the alias gets the exact same result (row AND
    // confidence tier) as one configured under the canonical spelling —
    // never a separate, weaker "alias" confidence layered on top of an
    // otherwise-exact match.
    let provider = canonical_provider_alias(provider);
    let exact = KNOWN_MODELS
        .iter()
        .find(|m| m.provider == provider && m.model == model)
        .or_else(|| {
            KNOWN_MODELS.iter().find(|m| {
                m.provider.eq_ignore_ascii_case(provider) && m.model.eq_ignore_ascii_case(model)
            })
        });
    if let Some(m) = exact {
        return Some((m, LookupConfidence::Exact));
    }
    // Alias fallback: compare with any trailing date suffix removed on both
    // sides, provider-scoped so it can never collide across vendors.
    let q = strip_date_suffix(model);
    if let Some(m) = KNOWN_MODELS.iter().find(|m| {
        m.provider.eq_ignore_ascii_case(provider)
            && strip_date_suffix(m.model).eq_ignore_ascii_case(q)
    }) {
        return Some((m, LookupConfidence::Alias));
    }
    // `:latest` alias: Ollama treats an untagged id as `:latest`, so an
    // untagged `minicpm5-2b-q8` is the SAME pull as the row keyed
    // `minicpm5-2b-q8:latest`. Without this, a fallback configured untagged
    // would miss its row and the spend gate would refuse a $0 local call as an
    // unknown paid budget. One direction only (untagged query → `:latest`
    // row): a `:latest` query against an untagged FAMILY row such as `qwen3`
    // stays a family estimate below, because that row describes a family, not
    // one pull.
    if !model.contains(':') {
        if let Some(m) = KNOWN_MODELS.iter().find(|m| {
            m.provider.eq_ignore_ascii_case(provider)
                && m.model != strip_latest_tag(m.model)
                && strip_latest_tag(m.model).eq_ignore_ascii_case(model)
        }) {
            return Some((m, LookupConfidence::Alias));
        }
    }
    // Family-prefix fallback: an Ollama-style `:tag` stripped, matched on the
    // untagged base id. Provider-scoped; only fires when there WAS a tag, so an
    // unrelated untagged id still misses.
    // A cloud tag changes where inference runs and who bills for it. The
    // local family's zero-dollar estimate cannot price that deployment.
    if provider.eq_ignore_ascii_case("ollama")
        && crate::providers::ollama::is_cloud_model_name(model)
    {
        return None;
    }
    let base = strip_ollama_tag(model);
    if base != model && !base.is_empty() {
        if let Some(m) = KNOWN_MODELS.iter().find(|m| {
            m.provider.eq_ignore_ascii_case(provider) && m.model.eq_ignore_ascii_case(base)
        }) {
            return Some((m, LookupConfidence::FamilyEstimate));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blended_cost_is_input_plus_output_and_zero_for_local() {
        let opus = lookup("anthropic", "claude-opus-4-8").unwrap();
        assert!((opus.blended_cost_per_mtok() - 30.0).abs() < 1e-9); // 5 + 25
        let local = lookup("ollama", "qwen3").unwrap();
        assert!(local.blended_cost_per_mtok().abs() < 1e-9);
        assert!(local.is_local);
    }

    #[test]
    fn qwen38_split_is_a_local_free_row_with_the_split_context() {
        let row = lookup("qwen38_split", "qwen3.8-27b").expect("qwen3.8-27b must resolve");
        assert!(row.is_local);
        assert!(row.blended_cost_per_mtok().abs() < 1e-9);
        assert_eq!(row.context_window, 4_096);
        assert_eq!(row.display_name, "Qwen3.8-27B (split)");
    }

    /// Z.AI is selectable by the router: its rows resolve, carry the published
    /// list price, and sit between the cheap open-weight tier and the frontier.
    /// This asserts availability only — nothing here changes default routing.
    #[test]
    fn zai_glm_rows_resolve_with_published_prices() {
        let glm47 = lookup("zai", "glm-4.7").expect("glm-4.7 must be in the KB");
        assert_eq!(glm47.input_usd_per_mtok, 0.60);
        assert_eq!(glm47.output_usd_per_mtok, 2.20);
        assert!(glm47.cache_support, "Z.AI bills a cached-input rate");
        assert!(!glm47.is_local);

        let air = lookup("zai", "glm-4.5-air").expect("glm-4.5-air must be in the KB");
        let flagship = lookup("zai", "glm-5.2").expect("glm-5.2 must be in the KB");
        assert_eq!(flagship.context_window, 1_000_000);

        // Cost-conscious ordering holds within the provider: Air < 4.7 < 5.2.
        assert!(air.blended_cost_per_mtok() < glm47.blended_cost_per_mtok());
        assert!(glm47.blended_cost_per_mtok() < flagship.blended_cost_per_mtok());

        // And the cheapest Z.AI rung undercuts the frontier it would stand in for.
        let opus = lookup("anthropic", "claude-opus-4-8").unwrap();
        assert!(air.blended_cost_per_mtok() < opus.blended_cost_per_mtok());
    }

    /// I1 pin (harness loop, 2026-09-10, from M10's forensics): a caller
    /// configured with the org-qualified `"zai-org"` provider spelling — no
    /// row of its own in `KNOWN_MODELS`, and no bare top-level provider in
    /// `canonical_models.json` either — still resolves `glm-4.7` to the
    /// SAME real published price `"zai"` itself carries, at `Exact`
    /// confidence (not a weaker alias tier layered on top). Pre-fix:
    /// `lookup("zai-org", "glm-4.7")` returned `None`.
    #[test]
    fn zai_org_alias_resolves_to_zais_real_pricing() {
        let (row, confidence) =
            lookup_with_confidence("zai-org", "glm-4.7").expect("zai-org must alias to zai");
        assert_eq!(confidence, LookupConfidence::Exact);
        assert_eq!(row.provider, "zai");
        assert_eq!(row.input_usd_per_mtok, 0.60);
        assert_eq!(row.output_usd_per_mtok, 2.20);
        // Case-insensitivity composes with the alias, same as any other
        // provider spelling.
        assert!(lookup_with_confidence("ZAI-ORG", "glm-4.7").is_some());
    }

    /// I1 pin: `"zai-coding-plan"` (the subscription-plan auth mode) is
    /// deliberately NOT an alias of `"zai"` — it carries its own row with
    /// its own ($0, subscription-included) pricing in the canonical
    /// registry (`crates/goose/src/providers/canonical/data/
    /// canonical_models.json`, `"zai-coding-plan/glm-4.7"`), so silently
    /// rewriting it to `"zai"`'s metered rate would overbill a subscription
    /// session that owes nothing per call. This module carries no row for
    /// `"zai-coding-plan"` at all (only `providers::canonical` does), so
    /// this stays `None` here exactly as it did before this lane — proof
    /// the alias table was not applied where it must not be.
    #[test]
    fn zai_coding_plan_is_not_aliased_to_zais_metered_rate() {
        assert_eq!(lookup("zai-coding-plan", "glm-4.7"), None);
    }

    #[test]
    fn lookup_is_exact_then_case_insensitive_and_none_for_unknown() {
        assert!(lookup("anthropic", "claude-sonnet-5").is_some());
        // Case-insensitive fallback.
        assert!(lookup("ANTHROPIC", "Claude-Sonnet-5").is_some());
        // Unknown → None (reported, never silently priced).
        assert!(lookup("acme", "no-such-model").is_none());
    }

    #[test]
    fn every_deepseek_spelling_has_a_price_so_none_is_costed_at_worst_case() {
        // 2026-09-18: `deepseek-flash` had no row, so a three-word spoken reply
        // was costed at the provider's most expensive known rate — an
        // estimate of $11.11 that would have tripped the spend cap in a few
        // turns. All three spellings bill as the same model, so all three must
        // resolve, and to the same published rate.
        for spelling in ["deepseek-chat", "deepseek-v4-flash", "deepseek-flash"] {
            let row = lookup("custom_deepseek", spelling)
                .unwrap_or_else(|| panic!("{spelling} must resolve or it is costed at worst case"));
            assert_eq!(row.input_usd_per_mtok, 0.30, "{spelling} input rate");
            assert_eq!(row.output_usd_per_mtok, 1.20, "{spelling} output rate");
            assert!(!row.is_local, "{spelling} is a hosted API, not local");
        }
    }

    #[test]
    fn deepseek_and_gpt54_mini_resolve_with_published_prices() {
        let chat = lookup("custom_deepseek", "deepseek-chat").expect("deepseek-chat must resolve");
        let flash =
            lookup("custom_deepseek", "deepseek-v4-flash").expect("deepseek-v4-flash must resolve");
        assert_eq!(chat.family, "deepseek");
        assert_eq!(flash.family, "deepseek");
        assert!((chat.input_usd_per_mtok - 0.30).abs() < 1e-9);
        let mini = lookup("openai", "gpt-5.4-mini").expect("gpt-5.4-mini must resolve");
        assert_eq!(mini.family, "openai");
        assert!(mini.orchestration_strength >= 0.60);
    }

    #[test]
    fn no_vendor_monopolizes_the_leaderboards() {
        // Objectivity guard. The STATED property, now actually asserted (F4): the
        // edit-format leader and the orchestration leader are NOT the same family,
        // so no single vendor tops both leaderboards and the recommender has a
        // real, vendor-neutral choice to make. (If a future edit truly makes one
        // vendor best at everything, that's the data — but it should be a
        // deliberate, reviewed change, which this failing test surfaces.)
        let non_local: Vec<&ModelKnowledge> = KNOWN_MODELS.iter().filter(|m| !m.is_local).collect();
        let top_edit = non_local
            .iter()
            .max_by(|a, b| {
                a.edit_format_reliability
                    .total_cmp(&b.edit_format_reliability)
            })
            .unwrap();
        let top_orch = non_local
            .iter()
            .max_by(|a, b| {
                a.orchestration_strength
                    .total_cmp(&b.orchestration_strength)
            })
            .unwrap();
        assert_ne!(
            top_edit.family, top_orch.family,
            "one family ({}) tops BOTH edit-format ({}/{}) and orchestration ({}/{}) — the KB \
             must reflect the real cross-vendor spread the module doc claims",
            top_edit.family, top_edit.provider, top_edit.model, top_orch.provider, top_orch.model
        );
        // And each metric has a genuine non-Anthropic contender — proves the
        // recommender is not structurally forced to Anthropic on either axis.
        let non_anthropic_edit_ceiling = non_local
            .iter()
            .filter(|m| m.family != "anthropic")
            .map(|m| m.edit_format_reliability)
            .fold(0.0_f64, f64::max);
        let non_anthropic_orch_ceiling = non_local
            .iter()
            .filter(|m| m.family != "anthropic")
            .map(|m| m.orchestration_strength)
            .fold(0.0_f64, f64::max);
        assert!(
            non_anthropic_edit_ceiling >= 0.95,
            "a non-Anthropic model must be a genuine EDIT contender (got {non_anthropic_edit_ceiling})"
        );
        assert!(
            non_anthropic_orch_ceiling >= 0.80,
            "a non-Anthropic model must be a genuine ORCHESTRATE/REVIEW contender (got {non_anthropic_orch_ceiling})"
        );
    }

    /// F6: an alias-configured Haiku (`claude-haiku-4-5`, the id the runtime
    /// surfaces) resolves to the same row as the canonical dated id
    /// (`claude-haiku-4-5-20251001`, keyed to match the pricing/pack tables) — so
    /// it is objectively recommended, not dropped into `unknown_models`.
    #[test]
    fn haiku_resolves_by_dated_id_and_undated_alias() {
        let dated = lookup("anthropic", "claude-haiku-4-5-20251001")
            .expect("the canonical dated Haiku id must resolve");
        let alias = lookup("anthropic", "claude-haiku-4-5")
            .expect("the undated Haiku alias must resolve, not fall into unknown_models");
        assert_eq!(
            (dated.provider, dated.model),
            (alias.provider, alias.model),
            "both ids must resolve to the same Haiku row"
        );
        assert_eq!(alias.display_name, "Claude Haiku 4.5");
        // The alias fallback is provider-scoped and only strips an 8-digit date —
        // an unrelated id still misses.
        assert!(lookup("anthropic", "claude-haiku-4-5-notadate").is_none());
    }

    #[test]
    fn every_priced_row_has_positive_price_and_local_rows_are_free() {
        for m in KNOWN_MODELS {
            if m.is_local {
                assert!(
                    m.input_usd_per_mtok.abs() < 1e-12,
                    "{} local must be $0",
                    m.model
                );
                assert!(
                    m.output_usd_per_mtok.abs() < 1e-12,
                    "{} local must be $0",
                    m.model
                );
            } else {
                assert!(
                    m.input_usd_per_mtok > 0.0 && m.output_usd_per_mtok > 0.0,
                    "{} must be priced",
                    m.model
                );
            }
            assert!((0.0..=1.0).contains(&m.edit_format_reliability));
            assert!((0.0..=1.0).contains(&m.orchestration_strength));
        }
    }

    /// Installed Ollama models carry a `:tag` (`qwen3-coder:30b`, `qwen3:latest`);
    /// they resolve to the untagged family row — flagged as an ESTIMATE, not an
    /// exact score — instead of falling into `unknown_models`.
    #[test]
    fn ollama_tagged_ids_resolve_to_the_family_row_as_an_estimate() {
        let (row, conf) = lookup_with_confidence("ollama", "qwen3-coder:30b")
            .expect("a tagged Ollama id must resolve to its family row");
        assert_eq!(row.model, "qwen3-coder");
        assert_eq!(conf, LookupConfidence::FamilyEstimate);
        let (row, conf) = lookup_with_confidence("ollama", "qwen3:latest").unwrap();
        assert_eq!(row.model, "qwen3");
        assert_eq!(conf, LookupConfidence::FamilyEstimate);
        // Exact and alias hits are reported as such.
        assert_eq!(
            lookup_with_confidence("ollama", "qwen3-coder").unwrap().1,
            LookupConfidence::Exact
        );
        assert_eq!(
            lookup_with_confidence("anthropic", "claude-haiku-4-5")
                .unwrap()
                .1,
            LookupConfidence::Alias
        );
        // Provider-scoped and only for a tagged query: no cross-vendor or
        // untagged-unknown collision.
        assert!(lookup("openai", "qwen3-coder:30b").is_none());
        assert!(lookup("ollama", "llama3.1:8b").is_none());
        assert!(lookup("ollama", "qwen3-coderx").is_none());
    }

    #[test]
    fn kb_staleness_is_measured_from_the_snapshot_date() {
        let snap = kb_snapshot_date();
        assert_eq!(snap.to_string(), KB_SNAPSHOT_DATE);
        assert!(!kb_is_stale(snap));
        assert!(!kb_is_stale(
            snap + chrono::Duration::days(KB_SNAPSHOT_STALE_AFTER_DAYS)
        ));
        assert!(kb_is_stale(
            snap + chrono::Duration::days(KB_SNAPSHOT_STALE_AFTER_DAYS + 1)
        ));
    }

    /// 2026-09-18: the permanent-failure fallback now stands an installed
    /// Ollama model in for the (down) nightly split, and the spend gate only
    /// lets a pair through as free when a row says local + $0. Each model this
    /// machine's Ollama reports must therefore resolve EXACTLY, as local, free.
    #[test]
    fn installed_ollama_models_resolve_exactly_as_free_local_rows() {
        for id in [
            "qwen2.5:7b",
            "qwen25-16k:latest",
            "qwen2.5-coder:7b",
            "minicpm5-2b-q8:latest",
        ] {
            let (row, conf) = lookup_with_confidence("ollama", id)
                .unwrap_or_else(|| panic!("ollama/{id} must have a row"));
            assert_eq!(conf, LookupConfidence::Exact, "{id}");
            assert!(row.is_local, "{id}");
            assert_eq!(row.input_usd_per_mtok, 0.0, "{id}");
            assert_eq!(row.output_usd_per_mtok, 0.0, "{id}");
        }
        // Only the LOCAL provider: the metered hosted `ollama_cloud` gets no
        // free pass from these rows.
        assert!(lookup("ollama_cloud", "qwen2.5:7b").is_none());
    }

    /// Untagged is Ollama's `:latest`: same pull, same row — but `:latest`
    /// never stands in for a different size tag.
    #[test]
    fn latest_tag_is_an_alias_and_other_tags_are_not() {
        let (row, conf) = lookup_with_confidence("ollama", "minicpm5-2b-q8").unwrap();
        assert_eq!(row.model, "minicpm5-2b-q8:latest");
        assert_eq!(conf, LookupConfidence::Alias);
        assert!(
            lookup("ollama", "qwen2.5").is_none(),
            "qwen2.5 is not qwen2.5:7b"
        );
        assert!(lookup("ollama", "qwen2.5-coder:32b").is_none());
    }

    #[test]
    fn d7_haiku55_deepseek_reasoner_and_qwen4_split_resolve_in_kb() {
        let haiku = lookup("anthropic", "claude-haiku-5-5").expect("claude-haiku-5-5 must resolve");
        assert_eq!(haiku.family, "anthropic");
        assert!(!haiku.is_local);
        assert_eq!(haiku.input_usd_per_mtok, 0.50);
        assert_eq!(haiku.output_usd_per_mtok, 2.50);

        let dsr =
            lookup("custom_deepseek", "deepseek-reasoner").expect("deepseek-reasoner must resolve");
        assert_eq!(dsr.family, "deepseek");
        assert!(!dsr.is_local);
        assert_eq!(dsr.input_usd_per_mtok, 0.30);
        assert_eq!(dsr.output_usd_per_mtok, 1.20);
        assert!(dsr.orchestration_strength >= 0.80);

        let (qwen4, conf) = lookup_with_confidence("qwen4_split", "qwen4-35b-a3b")
            .expect("qwen4-35b-a3b must resolve");
        assert_eq!(conf, LookupConfidence::Exact);
        assert!(qwen4.is_local);
        assert_eq!(qwen4.input_usd_per_mtok, 0.0);
        assert_eq!(qwen4.context_window, 131_072);
    }
}
