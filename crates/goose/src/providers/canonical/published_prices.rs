//! Hand-maintained published prices for models the generated canonical table
//! misses or has gone stale on.
//!
//! [`super::registry`] is built by `build_canonical_models` from an upstream
//! scrape. That scrape lags: a model can be selectable, billable, and running
//! for weeks before a row exists for it. When no row exists, `cost_breakdown`
//! returns `None` and the per-call ledger writes **$0.00** with
//! `is_estimated = 1` (see `agents::reply_parts`). Nothing downstream reads that
//! flag, so the budget gate in [`crate::cost_router::budget`] sums real spend as
//! zero and **never fires**.
//!
//! Measured in the live cost ledger on 2026-08-24:
//!
//! ```text
//! provider         model              calls   sum(cost_usd)  is_estimated
//! custom_deepseek  deepseek-v4-flash    128        0.00           128
//! openai           gpt-5.6-terra         60        0.00            60
//! openai           gpt-5.6-sol           23        0.00            23
//! ```
//!
//! 211 billable calls that the spend cap could not see. The 2026-08-24 health
//! review reported this as "DeepSeek's deepseek-chat model has no published
//! price"; the ledger shows the model actually in use is `deepseek-v4-flash`
//! (`deepseek-chat` IS priced upstream, which is why the report's own
//! reproduction did not find the hole).
//!
//! Rows here are consulted ONLY when the generated table has no price, so a
//! regenerated registry always wins and this file cannot silently pin a stale
//! rate. The one exception is [`CORRECTIONS`], for a row the registry carries
//! WRONG.
//!
//! ## Staying current
//!
//! Nothing in this file refreshes itself. The registry does: the daemon
//! re-fetches models.dev weekly (see `goose-server`'s `pricing_refresh`), and a
//! row it brings in outranks [`PUBLISHED`]. This file is therefore the gap-filler
//! for models upstream has not listed yet. Every row cites the vendor page and
//! the day it was read; re-read the page before editing a number, and delete a
//! row once the registry prices that model.
//!
//! ## Peak vs off-peak
//!
//! DeepSeek bills half-rate outside 01:00-04:00 and 06:00-10:00 UTC Mon-Fri.
//! We record the **peak** rate. A spend gate that under-reads is the exact
//! defect being fixed here; over-estimating by at most 2x makes the ceiling
//! fire early, which is the safe direction.

use super::cost::CostBreakdown;
use super::model::Pricing;
use crate::config::declarative_providers::{DeclarativeProviderConfig, ProviderEngine};
use crate::providers::base::Usage;

/// DeepSeek Flash at the PEAK rate, <https://api-docs.deepseek.com/quick_start/pricing>,
/// read 2026-10-02 (`deepseek-flash`: $0.30 in, $1.20 out, $0.006 cache hit;
/// off-peak is half). DeepSeek does not charge a cache-write premium, so
/// `cache_write` is `None` — which `cost_of` reads as "billed at the input
/// rate", never as "free".
const DEEPSEEK_FLASH_PEAK: Pricing = Pricing {
    input: Some(0.30),
    output: Some(1.20),
    cache_read: Some(0.006),
    cache_write: None,
};

/// OpenAI GPT Image 2.6 (Flare and Sunburst share one rate card), USD per 1M
/// tokens; see the rows in [`PUBLISHED`] for the source. `output` is the IMAGE
/// output rate: text output is not billed separately for these models.
pub const GPT_IMAGE_26: Pricing = Pricing {
    input: Some(5.00),
    output: Some(30.00),
    cache_read: Some(1.25),
    cache_write: None,
};

/// One hand-kept model: price AND limits.
///
/// The limits matter as much as the price. Everything that reads a model's
/// shape from the canonical table (`ModelConfig::with_canonical_limits`, the
/// context-percent display, and above all the paid-call reservation, which
/// fails closed when `max_tokens` is unknown) goes through
/// `maybe_get_canonical_model`. A name upstream dropped from the registry used
/// to keep its PRICE through this file and lose its LIMITS, so every paid call
/// on it was refused ("maximum output tokens are required for a paid
/// reservation"). [`super::maybe_get_canonical_model`] therefore synthesizes a
/// full row from these when the registry has none.
pub struct Published {
    pub provider: &'static str,
    pub model: &'static str,
    /// The day the price (and limits) were read; becomes the synthesized row's
    /// `last_updated`.
    pub read_on: &'static str,
    pub pricing: Pricing,
    /// Context window, tokens.
    pub context: usize,
    /// Maximum output, tokens.
    pub output: usize,
    pub reasoning: bool,
}

/// Published rates, USD per 1M tokens.
///
/// DeepSeek (page above, read 2026-10-02, peak rates; re-verified unchanged
/// 2026-10-21 against https://api-docs.deepseek.com/quick_start/pricing): the page now names
/// `deepseek-flash` (V4.1 Flash) and `deepseek-v4-pro` ($1.32 / $3.96 / $0.044
/// cache hit). It says the legacy `deepseek-v4-flash` and
/// `deepseek-v4-flash-vision-exp` "have been retired" and are "billed at the
/// Flash price". The 2026-08-24 rows for them ($0.44/$1.32) were the old
/// V4-Flash peak rate and no longer match. Limits for the Flash and Pro names
/// are the registry's current `deepseek/deepseek-flash` row (context 1,000,000,
/// output 393,216; the vendor page states the same 1M / 384K), the same model
/// per the legacy-name note.
///
/// A model with a row here AND in [`CORRECTIONS`] is deliberate: the
/// correction repairs the registry's row while it exists, and this row keeps
/// the model priced and shaped if upstream drops the row (`deepseek-chat` and
/// `moonshot/kimi-k2.5` both vanished from models.dev between two scrapes).
pub const PUBLISHED: &[Published] = &[
    Published {
        provider: "deepseek",
        model: "deepseek-flash",
        read_on: "2026-10-02",
        pricing: DEEPSEEK_FLASH_PEAK,
        context: 1_000_000,
        output: 393_216,
        reasoning: true,
    },
    Published {
        provider: "deepseek",
        model: "deepseek-v4-flash",
        read_on: "2026-10-02",
        pricing: DEEPSEEK_FLASH_PEAK,
        context: 1_000_000,
        output: 393_216,
        reasoning: true,
    },
    Published {
        provider: "deepseek",
        model: "deepseek-v4-flash-vision-exp",
        read_on: "2026-10-02",
        pricing: DEEPSEEK_FLASH_PEAK,
        context: 1_000_000,
        output: 393_216,
        reasoning: true,
    },
    Published {
        provider: "deepseek",
        model: "deepseek-v4-pro",
        read_on: "2026-10-02",
        pricing: Pricing {
            input: Some(1.32),
            output: Some(3.96),
            cache_read: Some(0.044),
            cache_write: None,
        },
        context: 1_000_000,
        output: 393_216,
        reasoning: true,
    },
    // `deepseek-chat` and `deepseek-reasoner` are LEGACY ALIASES: the API serves
    // them as `deepseek-flash` / `deepseek-v4-pro` (provenance shows deepseek-chat
    // served as deepseek-flash). Absent from the vendor's price
    // page and from the registry as of 2026-10-02, yet still accepted by the API
    // (an eval run on `deepseek-chat` completed the same day). Priced at the
    // Flash peak rate — INFERRED from the vendor's legacy-name wording ("billed
    // at the Flash price" for `deepseek-v4-flash`), NOT vendor-stated for these
    // names. A spend gate should read high rather than low. Limits are the
    // registry rows upstream dropped (the 2026-08-24 scrape, `last_updated`
    // 2026-02-28): chat 131,072 / 8,192, reasoner 128,000 / 64,000.
    Published {
        provider: "deepseek",
        model: "deepseek-chat",
        read_on: "2026-10-02",
        pricing: DEEPSEEK_FLASH_PEAK,
        context: 131_072,
        output: 8_192,
        reasoning: false,
    },
    Published {
        provider: "deepseek",
        model: "deepseek-reasoner",
        read_on: "2026-10-02",
        pricing: DEEPSEEK_FLASH_PEAK,
        context: 128_000,
        output: 64_000,
        reasoning: true,
    },
    // Moonshot `kimi-k2.5`: $0.60 in, $3.00 out, $0.10 cache hit. THIRD-PARTY
    // ONLY: the model is absent from the vendor's price page
    // (<https://platform.kimi.ai/docs/pricing/chat>) since 2026-10-02, and from
    // the registry (upstream now files Kimi under `moonshotai`, which
    // `map_provider_name` maps `moonshot` onto). Limits (262,144 / 131,072) are
    // the dropped `moonshot/kimi-k2.5` registry row from the 2026-08-24 scrape.
    Published {
        provider: "moonshotai",
        model: "kimi-k2.5",
        read_on: "2026-10-02",
        pricing: Pricing {
            input: Some(0.60),
            output: Some(3.00),
            cache_read: Some(0.10),
            cache_write: None,
        },
        context: 262_144,
        output: 131_072,
        reasoning: true,
    },
    // MiniMax `MiniMax-M4` (launched 2026-12-03, flagship multimodal reasoning,
    // 1M context, thinking always on): $0.80 in, $3.10 out, $0.05 cache read.
    Published {
        provider: "minimax",
        model: "MiniMax-M4",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(0.80),
            output: Some(3.10),
            cache_read: Some(0.05),
            cache_write: None,
        },
        context: 1_000_000,
        output: 131_072,
        reasoning: true,
    },
    // MiniMax `MiniMax-M3.1-Flash`, https://platform.minimax.io/docs/guides/pricing-paygo
    // (verified 2026-10-21; 1M context confirmed 2026-12-07): $0.15 in, $0.60 out,
    // $0.015 cache read, no cache write listed.
    Published {
        provider: "minimax",
        model: "MiniMax-M3.1-Flash",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(0.15),
            output: Some(0.60),
            cache_read: Some(0.015),
            cache_write: None,
        },
        context: 1_000_000,
        output: 131_072,
        reasoning: true,
    },
    // Anthropic `claude-fable-5-2` (Dec 2026 flagship, 1M context).
    Published {
        provider: "anthropic",
        model: "claude-fable-5-2",
        read_on: "2026-12-17",
        pricing: Pricing {
            input: Some(8.0),
            output: Some(40.0),
            cache_read: Some(0.20),
            cache_write: Some(10.0),
        },
        context: 1_000_000,
        output: 128_000,
        reasoning: true,
    },
    // OpenAI GPT-6.2 / GPT-6.1 family (Dec 2026 list pricing).
    Published {
        provider: "openai",
        model: "gpt-6.2-astra",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(10.0),
            output: Some(50.0),
            cache_read: Some(1.0),
            cache_write: None,
        },
        context: 1_050_000,
        output: 128_000,
        reasoning: true,
    },
    Published {
        provider: "openai",
        model: "gpt-6.2-sol",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(2.0),
            output: Some(10.0),
            cache_read: Some(0.20),
            cache_write: None,
        },
        context: 1_000_000,
        output: 128_000,
        reasoning: true,
    },
    Published {
        provider: "openai",
        model: "gpt-6.1-terra",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(1.0),
            output: Some(5.0),
            cache_read: Some(0.10),
            cache_write: None,
        },
        context: 1_000_000,
        output: 128_000,
        reasoning: true,
    },
    // Google Gemini 4 & 3.8/3.5 lineup (Dec 2026 standard paid tier, <=200k).
    Published {
        provider: "google",
        model: "gemini-4-carbon",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(4.0),
            output: Some(20.0),
            cache_read: Some(0.20),
            cache_write: None,
        },
        context: 1_048_576,
        output: 65_536,
        reasoning: true,
    },
    Published {
        provider: "google",
        model: "gemini-4-argon",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(4.0),
            output: Some(20.0),
            cache_read: Some(0.20),
            cache_write: None,
        },
        context: 1_048_576,
        output: 65_536,
        reasoning: true,
    },
    Published {
        provider: "google",
        model: "gemini-4-neon",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(3.0),
            output: Some(15.0),
            cache_read: Some(0.20),
            cache_write: None,
        },
        context: 1_048_576,
        output: 65_536,
        reasoning: true,
    },
    Published {
        provider: "google",
        model: "gemini-4-hydrogen",
        read_on: "2026-12-07",
        pricing: Pricing {
            input: Some(1.50),
            output: Some(7.50),
            cache_read: Some(0.10),
            cache_write: None,
        },
        context: 1_048_576,
        output: 65_536,
        reasoning: true,
    },
    // Moonshot Kimi K3.1 Pro (Dec 2026, 1M context, flat pricing): $2/$10,
    // $0.20 cache read; highspeed tier $4/$20, $0.40 cache read.
    Published {
        provider: "moonshotai",
        model: "kimi-k3.1-pro",
        read_on: "2026-12-08",
        pricing: Pricing {
            input: Some(2.00),
            output: Some(10.00),
            cache_read: Some(0.20),
            cache_write: Some(2.00),
        },
        context: 1_048_576,
        output: 131_072,
        reasoning: true,
    },
    Published {
        provider: "moonshotai",
        model: "kimi-k3.1-pro-highspeed",
        read_on: "2026-12-08",
        pricing: Pricing {
            input: Some(4.00),
            output: Some(20.00),
            cache_read: Some(0.40),
            cache_write: Some(4.00),
        },
        context: 1_048_576,
        output: 131_072,
        reasoning: true,
    },
    // OpenAI GPT Image 2.6 (Flare and Sunburst), the image models the `media`
    // extension's `generate_image` calls. https://developers.openai.com/api/docs/pricing
    // (Images table) and the model pages, read 2026-11-17: text input $5.00,
    // cached text input $1.25, image output $30.00 per 1M tokens (image input
    // $8.00 is not representable here and is never sent: the tool takes a text
    // prompt only). The registry has no `openai/gpt-image-2.6-*` row. Billing
    // is token-reported (`usage.input_tokens` / `output_tokens`), so these
    // rates price the call through `cost_breakdown` like any other.
    //
    // The limits are PLACEHOLDERS, not vendor numbers: an image model has no
    // chat context window. `context` is the documented 32,000-character prompt
    // cap (at least one token per character is the safe direction) and
    // `output` covers the vendor calculator's largest image, 13,342 output
    // tokens (3840x2160 at `max` quality). They exist only so a synthesized row
    // passes `every_published_row_has_usable_limits`.
    Published {
        provider: "openai",
        model: "gpt-image-2.6-flare",
        read_on: "2026-11-17",
        pricing: GPT_IMAGE_26,
        context: 32_000,
        output: 16_384,
        reasoning: false,
    },
    Published {
        provider: "openai",
        model: "gpt-image-2.6-sunburst",
        read_on: "2026-11-17",
        pricing: GPT_IMAGE_26,
        context: 32_000,
        output: 16_384,
        reasoning: false,
    },
    // Google, read from https://ai.google.dev/gemini-api/docs/pricing on
    // 2026-10-02. The page lists "Gemini 3.1 Pro Preview" (<=200k tokens: $2 in,
    // $12 out, $0.20 caching; >200k: $4/$18/$0.40) and no model literally named
    // `gemini-3-pro`. The registry's former `google/gemini-3-pro-preview` row
    // carried the identical $2/$12/$0.20, so the bare name is priced the same
    // rather than left to the worst case. Short-context tier only. Limits are the
    // current `google/gemini-3.1-pro-preview` registry row (1,048,576 / 65,536).
    Published {
        provider: "google",
        model: "gemini-3-pro",
        read_on: "2026-10-02",
        pricing: Pricing {
            input: Some(2.0),
            output: Some(12.0),
            cache_read: Some(0.20),
            cache_write: None,
        },
        context: 1_048_576,
        output: 65_536,
        reasoning: true,
    },
];

/// Prices the generated registry has WRONG, not merely missing, as
/// `(provider, model, read_on, registry_said, correct)`.
///
/// [`PUBLISHED`] only backfills a row with no price, so it cannot repair one
/// that is present and wrong — and a wrong row is worse than a missing one,
/// because nothing flags it. Entries here therefore OVERRIDE the registry.
///
/// A correction is written against a specific registry value, `registry_said`,
/// and applies only while the registry row still equals it ([`correction_for_row`]).
/// The moment upstream changes the number the correction lapses, with a WARN
/// naming both values: the row has been touched by someone who may know better
/// than our reading, and a permanent override would pin the old number over a
/// newer truth. (A date test would not do: any later row date would also
/// lapse a correction whose row is STILL wrong, and the DeepSeek rows below are
/// re-stamped upstream without their prices becoming peak rates.)
/// `read_on` is provenance only: the day the vendor page was read.
///
/// `corrections_are_still_needed` fails when the bundled registry's row no
/// longer equals `registry_said`, so a regenerated table forces a re-read.
const CORRECTIONS: &[(&str, &str, &str, Pricing, Pricing)] = &[
    // https://api-docs.deepseek.com/quick_start/pricing, read 2026-10-02.
    // models.dev carries DeepSeek's OFF-PEAK rates ($0.15/$0.60/$0.003 for the
    // Flash names, `last_updated` 2026-09-10). This install records PEAK rates
    // (see the module doc: a spend gate that under-reads is the defect being
    // fixed), so the registry would halve every DeepSeek estimate.
    (
        "deepseek",
        "deepseek-flash",
        "2026-10-02",
        DEEPSEEK_FLASH_OFFPEAK_IN_REGISTRY,
        DEEPSEEK_FLASH_PEAK,
    ),
    (
        "deepseek",
        "deepseek-v4-flash",
        "2026-10-02",
        DEEPSEEK_FLASH_OFFPEAK_IN_REGISTRY,
        DEEPSEEK_FLASH_PEAK,
    ),
    (
        "deepseek",
        "deepseek-v4-flash-vision-exp",
        "2026-10-02",
        DEEPSEEK_FLASH_OFFPEAK_IN_REGISTRY,
        DEEPSEEK_FLASH_PEAK,
    ),
    // The registry's Pro row ($0.435/$0.87/$0.003625, `last_updated` 2026-08-22)
    // matches neither of DeepSeek's Pro rates (off-peak $0.66/$1.98/$0.022, peak
    // $1.32/$3.96/$0.044); it reads like a promotional rate. Peak recorded.
    (
        "deepseek",
        "deepseek-v4-pro",
        "2026-10-02",
        Pricing {
            input: Some(0.435),
            output: Some(0.87),
            cache_read: Some(0.003625),
            cache_write: None,
        },
        Pricing {
            input: Some(1.32),
            output: Some(3.96),
            cache_read: Some(0.044),
            cache_write: None,
        },
    ),
];

/// What the 2026-10-02 registry holds for the three DeepSeek Flash names.
const DEEPSEEK_FLASH_OFFPEAK_IN_REGISTRY: Pricing = Pricing {
    input: Some(0.15),
    output: Some(0.60),
    cache_read: Some(0.003),
    cache_write: None,
};

/// The vendor a configured provider id is billed as.
///
/// A custom provider that wraps a first-party engine (`custom_anthropic_haiku55`
/// declaring `engine: anthropic` against `https://api.anthropic.com`) is billed
/// by that vendor under its own published rates, so it prices as `anthropic` /
/// `openai`. The only signal is the endpoint: https on the vendor's exact host.
/// A catalog id is a model-catalog label, not a billing relationship, so it is
/// never enough. Anything else, an unknown wrapper, a different endpoint, a
/// missing or unreadable file, keeps its own id and stays unpriced, which the
/// reservation refuses (fail closed).
///
/// Only ids the registry loads as custom providers (`custom_*`) consult a file;
/// a built-in id such as `openrouter` never does, even if a stray
/// `custom_providers/openrouter.json` exists. Results are cached per resolved
/// file path and cleared by [`clear_pricing_identity_cache`], which every
/// custom-provider write, removal and refresh calls.
pub fn pricing_provider_identity(provider: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !provider.starts_with("custom_") || provider.contains(['/', '\\', '.', ':', '\0']) {
        return Cow::Borrowed(provider);
    }
    let path = crate::config::declarative_providers::custom_providers_dir()
        .join(format!("{provider}.json"));
    let cache = identity_cache();
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(&path).copied()) {
        return Cow::Borrowed(hit.unwrap_or(provider));
    }
    let config = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<DeclarativeProviderConfig>(&raw).ok());
    let identity = config.as_ref().and_then(first_party_identity);
    if let Ok(mut c) = cache.lock() {
        c.insert(path, identity);
    }
    Cow::Borrowed(identity.unwrap_or(provider))
}

type IdentityCache =
    std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Option<&'static str>>>;

fn identity_cache() -> &'static IdentityCache {
    static CACHE: std::sync::OnceLock<IdentityCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Forget every cached [`pricing_provider_identity`] result. Called whenever a
/// custom provider file is written or removed and on `refresh_custom_providers`.
pub fn clear_pricing_identity_cache() {
    if let Ok(mut c) = identity_cache().lock() {
        c.clear();
    }
}

/// Pure half of [`pricing_provider_identity`]: the first-party vendor this
/// declarative config is wired to, if any.
pub fn first_party_identity(config: &DeclarativeProviderConfig) -> Option<&'static str> {
    let (vendor, host) = match config.engine {
        ProviderEngine::Anthropic => ("anthropic", "api.anthropic.com"),
        ProviderEngine::OpenAI => ("openai", "api.openai.com"),
        ProviderEngine::Ollama => return None,
    };
    let host_matches = url::Url::parse(config.base_url.trim())
        .ok()
        .is_some_and(|u| u.scheme() == "https" && u.host_str() == Some(host));
    host_matches.then_some(vendor)
}

/// A Claude model name reduced to one comparable spelling: vendor prefix,
/// Vertex `@date`, `-latest` alias and `-YYYYMMDD` snapshot suffix removed,
/// dots written as dashes (`claude-haiku-5.5` -> `claude-haiku-5-5`).
fn normalized_claude_name(model: &str) -> String {
    let lower = model.to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    let bare = bare.split('@').next().unwrap_or(bare);
    // Bedrock ids carry a region/profile prefix before the vendor
    // (`us.anthropic.claude-...`, `global.anthropic.claude-...`): drop
    // everything up to and including the last `anthropic.`.
    let bare = match bare.rfind("anthropic.") {
        Some(i) => &bare[i + "anthropic.".len()..],
        None => bare,
    };
    // Bedrock version suffix (`-v1:0`).
    let bare = match bare.rsplit_once("-v") {
        Some((head, tail))
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit() || b == b':') =>
        {
            head
        }
        _ => bare,
    };
    let bare = bare.strip_suffix("-latest").unwrap_or(bare);
    let bare = match bare.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => bare,
    };
    bare.replace('.', "-")
}

/// Does this model NAME mean Haiku 5.5 under any spelling (alias, dated id,
/// vendor prefix)? Says nothing about who is billing it.
pub fn is_haiku_55_name(model: &str) -> bool {
    normalized_claude_name(model) == "claude-haiku-5-5"
}

/// Is this the direct Anthropic Haiku 5.5 (the first-party API, or a custom
/// provider on api.anthropic.com), under any of its spellings? Do not infer an
/// unrelated endpoint's price by name: OpenRouter, Vertex, Bedrock and
/// unknown proxies bill their own rates.
fn is_anthropic_haiku_55(provider: &str, model: &str) -> bool {
    pricing_provider_identity(provider) == "anthropic" && is_haiku_55_name(model)
}

/// True when the (provider, model) pair is Haiku 5.5 by name OR resolves to
/// the Haiku 5.5 catalog row. Such a pair must never be priced as a flat rate:
/// the bill depends on prompt-length tier and cache TTL.
pub fn resolves_to_haiku_55(provider: &str, model: &str) -> bool {
    is_haiku_55_name(model)
        || super::maybe_get_canonical_model(provider, model)
            .is_some_and(|row| row_is_haiku_55(&row.id))
}

/// Is this catalog row id (`anthropic/claude-haiku-5.5`,
/// `amazon-bedrock/us.anthropic.claude-haiku-5.5`, ...) Haiku 5.5?
fn row_is_haiku_55(id: &str) -> bool {
    is_haiku_55_name(id)
}

/// Premium over the first-party rates for a route that is not the first-party
/// API (regional Bedrock/Vertex endpoints bill about 10% more; resellers add
/// their own fees). Reservation and settlement for those routes use Haiku 5.5's
/// long-tier price times this, marked estimated.
const HAIKU_55_ROUTE_PREMIUM: f64 = 1.1;

/// The upper-bound price for any route that serves Haiku 5.5: the first-party
/// envelope for direct Anthropic ([`published_pricing_upper_bound`]), else
/// Haiku 5.5's own long-tier price with the 1-hour write rate times
/// [`HAIKU_55_ROUTE_PREMIUM`]. Without this a non-Anthropic Haiku route would
/// fall to the provider's worst-case rate (OpenRouter $30/$180) and refuse
/// ordinary turns under the default spend cap.
pub fn published_route_upper_bound(provider: &str, model: &str) -> Option<Pricing> {
    if let Some(direct) = published_pricing_upper_bound(provider, model) {
        return Some(direct);
    }
    // An undeclared custom wrapper or unknown proxy has no billing identity:
    // it fails closed (the caller falls to the provider worst case). A declared
    // first-party wrapper already matched the direct path above.
    if provider.starts_with("custom_") && pricing_provider_identity(provider) == provider {
        return None;
    }
    if !resolves_to_haiku_55(provider, model) {
        return None;
    }
    Some(Pricing {
        input: Some(HAIKU_55_LONG.input * HAIKU_55_ROUTE_PREMIUM),
        output: Some(HAIKU_55_LONG.output * HAIKU_55_ROUTE_PREMIUM),
        cache_read: Some(HAIKU_55_LONG.cache_read * HAIKU_55_ROUTE_PREMIUM),
        cache_write: Some(HAIKU_55_LONG.write_1h * HAIKU_55_ROUTE_PREMIUM),
    })
}

/// 1-hour cache-write rates for the first-party Anthropic models, USD per
/// million tokens, from the pricing page (read 2026-12-17). Names are in
/// [`normalized_claude_name`] form. A model missing here has no known 1-hour
/// rate and its 1-hour writes stay at the 5-minute rate in the flat price.
const ANTHROPIC_1H_WRITE_PER_MTOK: &[(&str, f64)] = &[
    ("claude-fable-5-2", 16.0),
    ("claude-fable-5-1", 20.0),
    ("claude-fable-5", 20.0),
    ("claude-opus-5-5", 8.0),
    ("claude-opus-5", 10.0),
    ("claude-opus-4-8", 10.0),
    ("claude-opus-4-7", 10.0),
    ("claude-opus-4-6", 10.0),
    ("claude-opus-4-5", 10.0),
    ("claude-sonnet-5-5", 4.0),
    ("claude-sonnet-5", 4.0),
    ("claude-sonnet-4-6", 6.0),
    ("claude-sonnet-4-5", 6.0),
    ("claude-haiku-4-5", 2.0),
];

/// The published 1-hour cache-write rate, direct Anthropic only.
pub fn anthropic_cache_write_1h_rate(provider: &str, model: &str) -> Option<f64> {
    if pricing_provider_identity(provider) != "anthropic" {
        return None;
    }
    let name = normalized_claude_name(model);
    ANTHROPIC_1H_WRITE_PER_MTOK
        .iter()
        .find(|(m, _)| *m == name)
        .map(|(_, rate)| *rate)
}

/// Prompts of MORE than this many tokens bill Haiku 5.5 at the long-prompt tier.
pub const HAIKU_55_LONG_PROMPT_TOKENS: i64 = 100_000;

/// One Haiku 5.5 prompt-length tier, USD per million tokens.
struct HaikuTier {
    input: f64,
    output: f64,
    cache_read: f64,
    write_5m: f64,
    write_1h: f64,
}

/// Prompts up to 100,000 tokens: $0.10 in / $0.50 out; reads 0.1x input,
/// 5-minute writes 1.25x, 1-hour writes 2x.
const HAIKU_55_SHORT: HaikuTier = HaikuTier {
    input: 0.10,
    output: 0.50,
    cache_read: 0.01,
    write_5m: 0.125,
    write_1h: 0.20,
};

/// Prompts over 100,000 tokens: $0.50 in / $2.50 out, same multipliers.
const HAIKU_55_LONG: HaikuTier = HaikuTier {
    input: 0.50,
    output: 2.50,
    cache_read: 0.05,
    write_5m: 0.625,
    write_1h: 1.0,
};

/// Conservative published envelope, not an exact billing rate. Never insert
/// this into `maybe_get_pricing`: callers must retain estimated provenance.
///
/// Used ONLY where the response usage is not known yet (the pre-call
/// reservation in `cost_router::reservation`) and as the fallback when a
/// response's usage is incomplete. Once complete usage exists, settle with
/// [`published_exact_settlement`] instead.
///
/// Anthropic Haiku 5.5, verified 2026-11-12:
/// <https://platform.claude.com/docs/en/models/haiku-5-5/overview>
/// <https://platform.claude.com/docs/en/about-claude/pricing>
/// Prompts over 100,000 tokens cost $0.50 input / $2.50 output per MTok;
/// 5-minute writes cost $0.625, 1-hour writes $1, reads $0.05. The shorter
/// prompt tier is cheaper in every category. Before the call, the prompt size
/// and cache TTL are unknown, so always use the upper tier and the 1-hour
/// write rate for this envelope. It is a CEILING: it can over-state spend,
/// never under-state it.
/// Match only the direct Anthropic provider and official API / internal
/// canonical spellings; do not infer an unrelated endpoint's price by name.
pub fn published_pricing_upper_bound(provider: &str, model: &str) -> Option<Pricing> {
    if !is_anthropic_haiku_55(provider, model) {
        return None;
    }
    Some(Pricing {
        input: Some(HAIKU_55_LONG.input),
        output: Some(HAIKU_55_LONG.output),
        cache_read: Some(HAIKU_55_LONG.cache_read),
        cache_write: Some(HAIKU_55_LONG.write_1h),
    })
}

/// Exact settlement of one Haiku 5.5 response from its reported usage, or
/// `None` when the usage cannot establish the bill (the caller then falls back
/// to [`published_pricing_upper_bound`] and marks the row estimated).
///
/// Tier rule: the tier follows the PROMPT size, which is
/// `input_tokens + cache_read + cache_write`. `Usage::input_tokens` already
/// holds that whole sum (see `providers::formats::anthropic::get_usage`), so
/// it is used directly: more than 100,000 prompt tokens bills the whole call
/// (input, output, reads and writes) at the long-prompt tier. The tier
/// boundary is "over 100,000"; exactly 100,000 is the short tier. This is the
/// reading of the pricing page, re-checked 2026-12-17
/// (<https://platform.claude.com/docs/en/about-claude/pricing>): "A request's
/// prompt length counts all of its input tokens, including cache reads and
/// cache writes", and a request over the threshold pays the higher prices even
/// when part of its prompt is a cache hit. The raw API reports those as three
/// separate counters; `get_usage` sums them into `Usage::input_tokens`.
///
/// Cache writes are priced per TTL from `cache_write_1h_input_tokens`; the
/// remainder of `cache_write_input_tokens` is the 5-minute share. Writes with
/// no TTL split are not exact, so they return `None`.
pub fn published_exact_settlement(
    provider: &str,
    model: &str,
    usage: &Usage,
) -> Option<CostBreakdown> {
    haiku_exact(provider, model, usage).map(|(breakdown, _)| breakdown)
}

/// Dollars saved by cache reads on an exactly-settled Haiku 5.5 response.
pub fn published_exact_cache_savings(provider: &str, model: &str, usage: &Usage) -> Option<f64> {
    haiku_exact(provider, model, usage).map(|(_, savings)| savings)
}

fn haiku_exact(provider: &str, model: &str, usage: &Usage) -> Option<(CostBreakdown, f64)> {
    if !is_anthropic_haiku_55(provider, model) {
        return None;
    }
    let prompt = i64::from(usage.input_tokens?);
    let output = i64::from(usage.output_tokens?);
    let read = i64::from(usage.cache_read_input_tokens?);
    let write = i64::from(usage.cache_write_input_tokens?);
    let write_1h = if write == 0 {
        0
    } else {
        i64::from(usage.cache_write_1h_input_tokens?)
    };
    // A zero-token prompt is a response whose usage never arrived (a stream
    // that reported only `message_delta`), not a free call: not exact.
    if prompt == 0
        || [prompt, output, read, write, write_1h]
            .iter()
            .any(|t| *t < 0)
        || write_1h > write
        || read + write > prompt
    {
        return None;
    }
    let write_5m = write - write_1h;
    let tier = if prompt > HAIKU_55_LONG_PROMPT_TOKENS {
        &HAIKU_55_LONG
    } else {
        &HAIKU_55_SHORT
    };
    let per_mtok = |tokens: i64, rate: f64| (tokens as f64 / 1_000_000.0) * rate;
    let input_cost = per_mtok(prompt - read - write, tier.input);
    let output_cost = per_mtok(output, tier.output);
    let cache_read_cost = per_mtok(read, tier.cache_read);
    let cache_write_cost = per_mtok(write_5m, tier.write_5m) + per_mtok(write_1h, tier.write_1h);
    let breakdown = CostBreakdown {
        input_cost,
        output_cost,
        cache_read_cost,
        cache_write_cost,
        total_cost: input_cost + output_cost + cache_read_cost + cache_write_cost,
    };
    Some((breakdown, per_mtok(read, tier.input - tier.cache_read)))
}

/// One response's cost and whether it is exact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settlement {
    pub breakdown: CostBreakdown,
    /// True when the 1-hour cache-write share had to be assumed (no TTL split
    /// in the usage, or no published 1-hour rate for the model).
    pub estimated: bool,
}

/// A 1-hour write rate for a first-party model missing from the table is the
/// 5-minute rate times this (2.0x input over 1.25x input).
const ONE_HOUR_OVER_FIVE_MINUTE: f64 = 1.6;

/// The 1-hour cache-write rate to bill/reserve for a direct-Anthropic model
/// whose 5-minute write rate is `write_5m`: the published table, else
/// 1.6x the 5-minute rate. `None` off the first-party API.
pub fn one_hour_write_rate_or_fallback(provider: &str, model: &str, write_5m: f64) -> Option<f64> {
    // Haiku 5.5 settles and reserves through its own tier/TTL path.
    if pricing_provider_identity(provider) != "anthropic" || is_haiku_55_name(model) {
        return None;
    }
    Some(
        anthropic_cache_write_1h_rate(provider, model)
            .unwrap_or(write_5m * ONE_HOUR_OVER_FIVE_MINUTE),
    )
}

/// The cost of one response, or `None` when the price or the usage cannot
/// establish it: the flat `pricing` folded by [`super::cost_breakdown`] with
/// 1-hour cache writes lifted to the published 1-hour rate, else the exact
/// Haiku 5.5 tier settlement. Every ledger path settles through this.
///
/// On the first-party API, writes whose TTL split is unknown are billed at the
/// 1-hour rate (the pessimistic reading) and the result is `estimated`; so is
/// a 1-hour share priced by the 1.6x fallback instead of the table.
pub fn exact_settlement(
    provider: &str,
    model: &str,
    usage: &Usage,
    pricing: Option<&Pricing>,
) -> Option<Settlement> {
    let flat = pricing.and_then(|p| {
        let mut breakdown = super::cost_breakdown(usage, p)?;
        let mut estimated = false;
        let write = i64::from(usage.cache_write_input_tokens.unwrap_or(0).max(0));
        if write > 0 {
            if let Some(w5) = p.cache_write {
                if let Some(rate_1h) = one_hour_write_rate_or_fallback(provider, model, w5) {
                    let (one_hour, split_known) = match usage.cache_write_1h_input_tokens {
                        Some(h) if (0..=write as i32).contains(&h) => (i64::from(h), true),
                        _ => (write, false),
                    };
                    if one_hour > 0 {
                        let extra = (one_hour as f64 / 1_000_000.0) * (rate_1h - w5).max(0.0);
                        breakdown.cache_write_cost += extra;
                        breakdown.total_cost += extra;
                        estimated = !split_known
                            || anthropic_cache_write_1h_rate(provider, model).is_none();
                    }
                }
            }
        }
        Some(Settlement {
            breakdown,
            estimated,
        })
    });
    flat.or_else(|| {
        published_exact_settlement(provider, model, usage).map(|breakdown| Settlement {
            breakdown,
            estimated: false,
        })
    })
}

/// Dollars saved by cache reads for this response: the flat price's, else the
/// exact Haiku 5.5 tier's.
pub fn cache_savings_usd(
    provider: &str,
    model: &str,
    usage: &Usage,
    pricing: Option<&Pricing>,
) -> f64 {
    match pricing {
        Some(p) => super::cache_savings_of(usage, p),
        None => published_exact_cache_savings(provider, model, usage).unwrap_or(0.0),
    }
}

/// The price the model pickers show, USD per million tokens. `long_context`
/// describes a prompt-length tier when the vendor publishes one. Display
/// only; ledger provenance continues to use `maybe_get_pricing`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayPrice {
    pub input: f64,
    pub output: f64,
    pub upper_bound: bool,
    /// Haiku 5.5 charges different base rates by prompt length. The base
    /// fields above are the short-prompt tier when this is present.
    pub long_context: Option<DisplayPriceTier>,
    pub context_threshold: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayPriceTier {
    pub input: f64,
    pub output: f64,
}

pub fn display_price(provider: &str, model: &str) -> Option<DisplayPrice> {
    if let Some(p) = published_pricing_upper_bound(provider, model) {
        return Some(DisplayPrice {
            input: 0.10,
            output: 0.50,
            upper_bound: false,
            long_context: Some(DisplayPriceTier {
                input: p.input?,
                output: p.output?,
            }),
            context_threshold: Some(100_000),
        });
    }
    let identity = pricing_provider_identity(provider);
    let endpoint_provider = super::map_provider_name(&identity);
    let normalized_model = super::strip_version_suffix(model);
    let registry = super::current_registry().ok()?;
    let endpoint_row = registry
        // Prefer the exact endpoint spelling. Provider aliases and normalized
        // model names are fallbacks: they can select a neighboring row with a
        // different rate when upstream has moved or duplicated a catalog id.
        .get(&identity, model)
        .or_else(|| registry.get(endpoint_provider, model))
        .or_else(|| registry.get(&identity, &normalized_model))
        .or_else(|| registry.get(endpoint_provider, &normalized_model));
    if let Some(row) = endpoint_row {
        // A row published for the serving endpoint wins even when the model
        // name suggests a different vendor (Groq-hosted Llama is the common
        // example). An endpoint row without usable rates stays unpriced.
        let (row_provider, row_model) = row.id.split_once('/')?;
        let mut p = row.cost;
        if let Some(corrected) = correction_for_row(row_provider, row_model, &p) {
            p = corrected;
        }
        if p.input.is_none() || p.output.is_none() {
            p = published_pricing(row_provider, row_model)
                .or_else(|| published_pricing(super::map_provider_name(row_provider), row_model))?;
        }
        return Some(DisplayPrice {
            input: p.input?,
            output: p.output?,
            upper_bound: false,
            long_context: None,
            context_threshold: None,
        });
    }
    if let Some(p) =
        published_pricing(&identity, model).or_else(|| published_pricing(endpoint_provider, model))
    {
        return Some(DisplayPrice {
            input: p.input?,
            output: p.output?,
            upper_bound: false,
            long_context: None,
            context_threshold: None,
        });
    }
    // The reservation fallback may infer billing from a model name (for
    // example `claude-*` means Anthropic). That is unsafe for a gateway or a
    // self-hosted endpoint which happens to expose the same id. The picker
    // shows a price only when the model family agrees with the endpoint's
    // resolved billing identity.
    let model_provider = model
        .split_once('/')
        .map(|(provider, _)| provider)
        .or_else(|| super::infer_provider_from_model(model))?;
    if super::map_provider_name(&identity) != super::map_provider_name(model_provider) {
        return None;
    }
    let p = super::maybe_get_pricing(&identity, model)?;
    Some(DisplayPrice {
        input: p.input?,
        output: p.output?,
        upper_bound: false,
        long_context: None,
        context_threshold: None,
    })
}

/// A correction for this canonical `provider`/`model`, if one is recorded.
pub fn corrected_pricing(provider: &str, model: &str) -> Option<Pricing> {
    CORRECTIONS
        .iter()
        .find(|(p, m, ..)| p.eq_ignore_ascii_case(provider) && m.eq_ignore_ascii_case(model))
        .map(|(_, _, _, _, pricing)| *pricing)
}

/// The correction to apply to a registry row carrying `row_cost`, as the
/// registry served it. `Some` only while the row still equals the value the
/// correction was written against; once upstream has changed it the correction
/// lapses (warned once per row and value pair) and the registry's number stands.
pub fn correction_for_row(provider: &str, model: &str, row_cost: &Pricing) -> Option<Pricing> {
    let (_, _, read_on, registry_said, pricing) = CORRECTIONS
        .iter()
        .find(|(p, m, ..)| p.eq_ignore_ascii_case(provider) && m.eq_ignore_ascii_case(model))?;
    if row_cost == registry_said {
        return Some(*pricing);
    }
    warn_correction_lapsed(provider, model, read_on, registry_said, row_cost, pricing);
    None
}

fn warn_correction_lapsed(
    provider: &str,
    model: &str,
    read_on: &str,
    registry_said: &Pricing,
    now: &Pricing,
    correction: &Pricing,
) {
    static SEEN: once_cell::sync::Lazy<std::sync::Mutex<std::collections::HashSet<String>>> =
        once_cell::sync::Lazy::new(Default::default);
    let key = format!("{provider}/{model}/{now:?}");
    let first = SEEN.lock().map(|mut s| s.insert(key)).unwrap_or(false);
    if first {
        tracing::warn!(
            "pricing correction for {provider}/{model} (vendor page read {read_on}) has lapsed: \
             the registry row changed from {registry_said:?} to {now:?}, so its number is used \
             instead of the recorded {correction:?}. Re-read the vendor page."
        );
    }
}

/// The published row for this canonical `provider`/`model`, if one is recorded.
pub fn published_model(provider: &str, model: &str) -> Option<&'static Published> {
    let provider = provider.to_ascii_lowercase();
    let provider = super::map_provider_name(&provider);
    PUBLISHED
        .iter()
        .find(|p| p.provider.eq_ignore_ascii_case(provider) && p.model.eq_ignore_ascii_case(model))
}

/// A published price for this canonical `provider`/`model`, if one is recorded.
pub fn published_pricing(provider: &str, model: &str) -> Option<Pricing> {
    published_model(provider, model).map(|p| p.pricing)
}

/// Cache writes for first-party OpenAI GPT-5.6+ models are billed at 1.25x
/// their uncached input rate. The generated table currently includes these
/// rates, but explicitly deriving them here keeps the public pricing path
/// correct if a refreshed row omits the field. Exact provider matching keeps
/// OpenAI-compatible services on their own published pricing.
///
/// Source: <https://developers.openai.com/api/docs/guides/prompt-caching>,
/// checked 2026-10-15.
pub fn openai_cache_write_rate(provider: &str, model: &str, input_rate: f64) -> Option<f64> {
    if !provider.eq_ignore_ascii_case("openai") {
        return None;
    }
    let model = model.trim().to_ascii_lowercase();
    let version = model.strip_prefix("gpt-")?.split('-').next()?;
    let (major, minor) = match version.split_once('.') {
        Some((major, minor)) => (major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?),
        None => (version.parse::<u32>().ok()?, 0),
    };
    if major < 5 || (major == 5 && minor < 6) {
        return None;
    }
    Some(input_rate * 1.25)
}

/// Safety multiplier a RESERVATION puts on the input rate when a provider's
/// [`Pricing`] carries no `cache_write` rate. **A reservation upper bound,
/// never a billed rate.**
///
/// `cache_write: None` means "no write premium; writes are billed at the input
/// rate" (see the module docs of `cost.rs` and `Pricing`), which is exactly
/// right for settlement and is why this value is NEVER stored in a [`Pricing`]:
/// filling the field would make settlement bill premiums DeepSeek and Z.ai do not
/// charge and over-bill Anthropic. The reservation bound
/// (`cost_router::reservation`) reads it only for a pair whose `cache_write` is
/// `None`; a pair whose row carries a write rate (Anthropic, MiniMax, OpenAI
/// GPT-5.6+ via [`openai_cache_write_rate`], any registry row with the field) is
/// bounded by that real rate and never consults this function.
///
/// Source: `PROVIDER_CACHE_PRICING_2026-10-15.md` (one row per line below):
///
/// - DeepSeek (`custom_deepseek`, `deepseek`, any id containing `deepseek`):
///   1.0. DeepSeek charges no separate cache write; the vendor page lists only a
///   cache-hit rate ([`DEEPSEEK_FLASH_PEAK`]).
/// - OpenAI (exact `openai`): 1.0. Pre-GPT-5.6 rows have no write charge
///   ("Automatic caching"); GPT-5.6+ rows carry `cache_write` and are not
///   consulted.
/// - Moonshot (`moonshot`, `moonshotai`): `0.96 / 0.95`. The audit's kimi-k2.6
///   row publishes a $0.96 cache write on a $0.95 input; the published ratio is
///   used rather than a round number.
/// - Z.ai (`zai*`): 1.25. The audit's glm-5.3-flash row says "Not specified"
///   (and "Not separately charged in available documentation"); the 25% premium
///   is the conservative, MiniMax/Anthropic/OpenAI-shaped assumption.
/// - Anything else: 1.25, the same conservative assumption. An unknown vendor
///   must not be reserved BELOW the premium the common vendors charge.
///
/// Never below 1.0: this can only raise a reservation, never lower it.
pub fn cache_write_reservation_factor(provider: &str) -> f64 {
    let provider = provider.trim().to_ascii_lowercase();
    if provider.contains("deepseek") || provider == "openai" {
        NO_CACHE_WRITE_PREMIUM_FACTOR
    } else if provider.starts_with("moonshot") {
        MOONSHOT_CACHE_WRITE_FACTOR
    } else if provider.starts_with("zai") {
        ZAI_CACHE_WRITE_FACTOR
    } else {
        UNKNOWN_CACHE_WRITE_FACTOR
    }
}

/// DeepSeek and pre-GPT-5.6 OpenAI: writes cost the input rate.
const NO_CACHE_WRITE_PREMIUM_FACTOR: f64 = 1.0;
/// kimi-k2.6 published cache write ($0.96) over its input ($0.95).
const MOONSHOT_CACHE_WRITE_FACTOR: f64 = 0.96 / 0.95;
/// glm-5.3-flash: "Not specified"; the conservative 25% assumption.
const ZAI_CACHE_WRITE_FACTOR: f64 = 1.25;
/// A vendor this table does not know: the same conservative 25%.
const UNKNOWN_CACHE_WRITE_FACTOR: f64 = 1.25;

/// Every model id this file prices, as `provider/model`. Used by the
/// unpriced-model regression test.
pub fn published_ids() -> Vec<String> {
    PUBLISHED
        .iter()
        .map(|p| format!("{}/{}", p.provider, p.model))
        .collect()
}

/// A vendor's time-of-day price schedule: the listed rates are the PEAK rates,
/// and every moment outside the peak windows is billed at `offpeak_factor` of
/// them.
///
/// DeepSeek, <https://api-docs.deepseek.com/quick_start/pricing>, read
/// 2026-10-13: "Off-peak rates are half of the peak rates. Peak hours are
/// 01:00 - 04:00 and 06:00 - 10:00 UTC, Monday through Friday, excluding
/// Chinese public holidays." (flash: $0.15 / $0.60 / $0.003 off-peak vs
/// $0.30 / $1.20 / $0.006 peak; v4-pro: $0.66 / $1.98 / $0.022 vs
/// $1.32 / $3.96 / $0.044.) The holiday exclusion is NOT modelled: a holiday
/// weekday is billed off-peak by the vendor but priced as peak here, which
/// over-estimates (the safe direction).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeakSchedule {
    /// Peak windows as `[start_hour, end_hour)` UTC, applied Monday-Friday.
    pub peak_windows_utc: &'static [(u32, u32)],
    /// Multiplier on the listed (peak) rates outside the peak windows.
    pub offpeak_factor: f64,
}

const DEEPSEEK_SCHEDULE: PeakSchedule = PeakSchedule {
    peak_windows_utc: &[(1, 4), (6, 10)],
    offpeak_factor: 0.5,
};

/// The schedule for a canonical provider id, if the vendor has one.
pub fn peak_schedule(provider: &str) -> Option<PeakSchedule> {
    if provider.eq_ignore_ascii_case("deepseek") {
        Some(DEEPSEEK_SCHEDULE)
    } else {
        None
    }
}

/// Multiplier to apply to a peak-priced cost for a request made at `at`:
/// `1.0` at peak or when the provider has no schedule, the schedule's
/// `offpeak_factor` otherwise.
pub fn offpeak_factor_for(schedule: &PeakSchedule, at: chrono::DateTime<chrono::Utc>) -> f64 {
    use chrono::{Datelike, Timelike, Weekday};
    let weekday = !matches!(at.weekday(), Weekday::Sat | Weekday::Sun);
    let hour = at.hour();
    let in_peak = weekday
        && schedule
            .peak_windows_utc
            .iter()
            .any(|(start, end)| hour >= *start && hour < *end);
    if in_peak {
        1.0
    } else {
        schedule.offpeak_factor
    }
}

/// Test support: run `f` with `PERMAGENT_PATH_ROOT` pointing at a temp root
/// holding `custom_providers/<name>.json`.
#[cfg(test)]
pub(crate) fn with_custom_provider_file<R>(name: &str, json: &str, f: impl FnOnce() -> R) -> R {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("custom_providers");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.json")), json).unwrap();
    let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap()))]);
    clear_pricing_identity_cache();
    let out = f();
    clear_pricing_identity_cache();
    out
}

/// The shape of the live `custom_anthropic_haiku55` provider file.
#[cfg(test)]
pub(crate) fn wrapper_json(engine: &str, base_url: &str, catalog: Option<&str>) -> String {
    serde_json::json!({
        "name": "custom_wrapper", "engine": engine, "display_name": "Wrapper",
        "api_key_env": "ANTHROPIC_API_KEY", "base_url": base_url,
        "models": [{"name": "claude-haiku-5-5", "context_limit": 128000}],
        "catalog_provider_id": catalog, "skip_canonical_filtering": true
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_wrapper_of_a_first_party_engine_prices_as_that_vendor() {
        let live = wrapper_json("anthropic", "https://api.anthropic.com", Some("anthropic"));
        with_custom_provider_file("custom_wrapper", &live, || {
            assert_eq!(pricing_provider_identity("custom_wrapper"), "anthropic");
            for model in ["claude-haiku-5-5", "claude-haiku-5.5"] {
                assert_eq!(
                    published_pricing_upper_bound("custom_wrapper", model),
                    published_pricing_upper_bound("anthropic", model),
                    "{model}"
                );
                assert!(published_pricing_upper_bound("custom_wrapper", model).is_some());
                // Exactly like `anthropic`: the envelope never becomes an exact price.
                assert!(super::super::maybe_get_pricing("custom_wrapper", model).is_none());
                let shown = display_price("custom_wrapper", model).unwrap();
                assert_eq!((shown.input, shown.output), (0.10, 0.50));
                assert_eq!(
                    shown.long_context,
                    Some(DisplayPriceTier {
                        input: 0.50,
                        output: 2.50
                    })
                );
                assert_eq!(shown.context_threshold, Some(100_000));
            }
        });
        // The vendor's exact https host is enough, with or without a catalog id.
        for json in [
            wrapper_json("anthropic", "https://api.anthropic.com/v1", None),
            wrapper_json("anthropic", "https://api.anthropic.com", Some("other")),
        ] {
            with_custom_provider_file("custom_wrapper", &json, || {
                assert_eq!(
                    pricing_provider_identity("custom_wrapper"),
                    "anthropic",
                    "{json}"
                );
            });
        }
    }

    /// Gap (a): a catalog id is a label, not a billing relationship. A gateway
    /// that claims `catalog_provider_id: anthropic` at its own host prices as
    /// itself (unpriced, fail closed).
    #[test]
    fn catalog_id_alone_never_prices_as_the_vendor() {
        for json in [
            wrapper_json("anthropic", "https://gateway.example", Some("anthropic")),
            wrapper_json("anthropic", "https://gateway.example", Some("Anthropic")),
            wrapper_json("openai", "https://gateway.example", Some("openai")),
        ] {
            with_custom_provider_file("custom_wrapper", &json, || {
                assert_eq!(
                    pricing_provider_identity("custom_wrapper"),
                    "custom_wrapper",
                    "{json}"
                );
                assert!(
                    published_pricing_upper_bound("custom_wrapper", "claude-haiku-5-5").is_none()
                );
            });
        }
    }

    /// Gap (b): built-in ids never consult a custom-provider file, even when a
    /// stray one exists, and drive-relative names are refused.
    #[test]
    fn only_custom_ids_consult_a_provider_file() {
        let live = wrapper_json("anthropic", "https://api.anthropic.com", Some("anthropic"));
        for name in [
            "openrouter",
            "groq",
            "ollama",
            "bedrock",
            "C:x",
            "custom_C:x",
        ] {
            with_custom_provider_file(name, &live, || {
                assert_eq!(pricing_provider_identity(name), name, "{name}");
                assert!(
                    published_pricing_upper_bound(name, "claude-haiku-5-5").is_none(),
                    "{name}"
                );
            });
        }
        // The same file under a custom_ id is honoured.
        with_custom_provider_file("custom_ok", &live, || {
            assert_eq!(pricing_provider_identity("custom_ok"), "anthropic");
        });
    }

    /// The identity is cached per file and cleared on refresh.
    #[test]
    fn identity_is_cached_until_the_cache_is_cleared() {
        let live = wrapper_json("anthropic", "https://api.anthropic.com", None);
        let other = wrapper_json("anthropic", "https://gateway.example", None);
        with_custom_provider_file("custom_wrapper", &live, || {
            assert_eq!(pricing_provider_identity("custom_wrapper"), "anthropic");
            let path = crate::config::declarative_providers::custom_providers_dir()
                .join("custom_wrapper.json");
            std::fs::write(&path, &other).unwrap();
            // Still the cached answer: no re-read.
            assert_eq!(pricing_provider_identity("custom_wrapper"), "anthropic");
            clear_pricing_identity_cache();
            assert_eq!(
                pricing_provider_identity("custom_wrapper"),
                "custom_wrapper"
            );
            // Negative results are cached too.
            std::fs::write(&path, &live).unwrap();
            assert_eq!(
                pricing_provider_identity("custom_wrapper"),
                "custom_wrapper"
            );
            clear_pricing_identity_cache();
            assert_eq!(pricing_provider_identity("custom_wrapper"), "anthropic");
        });
    }

    /// An unknown or unproven wrapper keeps its own id: unpriced, so the
    /// reservation refuses it (fail closed).
    #[test]
    fn unproven_custom_wrappers_keep_their_own_identity() {
        for json in [
            // Different endpoint, no catalog id.
            wrapper_json("anthropic", "https://proxy.example.com", None),
            wrapper_json("anthropic", "https://proxy.example.com", Some("anthropic")),
            // A lookalike host must not match.
            wrapper_json("anthropic", "https://api.anthropic.com.evil.test", None),
            // Plain http is not the first-party endpoint.
            wrapper_json("anthropic", "http://api.anthropic.com", None),
            // Engine must agree with the vendor.
            wrapper_json("openai", "https://api.anthropic.com", Some("anthropic")),
            wrapper_json("ollama", "https://api.anthropic.com", Some("anthropic")),
            wrapper_json("anthropic", "https://api.anthropic.com@evil.test", None),
            "{not json".to_string(),
        ] {
            with_custom_provider_file("custom_wrapper", &json, || {
                assert_eq!(
                    pricing_provider_identity("custom_wrapper"),
                    "custom_wrapper",
                    "{json}"
                );
                assert!(
                    published_pricing_upper_bound("custom_wrapper", "claude-haiku-5-5").is_none()
                );
            });
        }
        // No file at all, and path-shaped names, never resolve.
        assert_eq!(
            pricing_provider_identity("never_declared"),
            "never_declared"
        );
        assert_eq!(
            pricing_provider_identity("../custom_wrapper"),
            "../custom_wrapper"
        );
        assert_eq!(pricing_provider_identity("custom_a:b"), "custom_a:b");
        assert_eq!(pricing_provider_identity(""), "");
    }

    fn at(y: i32, m: u32, d: u32, h: u32) -> chrono::DateTime<chrono::Utc> {
        use chrono::TimeZone;
        chrono::Utc.with_ymd_and_hms(y, m, d, h, 30, 0).unwrap()
    }

    /// 2026-10-12 is a Monday; 2026-10-17 a Saturday.
    #[test]
    fn deepseek_schedule_halves_outside_the_peak_windows() {
        let s = peak_schedule("deepseek").expect("deepseek has a schedule");
        assert!(peak_schedule("anthropic").is_none());
        // peak: Mon 02:30 and 08:30 UTC
        assert_eq!(offpeak_factor_for(&s, at(2026, 10, 12, 2)), 1.0);
        assert_eq!(offpeak_factor_for(&s, at(2026, 10, 12, 8)), 1.0);
        // off-peak: Mon 00:30, 04:30, 05:30, 10:30, 20:30 UTC
        for h in [0, 4, 5, 10, 20] {
            assert_eq!(offpeak_factor_for(&s, at(2026, 10, 12, h)), 0.5, "hour {h}");
        }
        // weekend: off-peak even inside the hours
        assert_eq!(offpeak_factor_for(&s, at(2026, 10, 17, 2)), 0.5);
    }

    fn registry() -> &'static super::super::CanonicalModelRegistry {
        super::super::CanonicalModelRegistry::bundled().unwrap()
    }

    #[test]
    fn haiku_upper_bound_covers_prompt_threshold_and_both_cache_ttls() {
        let upper = published_pricing_upper_bound("anthropic", "claude-haiku-5-5").unwrap();
        for prompt_tokens in [100_000, 100_001] {
            let (input, output, read, short_write, long_write) = if prompt_tokens <= 100_000 {
                (0.10, 0.50, 0.01, 0.125, 0.20)
            } else {
                (0.50, 2.50, 0.05, 0.625, 1.0)
            };
            for write in [short_write, long_write] {
                assert!(upper.input.unwrap() >= input);
                assert!(upper.output.unwrap() >= output);
                assert!(upper.cache_read.unwrap() >= read);
                assert!(upper.cache_write.unwrap() >= write);
            }
        }
        assert_eq!(upper.cache_write, Some(1.0));
        assert!(published_pricing("anthropic", "claude-haiku-5.5").is_none());
    }

    /// The picker must never say "no price yet" for a model the app can run:
    /// every Anthropic model in the bundled catalog resolves to a display
    /// price, Haiku 5.5 through its published envelope.
    #[test]
    fn every_anthropic_catalog_model_has_a_display_price() {
        let mut missing = Vec::new();
        for m in registry().get_all_models_for_provider("anthropic") {
            let id = m.id.strip_prefix("anthropic/").unwrap_or(&m.id).to_string();
            if display_price("anthropic", &id).is_none() {
                missing.push(id);
            }
        }
        assert!(missing.is_empty(), "unpriced catalog models: {missing:?}");
        for model in ["claude-haiku-5-5", "claude-haiku-5.5"] {
            let p = display_price("anthropic", model).unwrap();
            assert_eq!((p.input, p.output, p.upper_bound), (0.10, 0.50, false));
            assert_eq!(
                p.long_context,
                Some(DisplayPriceTier {
                    input: 0.50,
                    output: 2.50
                })
            );
            assert_eq!(p.context_threshold, Some(100_000));
        }
        let wrapped = display_price("custom_anthropic_haiku55", "claude-haiku-5-5");
        let _ = wrapped; // identity resolution needs the provider file; covered above
    }

    #[test]
    fn display_prices_never_borrow_a_model_vendors_price_for_another_endpoint() {
        assert!(display_price("openrouter", "claude-haiku-5-5").is_none());
        assert!(display_price("openrouter", "deepseek-v4-flash").is_none());
        let gateway = wrapper_json("openai", "https://gateway.example/v1", Some("anthropic"));
        with_custom_provider_file("custom_local_gateway", &gateway, || {
            assert!(display_price("custom_local_gateway", "gpt-5.6-terra").is_none());
            assert!(display_price("custom_local_gateway", "claude-haiku-4-5").is_none());
            assert!(display_price("custom_local_gateway", "openai/gpt-4o").is_none());
        });
        assert!(display_price("anthropic", "claude-haiku-4-5").is_some());
        assert!(display_price("deepseek", "deepseek-chat").is_some());
        assert!(display_price("deepseek", "deepseek-v4-flash").is_some());
        let gateway_model = "deepseek/deepseek-v4-flash";
        let gateway_price = display_price("openrouter", gateway_model)
            .expect("the gateway's own canonical catalog row is priced");
        let gateway_row = registry().get("openrouter", gateway_model).unwrap();
        assert_eq!(
            (gateway_price.input, gateway_price.output),
            (
                gateway_row.cost.input.unwrap(),
                gateway_row.cost.output.unwrap()
            )
        );
        let groq = display_price("groq", "llama-3.3-70b-versatile")
            .expect("Groq's own catalog row carries the endpoint price");
        assert_eq!((groq.input, groq.output), (0.59, 0.79));
    }

    #[test]
    fn every_selectable_priced_canonical_row_uses_its_endpoint_rate() {
        let mut checked = 0;
        let current = super::super::current_registry().expect("canonical registry loads");
        for row in current.all_models() {
            if !row.tool_call
                || !row.modalities.input.contains(&super::super::Modality::Text)
                || row.cost.input.is_none()
                || row.cost.output.is_none()
            {
                continue;
            }
            let Some((provider, model)) = row.id.split_once('/') else {
                continue;
            };
            if provider.starts_with("custom_") {
                continue;
            }
            let shown = display_price(provider, model)
                .unwrap_or_else(|| panic!("missing endpoint display rate for {provider}/{model}"));
            let expected = correction_for_row(provider, model, &row.cost).unwrap_or(row.cost);
            assert_eq!(
                (shown.input, shown.output),
                (expected.input.unwrap(), expected.output.unwrap()),
                "display rate for {provider}/{model}"
            );
            checked += 1;
        }
        assert!(
            checked > 100,
            "test should cover multiple vendors, got {checked}"
        );
    }

    #[test]
    fn haiku_upper_bound_requires_exact_provider_and_supported_identity() {
        for model in ["claude-haiku-5-5", "claude-haiku-5.5"] {
            assert!(published_pricing_upper_bound("anthropic", model).is_some());
            for provider in ["openai", "custom_anthropic", "bedrock", ""] {
                assert!(published_pricing_upper_bound(provider, model).is_none());
            }
        }
        for model in ["claude-haiku-4-5", "claude-haiku-5-5-unknown", "unknown"] {
            assert!(published_pricing_upper_bound("anthropic", model).is_none());
        }
    }

    /// Every correction is written against a specific registry value. When a
    /// regenerated registry carries a different number the correction has
    /// lapsed (see [`correction_for_row`]) and must be re-read from the vendor
    /// page, updated or deleted; this is what forces that. It also fails if the
    /// registry ever agrees with the corrected value, which would make the
    /// correction dead weight.
    #[test]
    fn corrections_are_still_needed() {
        for (provider, model, _read_on, registry_said, corrected) in CORRECTIONS {
            let row = registry().get(provider, model).unwrap_or_else(|| {
                panic!("{provider}/{model} left the registry — drop the correction")
            });
            assert_eq!(
                &row.cost, registry_said,
                "the registry's {provider}/{model} row changed — re-read the vendor page, then \
                 update `registry_said` or delete the correction"
            );
            assert_ne!(
                (row.cost.input, row.cost.output),
                (corrected.input, corrected.output),
                "the registry now agrees with the correction for {provider}/{model} — delete it",
            );
        }
    }

    /// The published Anthropic rates this install bills against, as read from
    /// platform.claude.com on 2026-10-02, through the entry point the ledger
    /// uses. Spelled out so a change is a deliberate edit with a source, never
    /// a silent drift in a regenerated registry.
    #[test]
    fn anthropic_rates_match_the_published_table() {
        for (model, input, output, cache_read, cache_write) in [
            ("claude-fable-5", 10.0, 50.0, 1.0, 12.50),
            ("claude-fable-5.1", 10.0, 50.0, 0.25, 12.50),
            ("claude-opus-5", 5.0, 25.0, 0.50, 6.25),
            ("claude-opus-5.5", 4.0, 20.0, 0.20, 5.0),
            ("claude-sonnet-5", 2.0, 10.0, 0.20, 2.50),
            ("claude-sonnet-5.5", 2.0, 10.0, 0.10, 2.50),
            ("claude-fable-5-2", 8.0, 40.0, 0.20, 10.0),
            ("claude-haiku-4.5", 1.0, 5.0, 0.10, 1.25),
        ] {
            let p = super::super::maybe_get_pricing("anthropic", model)
                .unwrap_or_else(|| panic!("{model} must carry a price"));
            assert_eq!(
                (p.input, p.output, p.cache_read, p.cache_write),
                (
                    Some(input),
                    Some(output),
                    Some(cache_read),
                    Some(cache_write)
                ),
                "{model}",
            );
        }
    }

    /// Fable and Sonnet price through the public entry point instead of falling
    /// to the worst case (o1-pro's $150/$600), which is where an unpriced
    /// Anthropic model used to land.
    #[test]
    fn fable_and_sonnet_price_through_the_public_entry_point() {
        let fable = super::super::maybe_get_pricing("anthropic", "claude-fable-5")
            .expect("fable 5 must price, not fall to the worst case");
        assert_eq!((fable.input, fable.output), (Some(10.0), Some(50.0)));
        let sonnet = super::super::maybe_get_pricing("anthropic", "claude-sonnet-5")
            .expect("sonnet 5 must price");
        assert_eq!((sonnet.input, sonnet.output), (Some(2.0), Some(10.0)));
    }

    /// The row the ledger proved was missing on 2026-08-24.
    #[test]
    fn deepseek_v4_flash_is_priced() {
        let pricing =
            published_pricing("deepseek", "deepseek-v4-flash").expect("deepseek-v4-flash priced");
        assert_eq!(pricing.input, Some(0.30));
        assert_eq!(pricing.output, Some(1.20));
        assert_eq!(pricing.cache_read, Some(0.006));
    }

    /// Lookup is case-insensitive on both halves: provider ids arrive from
    /// config in whatever case the user typed.
    #[test]
    fn lookup_is_case_insensitive() {
        assert!(published_pricing("DeepSeek", "DeepSeek-V4-Flash").is_some());
    }

    #[test]
    fn openai_gpt_56_and_later_cache_writes_cost_125_percent_of_input() {
        for model in ["gpt-5.6", "gpt-5.6-sol", "gpt-6-luna", "gpt-6.1-sol"] {
            assert_eq!(openai_cache_write_rate("openai", model, 4.0), Some(5.0));
        }
        assert_eq!(openai_cache_write_rate("openai", "gpt-5.5", 4.0), None);
        assert_eq!(
            openai_cache_write_rate("openrouter", "gpt-6-sol", 4.0),
            None
        );
        assert_eq!(
            openai_cache_write_rate("openai-compatible", "gpt-6-sol", 4.0),
            None
        );
    }

    /// The factor table, row by row. Each row is cited on
    /// [`cache_write_reservation_factor`].
    #[test]
    fn cache_write_reservation_factor_follows_the_cited_table() {
        for provider in ["custom_deepseek", "deepseek", "DeepSeek", "openai"] {
            assert_eq!(cache_write_reservation_factor(provider), 1.0, "{provider}");
        }
        for provider in ["moonshot", "moonshotai"] {
            assert_eq!(
                cache_write_reservation_factor(provider),
                0.96 / 0.95,
                "{provider}"
            );
        }
        for provider in ["zai", "zai-org", "some-new-vendor", "openai-compatible"] {
            assert_eq!(cache_write_reservation_factor(provider), 1.25, "{provider}");
        }
    }

    /// The factor can only raise a reservation. A value under 1.0 would let a
    /// reservation sit below the plain input rate it already prices.
    #[test]
    fn cache_write_reservation_factor_never_lowers_a_reservation() {
        for provider in [
            "custom_deepseek",
            "openai",
            "moonshot",
            "zai",
            "anthropic",
            "never-heard-of-it",
            "",
        ] {
            assert!(
                cache_write_reservation_factor(provider) >= 1.0,
                "{provider}"
            );
        }
    }

    /// The factor is a reservation-only number: pricing a DeepSeek model for
    /// settlement still reports no cache-write rate, which `cost_of` reads as
    /// "billed at the input rate".
    #[test]
    fn reservation_factor_is_not_written_into_published_pricing() {
        for model in ["deepseek-chat", "deepseek-flash", "deepseek-v4-pro"] {
            let p = super::super::maybe_get_pricing("custom_deepseek", model)
                .unwrap_or_else(|| panic!("{model} must price"));
            assert_eq!(p.cache_write, None, "{model}");
        }
    }

    #[test]
    fn unknown_models_have_no_published_price() {
        assert!(published_pricing("deepseek", "deepseek-v9-imaginary").is_none());
        assert!(published_pricing("anthropic", "deepseek-v4-flash").is_none());
    }

    /// A published row must carry usable limits: without them a paid call on a
    /// name upstream dropped cannot be reserved.
    #[test]
    fn every_published_row_has_usable_limits() {
        for p in PUBLISHED {
            assert!(p.context > 0 && p.output > 0, "{}/{}", p.provider, p.model);
            assert!(
                p.output <= p.context,
                "{}/{}: output exceeds context",
                p.provider,
                p.model
            );
        }
    }

    /// 2026-11-06, QA flow-tests Area 1 (F5), ported to the app line's design
    /// (batch 2 priced the Haiku pair exactly at $0.10/$0.50; the app line
    /// deliberately uses the upper-bound envelope instead). The QA run's
    /// configured pairs must each resolve a price source AND bounded limits.
    #[test]
    fn canonical_model_info_pairs_from_the_qa_run_are_priced() {
        let live = wrapper_json("anthropic", "https://api.anthropic.com", Some("anthropic"));
        with_custom_provider_file("custom_anthropic_haiku55", &live, || {
            // Haiku: the envelope, for the direct provider and the wrapper alike.
            for provider in ["anthropic", "custom_anthropic_haiku55"] {
                let upper = published_pricing_upper_bound(provider, "claude-haiku-5-5")
                    .unwrap_or_else(|| panic!("{provider} must price at the envelope"));
                assert_eq!(
                    (upper.input, upper.output),
                    (Some(0.50), Some(2.50)),
                    "{provider}"
                );
                let row = super::super::maybe_get_canonical_model(provider, "claude-haiku-5-5")
                    .unwrap_or_else(|| panic!("{provider} must resolve limits"));
                assert!(
                    row.limit.context > 0 && row.limit.output.is_some(),
                    "{provider}"
                );
            }
        });
        for (provider, model, input, output) in [
            ("custom_deepseek", "deepseek-v4-flash", 0.30, 1.20),
            ("custom_deepseek", "deepseek-v4-pro", 1.32, 3.96),
        ] {
            let p = super::super::maybe_get_pricing(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} must price"));
            assert_eq!(
                (p.input, p.output),
                (Some(input), Some(output)),
                "{provider}/{model}"
            );
            let row = super::super::maybe_get_canonical_model(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} must resolve limits"));
            assert!(
                row.limit.context > 0 && row.limit.output.is_some(),
                "{provider}/{model}"
            );
        }
        // Never an unbounded synthesized row for an unpriced model.
        assert!(
            super::super::maybe_get_canonical_model("deepseek", "deepseek-v9-imaginary").is_none()
        );
    }

    /// Batch 2's `every_published_limit_has_a_price_and_fits_its_window`, on
    /// the app line's single `PUBLISHED` table.
    #[test]
    fn every_published_row_has_a_price_and_fits_its_window() {
        for row in PUBLISHED {
            assert!(
                published_pricing(row.provider, row.model).is_some(),
                "{}/{} has limits but no price",
                row.provider,
                row.model
            );
            assert!(
                row.output > 0 && row.output <= row.context,
                "{}/{}",
                row.provider,
                row.model
            );
        }
    }

    /// Every recorded rate must be positive. A zero here would reintroduce the
    /// exact bug — an unpriced model that LOOKS priced.
    #[test]
    fn every_published_rate_is_positive() {
        for Published {
            provider,
            model,
            pricing,
            ..
        } in PUBLISHED
        {
            let input = pricing.input.unwrap_or(0.0);
            let output = pricing.output.unwrap_or(0.0);
            assert!(input > 0.0, "{provider}/{model} has no input rate");
            assert!(output > 0.0, "{provider}/{model} has no output rate");
            assert!(
                output >= input,
                "{provider}/{model}: output should not be cheaper than input"
            );
            if let Some(cr) = pricing.cache_read {
                assert!(
                    cr > 0.0 && cr < input,
                    "{provider}/{model}: a cache read must be positive and cheaper than fresh input"
                );
            }
        }
    }

    /// Published rows are a gap-filler: a model the bundled registry can already
    /// price must not also carry one here, or the row is dead weight that
    /// quietly goes stale. Fails when a regenerated registry catches up, which
    /// is the prompt to delete the row. The exception is a model that ALSO has
    /// a correction: there the published row is the fallback for the day
    /// upstream drops the row the correction repairs.
    #[test]
    fn published_rows_only_exist_for_models_the_registry_cannot_price() {
        for Published {
            provider, model, ..
        } in PUBLISHED
        {
            let registry_prices_it = registry()
                .get(provider, model)
                .is_some_and(|row| row.cost.input.is_some() && row.cost.output.is_some());
            let corrected = corrected_pricing(provider, model).is_some();
            assert!(
                !registry_prices_it || corrected,
                "the registry now prices {provider}/{model} — delete its PUBLISHED row"
            );
        }
    }

    fn row(cost: Pricing, last_updated: Option<&str>) -> super::super::CanonicalModel {
        super::super::CanonicalModel {
            id: "p/m".to_string(),
            name: "m".to_string(),
            family: None,
            attachment: None,
            reasoning: None,
            tool_call: true,
            temperature: None,
            knowledge: None,
            release_date: None,
            last_updated: last_updated.map(str::to_string),
            modalities: Default::default(),
            open_weights: None,
            cost,
            limit: Default::default(),
        }
    }

    const NO_PRICE: Pricing = Pricing {
        input: None,
        output: None,
        cache_read: None,
        cache_write: None,
    };

    fn flat(input: f64, output: f64) -> Pricing {
        Pricing {
            input: Some(input),
            output: Some(output),
            cache_read: None,
            cache_write: None,
        }
    }

    /// A published row fills a hole and nothing else: a row that already has a
    /// price keeps it, even when this file holds a different number for the
    /// same model.
    #[test]
    fn published_rows_backfill_only_a_missing_price() {
        use super::super::apply_published_prices;

        // gemini-3-pro has a published row and no correction.
        let unpriced =
            apply_published_prices("google", "gemini-3-pro", row(NO_PRICE, Some("2026-08-01")));
        assert_eq!(
            unpriced.cost,
            published_pricing("google", "gemini-3-pro").unwrap()
        );

        let priced = apply_published_prices(
            "google",
            "gemini-3-pro",
            row(flat(9.0, 9.0), Some("2026-08-01")),
        );
        assert_eq!(priced.cost, flat(9.0, 9.0), "the registry's own price wins");
    }

    /// A correction beats the registry while the row still says what it said
    /// when the correction was written, and lapses the moment upstream changes
    /// the number, whatever the row's date.
    #[test]
    fn corrections_beat_the_registry_until_the_row_changes() {
        use super::super::apply_published_prices;

        let (provider, model, _, said, correct) = CORRECTIONS[0];
        let unchanged = apply_published_prices(provider, model, row(said, Some("2026-10-15")));
        assert_eq!(
            unchanged.cost, correct,
            "a newer DATE alone must not lapse it"
        );

        let changed =
            apply_published_prices(provider, model, row(flat(0.2, 0.8), Some("2026-10-15")));
        assert_eq!(
            changed.cost,
            flat(0.2, 0.8),
            "upstream changed the number: trust it"
        );

        // The backfill must not disturb the comparison: an unpriced row is not
        // "the value the correction was written against".
        let unpriced = apply_published_prices(provider, model, row(NO_PRICE, None));
        assert_eq!(unpriced.cost, published_pricing(provider, model).unwrap());
    }

    /// The DeepSeek names bill at the Flash PEAK rate, not the registry's
    /// off-peak one, through the entry point the ledger uses. `deepseek-chat`
    /// and `-reasoner` have no registry row at all and come from PUBLISHED.
    #[test]
    fn deepseek_names_price_at_the_flash_peak_rate() {
        for model in [
            "deepseek-chat",
            "deepseek-reasoner",
            "deepseek-flash",
            "deepseek-v4-flash",
        ] {
            let p = super::super::maybe_get_pricing("custom_deepseek", model)
                .unwrap_or_else(|| panic!("{model} must price"));
            assert_eq!(
                (p.input, p.output, p.cache_read),
                (Some(0.30), Some(1.20), Some(0.006)),
                "{model}"
            );
        }
        let pro = super::super::maybe_get_pricing("custom_deepseek", "deepseek-v4-pro").unwrap();
        assert_eq!((pro.input, pro.output), (Some(1.32), Some(3.96)));
    }

    /// Kimi left the registry's `moonshot/` namespace (upstream says
    /// `moonshotai/`); the configured `moonshot` provider must still price.
    #[test]
    fn kimi_prices_under_the_configured_moonshot_provider() {
        let p = super::super::maybe_get_pricing("moonshot", "kimi-k2.5").unwrap();
        assert_eq!(
            (p.input, p.output, p.cache_read),
            (Some(0.60), Some(3.00), Some(0.10))
        );
        let displayed = display_price("moonshot", "kimi-k2.5")
            .expect("the picker should use Kimi's exact endpoint row");
        assert_eq!((displayed.input, displayed.output), (0.60, 3.00));
        // Both Pro variants must resolve even when the registry lacks the model.
        for model in ["kimi-k3.1-pro", "kimi-k3.1-pro-highspeed"] {
            let row = published_model("Moonshot", model).unwrap();
            assert_eq!(row.provider, "moonshotai");
            let canonical = super::super::maybe_get_canonical_model("moonshot", model).unwrap();
            assert_eq!(canonical.id, format!("moonshotai/{model}"));
            let displayed = display_price("moonshot", model).unwrap();
            assert_eq!(Some(displayed.input), row.pricing.input);
            assert_eq!(Some(displayed.output), row.pricing.output);
        }
        // A model upstream still lists resolves through the same mapping.
        assert!(super::super::maybe_get_pricing("moonshot", "kimi-k2.6").is_some());
    }

    /// The models this install runs, under the spelling the runtime reports
    /// (`claude-sonnet-5-5`, not `claude-sonnet-5.5`).
    #[test]
    fn newer_models_price_under_the_spelling_the_runtime_reports() {
        for (provider, model, input, output) in [
            ("anthropic", "claude-sonnet-5-5", 2.0, 10.0),
            ("anthropic", "claude-opus-5-5", 4.0, 20.0),
            ("anthropic", "claude-fable-5-1", 10.0, 50.0),
            ("openai", "gpt-5.6-terra", 2.0, 12.0),
            ("openai", "gpt-5.6-sol", 4.0, 20.0),
            ("openai", "gpt-5.6-luna", 0.20, 1.20),
        ] {
            let p = super::super::maybe_get_pricing(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} must price"));
            assert_eq!((p.input, p.output), (Some(input), Some(output)), "{model}");
        }
    }

    #[test]
    fn public_openai_pricing_keeps_the_gpt_56_cache_write_premium() {
        for (model, input) in [
            ("gpt-5.6", 4.0),
            ("gpt-5.6-sol", 4.0),
            ("gpt-5.6-terra", 2.0),
            ("gpt-6.1-sol", 2.0),
        ] {
            let pricing = super::super::maybe_get_pricing("openai", model)
                .unwrap_or_else(|| panic!("openai/{model} must price"));
            assert_eq!(pricing.input, Some(input), "{model}");
            assert_eq!(pricing.cache_write, Some(input * 1.25), "{model}");
        }
    }

    /// The 2026-10-21 roster, each id through the entry point the ledger uses
    /// (`maybe_get_pricing`), as `(provider, model, input, output, cache_read)`.
    /// Sources: platform.claude.com pricing (haiku-5-5, <=100K tier),
    /// platform.minimax.io pricing-paygo, docs.z.ai pricing,
    /// developers.openai.com pricing, api-docs.deepseek.com pricing (PEAK).
    #[test]
    fn roster_20261021_models_resolve_with_the_published_rates() {
        for (provider, model, input, output, cache_read) in [
            ("minimax", "MiniMax-M3.1-Flash", 0.15, 0.60, 0.015),
            ("minimax", "MiniMax-M3", 0.30, 1.20, 0.06),
            ("zai", "glm-5.3-flashx", 0.37, 1.25, 0.075),
            ("custom_deepseek", "deepseek-flash", 0.30, 1.20, 0.006),
            ("custom_deepseek", "deepseek-v4-pro", 1.32, 3.96, 0.044),
            ("openai", "gpt-6.1-sol", 2.00, 10.00, 0.10),
        ] {
            let p = super::super::maybe_get_pricing(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} must price"));
            assert_eq!(
                (p.input, p.output, p.cache_read),
                (Some(input), Some(output), Some(cache_read)),
                "{provider}/{model}"
            );
        }
        for model in ["claude-haiku-5-5", "claude-haiku-5.5"] {
            assert!(super::super::maybe_get_pricing("anthropic", model).is_none());
            assert!(published_pricing_upper_bound("anthropic", model).is_some());
        }
        // Both new rows carry limits, so a paid call on them can be reserved.
        for (provider, model) in [
            ("anthropic", "claude-haiku-5-5"),
            ("minimax", "MiniMax-M3.1-Flash"),
        ] {
            let m = super::super::maybe_get_canonical_model(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} must resolve"));
            assert!(m.limit.context > 0 && m.limit.output.is_some(), "{model}");
        }
    }

    /// The image models `generate_image` calls price through the same entry
    /// point the ledger uses, at the vendor's token rates, with no cache-write
    /// premium (the GPT-5.6 rule must not match `gpt-image-*`).
    #[test]
    fn gpt_image_26_prices_through_the_public_entry_point() {
        for model in ["gpt-image-2.6-flare", "gpt-image-2.6-sunburst"] {
            let p = super::super::maybe_get_pricing("openai", model)
                .unwrap_or_else(|| panic!("openai/{model} must price"));
            assert_eq!(
                (p.input, p.output, p.cache_read, p.cache_write),
                (Some(5.0), Some(30.0), Some(1.25), None),
                "{model}"
            );
        }
        assert!(openai_cache_write_rate("openai", "gpt-image-2.6-flare", 5.0).is_none());
    }

    /// A name upstream has no row for still yields a whole canonical model, so
    /// the limits-dependent paths (ModelConfig, the paid reservation) work.
    #[test]
    fn names_without_a_registry_row_synthesize_a_full_canonical_model() {
        for (provider, model, context, output) in [
            ("custom_deepseek", "deepseek-chat", 131_072, 8_192),
            ("custom_deepseek", "deepseek-reasoner", 128_000, 64_000),
            ("moonshot", "kimi-k2.5", 262_144, 131_072),
        ] {
            let m = super::super::maybe_get_canonical_model(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} must resolve"));
            assert_eq!(m.limit.context, context, "{model}");
            assert_eq!(m.limit.output, Some(output), "{model}");
            assert!(m.cost.input.is_some() && m.cost.output.is_some(), "{model}");
            assert_eq!(m.last_updated.as_deref(), Some("2026-10-02"), "{model}");
            assert!(m.id.ends_with(model), "{}", m.id);
        }
        // The registry still wins when it has the row.
        let flash =
            super::super::maybe_get_canonical_model("custom_deepseek", "deepseek-flash").unwrap();
        assert_eq!(flash.limit.output, Some(393_216));
    }
    fn haiku_usage(
        prompt: i32,
        output: i32,
        read: i32,
        write: i32,
        write_1h: Option<i32>,
    ) -> Usage {
        Usage::new(Some(prompt), Some(output), None)
            .with_cache_tokens(Some(read), Some(write))
            .with_cache_write_1h(write_1h)
    }

    fn settle(usage: &Usage) -> Option<CostBreakdown> {
        published_exact_settlement("anthropic", "claude-haiku-5-5", usage)
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} vs {b}");
    }

    /// The tier follows the prompt: more than 100,000 tokens is the long tier,
    /// exactly 100,000 is not. The whole call moves tier, output included.
    #[test]
    fn haiku_settles_the_prompt_tier_at_100k_exactly() {
        let short = settle(&haiku_usage(99_999, 1_000, 0, 0, None)).unwrap();
        close(short.input_cost, 99_999.0 / 1e6 * 0.10);
        close(short.output_cost, 1_000.0 / 1e6 * 0.50);
        let edge = settle(&haiku_usage(100_000, 1_000, 0, 0, None)).unwrap();
        close(edge.input_cost, 100_000.0 / 1e6 * 0.10);
        let long = settle(&haiku_usage(100_001, 1_000, 0, 0, None)).unwrap();
        close(long.input_cost, 100_001.0 / 1e6 * 0.50);
        close(long.output_cost, 1_000.0 / 1e6 * 2.50);
        close(long.total_cost, long.input_cost + long.output_cost);
    }

    /// Cache reads and writes count toward the prompt that picks the tier.
    #[test]
    fn haiku_tier_counts_cache_tokens_as_prompt() {
        // 40K fresh + 30K read + 30K written = 100,000: still short.
        let short = settle(&haiku_usage(100_000, 0, 30_000, 30_000, Some(0))).unwrap();
        close(short.input_cost, 40_000.0 / 1e6 * 0.10);
        close(short.cache_read_cost, 30_000.0 / 1e6 * 0.01);
        close(short.cache_write_cost, 30_000.0 / 1e6 * 0.125);
        // One more fresh token tips the whole call into the long tier.
        let long = settle(&haiku_usage(100_001, 0, 30_000, 30_000, Some(0))).unwrap();
        close(long.input_cost, 40_001.0 / 1e6 * 0.50);
        close(long.cache_read_cost, 30_000.0 / 1e6 * 0.05);
        close(long.cache_write_cost, 30_000.0 / 1e6 * 0.625);
    }

    /// 5-minute and 1-hour writes are priced separately, in both tiers.
    #[test]
    fn haiku_prices_five_minute_and_one_hour_writes_separately() {
        let five = settle(&haiku_usage(10_000, 0, 0, 10_000, Some(0))).unwrap();
        close(five.cache_write_cost, 10_000.0 / 1e6 * 0.125);
        let hour = settle(&haiku_usage(10_000, 0, 0, 10_000, Some(10_000))).unwrap();
        close(hour.cache_write_cost, 10_000.0 / 1e6 * 0.20);
        let mixed = settle(&haiku_usage(10_000, 0, 0, 10_000, Some(4_000))).unwrap();
        close(
            mixed.cache_write_cost,
            6_000.0 / 1e6 * 0.125 + 4_000.0 / 1e6 * 0.20,
        );
        let long_hour = settle(&haiku_usage(200_000, 0, 0, 150_000, Some(50_000))).unwrap();
        close(
            long_hour.cache_write_cost,
            100_000.0 / 1e6 * 0.625 + 50_000.0 / 1e6 * 1.0,
        );
        // Cache writes never also bill as fresh input.
        close(long_hour.input_cost, 50_000.0 / 1e6 * 0.50);
    }

    /// Anything that cannot establish the bill is not settled exactly; the
    /// caller falls back to the upper bound and marks the row estimated.
    #[test]
    fn haiku_incomplete_usage_is_not_settled_exactly() {
        // Writes with no TTL split.
        assert!(settle(&haiku_usage(10_000, 0, 0, 10_000, None)).is_none());
        // Split larger than the writes, or reads+writes larger than the prompt.
        assert!(settle(&haiku_usage(10_000, 0, 0, 100, Some(200))).is_none());
        assert!(settle(&haiku_usage(100, 0, 90, 90, Some(0))).is_none());
        // Missing counts.
        assert!(settle(&Usage::default()).is_none());
        assert!(settle(&Usage::new(Some(10), Some(1), None)).is_none());
        // No writes needs no split.
        assert!(settle(&haiku_usage(10, 1, 0, 0, None)).is_some());
        // Other providers and models never settle through this path.
        let u = haiku_usage(10, 1, 0, 0, None);
        assert!(published_exact_settlement("openrouter", "claude-haiku-5-5", &u).is_none());
        assert!(published_exact_settlement("anthropic", "claude-haiku-4-5", &u).is_none());
    }

    /// The reservation envelope still covers every exact settlement.
    #[test]
    fn haiku_exact_settlement_never_exceeds_the_reservation_envelope() {
        let upper = published_pricing_upper_bound("anthropic", "claude-haiku-5-5").unwrap();
        for usage in [
            haiku_usage(99_999, 500, 10_000, 10_000, Some(10_000)),
            haiku_usage(100_001, 500, 10_000, 90_000, Some(90_000)),
        ] {
            let exact = settle(&usage).unwrap().total_cost;
            let ceiling = super::super::cost_breakdown(&usage, &upper)
                .unwrap()
                .total_cost;
            assert!(exact <= ceiling + 1e-12, "{exact} > {ceiling}");
        }
    }

    /// Every model the Anthropic provider offers is priced with the right
    /// cache rates through the entry point the ledger uses. Iterates the
    /// provider's own list, so a new model cannot ship unpriced. Haiku 5.5 is
    /// deliberately NOT a flat price: it settles by tier and TTL through
    /// `published_exact_settlement`.
    #[test]
    fn every_current_first_party_claude_model_is_priced() {
        // (normalized name, input, output, cache_read)
        let expected = [
            ("claude-fable-5-2", 8.0, 40.0, 0.20),
            ("claude-fable-5-1", 10.0, 50.0, 0.25),
            ("claude-fable-5", 10.0, 50.0, 1.0),
            ("claude-opus-5-5", 4.0, 20.0, 0.20),
            ("claude-opus-5", 5.0, 25.0, 0.50),
            ("claude-opus-4-8", 5.0, 25.0, 0.50),
            ("claude-opus-4-7", 5.0, 25.0, 0.50),
            ("claude-opus-4-6", 5.0, 25.0, 0.50),
            ("claude-opus-4-5", 5.0, 25.0, 0.50),
            ("claude-sonnet-5-5", 2.0, 10.0, 0.10),
            ("claude-sonnet-5", 2.0, 10.0, 0.20),
            ("claude-sonnet-4-6", 3.0, 15.0, 0.30),
            ("claude-sonnet-4-5", 3.0, 15.0, 0.30),
            ("claude-haiku-4-5", 1.0, 5.0, 0.10),
        ];
        for model in crate::providers::anthropic::ANTHROPIC_KNOWN_MODELS {
            if is_haiku_55_name(model) {
                assert!(
                    super::super::maybe_get_pricing("anthropic", model).is_none(),
                    "{model} must not carry a flat price"
                );
                assert!(published_pricing_upper_bound("anthropic", model).is_some());
                assert!(settle(&haiku_usage(1_000, 100, 0, 0, None)).is_some());
                continue;
            }
            let name = normalized_claude_name(model);
            let (_, input, output, cache_read) = expected
                .iter()
                .find(|(m, ..)| *m == name)
                .unwrap_or_else(|| panic!("{model} is offered but has no expected price"));
            let p = super::super::maybe_get_pricing("anthropic", model)
                .unwrap_or_else(|| panic!("{model} must be priced"));
            assert_eq!(
                (p.input, p.output, p.cache_read),
                (Some(*input), Some(*output), Some(*cache_read)),
                "{model}"
            );
            let write = p
                .cache_write
                .unwrap_or_else(|| panic!("{model} cache write"));
            assert!((write - input * 1.25).abs() < 1e-9, "{model} write {write}");
            let hour = anthropic_cache_write_1h_rate("anthropic", model)
                .unwrap_or_else(|| panic!("{model} 1-hour write rate"));
            assert!((hour - input * 2.0).abs() < 1e-9, "{model} 1h {hour}");
        }
        // Every first-party anthropic row in the bundled catalog has rates
        // except Haiku 5.5, whose catalog row is for display only.
        for m in registry().get_all_models_for_provider("anthropic") {
            assert!(
                m.cost.input.is_some() && m.cost.output.is_some(),
                "{} is unpriced",
                m.id
            );
        }
    }

    /// Haiku 5.5 under any spelling or route: direct Anthropic spellings settle
    /// by tier; every other route stays unpriced (no flat low-tier price), so
    /// it reserves and settles at an upper bound, marked estimated.
    #[test]
    fn haiku_spellings_never_settle_at_a_flat_low_tier_price() {
        // 150K prompt, 2K output: $0.075 + $0.005 at the long tier.
        let big = haiku_usage(150_000, 2_000, 0, 0, None);
        for model in [
            "claude-haiku-5-5",
            "claude-haiku-5.5",
            "claude-haiku-5-5-latest",
            "claude-haiku-5-5-20261007",
            "anthropic/claude-haiku-5-5",
        ] {
            assert!(
                super::super::maybe_get_pricing("anthropic", model).is_none(),
                "{model}"
            );
            assert!(
                published_pricing_upper_bound("anthropic", model).is_some(),
                "{model}"
            );
            let exact = published_exact_settlement("anthropic", model, &big).unwrap();
            close(exact.total_cost, 0.080);
        }
        for provider in ["openrouter", "gcp_vertex_ai", "databricks", "aws_bedrock"] {
            for model in [
                "claude-haiku-5-5",
                "anthropic/claude-haiku-5-5",
                "claude-haiku-5-5@20261007",
                "anthropic.claude-haiku-5-5",
                "claude-haiku-5-5-latest",
            ] {
                assert!(
                    super::super::maybe_get_pricing(provider, model).is_none(),
                    "{provider}/{model} must stay unpriced"
                );
                assert!(
                    published_pricing_upper_bound(provider, model).is_none(),
                    "{provider}/{model}"
                );
                assert!(
                    published_exact_settlement(provider, model, &big).is_none(),
                    "{provider}/{model}"
                );
            }
        }
    }

    /// A zero-token prompt is usage that never arrived, not a free call.
    #[test]
    fn haiku_zero_prompt_is_not_settled_exactly() {
        let zero = Usage::new(Some(0), Some(50), None)
            .with_cache_tokens(Some(0), Some(0))
            .with_cache_write_1h(None);
        assert!(settle(&zero).is_none());
    }

    #[test]
    fn haiku_cache_savings_use_the_settled_tier() {
        let usage = haiku_usage(60_000, 0, 50_000, 0, None);
        close(
            published_exact_cache_savings("anthropic", "claude-haiku-5-5", &usage).unwrap(),
            50_000.0 / 1e6 * (0.10 - 0.01),
        );
        let long = haiku_usage(150_000, 0, 120_000, 0, None);
        close(
            published_exact_cache_savings("anthropic", "claude-haiku-5-5", &long).unwrap(),
            120_000.0 / 1e6 * (0.50 - 0.05),
        );
    }

    /// 1-hour writes bill at the published 1-hour rate on first-party models,
    /// not the 5-minute rate. Opus 5.5: a 100K write is $0.50 for 5 minutes,
    /// $0.80 for 1 hour. A write with no TTL split is billed at the 1-hour rate
    /// and flagged estimated; a model missing from the table uses 1.6x the
    /// 5-minute rate, also flagged.
    #[test]
    fn one_hour_writes_use_the_published_one_hour_rate_on_other_models() {
        let opus = super::super::maybe_get_pricing("anthropic", "claude-opus-5-5").unwrap();
        let hour = haiku_usage(100_000, 0, 0, 100_000, Some(100_000));
        let five = haiku_usage(100_000, 0, 0, 100_000, Some(0));
        let unknown = haiku_usage(100_000, 0, 0, 100_000, None);
        let settle_with = |u: &Usage, provider: &str| {
            exact_settlement(provider, "claude-opus-5-5", u, Some(&opus)).unwrap()
        };
        let cost = |u: &Usage, provider: &str| settle_with(u, provider).breakdown.total_cost;
        close(cost(&hour, "anthropic"), 0.80);
        assert!(!settle_with(&hour, "anthropic").estimated);
        close(cost(&five, "anthropic"), 0.50);
        assert!(!settle_with(&five, "anthropic").estimated);
        // Unknown split: the pessimistic 1-hour rate, flagged.
        close(cost(&unknown, "anthropic"), 0.80);
        assert!(settle_with(&unknown, "anthropic").estimated);
        // Only the first-party table is trusted for the 1-hour rate.
        close(cost(&hour, "openrouter"), 0.50);
        assert!(!settle_with(&hour, "openrouter").estimated);
        let mixed = haiku_usage(100_000, 0, 0, 100_000, Some(40_000));
        close(cost(&mixed, "anthropic"), 0.60 * 0.5 + 0.40 * 0.8);
        // A first-party model with no table entry: 1.6x the 5-minute rate.
        let future = Pricing {
            input: Some(3.0),
            output: Some(15.0),
            cache_read: Some(0.3),
            cache_write: Some(3.75),
        };
        let s = exact_settlement("anthropic", "claude-zz-future-9", &hour, Some(&future)).unwrap();
        close(s.breakdown.cache_write_cost, 100_000.0 / 1e6 * 3.75 * 1.6);
        assert!(s.estimated);
        // Haiku 5.5 settles through its own tier path, not estimated.
        let h = exact_settlement(
            "anthropic",
            "claude-haiku-5-5",
            &haiku_usage(10_000, 0, 0, 10_000, Some(10_000)),
            None,
        )
        .unwrap();
        close(h.breakdown.cache_write_cost, 10_000.0 / 1e6 * 0.20);
        assert!(!h.estimated);
    }

    #[test]
    fn bedrock_prefixed_haiku_names_are_recognised() {
        for model in [
            "us.anthropic.claude-haiku-5-5",
            "eu.anthropic.claude-haiku-5-5-v1:0",
            "global.anthropic.claude-haiku-5-5-20261007-v1:0",
            "anthropic.claude-haiku-5-5",
            "claude-haiku-5-5@20261007",
        ] {
            assert!(is_haiku_55_name(model), "{model}");
        }
        assert!(row_is_haiku_55(
            "amazon-bedrock/us.anthropic.claude-haiku-5.5"
        ));
        assert!(row_is_haiku_55("anthropic/claude-haiku-5.5"));
        assert!(!row_is_haiku_55(
            "amazon-bedrock/us.anthropic.claude-haiku-4.5"
        ));
        assert!(!is_haiku_55_name(
            "us.anthropic.claude-haiku-4-5-20251001-v1:0"
        ));
    }

    /// Unknown endpoints fail closed; a declared first-party wrapper still
    /// prices as Anthropic.
    #[test]
    fn undeclared_custom_wrappers_get_no_haiku_route_bound() {
        assert!(published_route_upper_bound("custom_never_declared", "claude-haiku-5-5").is_none());
        let live = wrapper_json("anthropic", "https://api.anthropic.com", Some("anthropic"));
        with_custom_provider_file("custom_anthropic_haiku55", &live, || {
            let p = published_route_upper_bound("custom_anthropic_haiku55", "claude-haiku-5-5")
                .expect("declared wrapper prices as Anthropic");
            close(p.input.unwrap(), 0.50);
        });
    }

    /// Every non-first-party Haiku 5.5 route is bounded at Haiku's own long
    /// tier x1.1 (not the provider worst case), and a small turn stays well
    /// under the default task cap.
    #[test]
    fn non_anthropic_haiku_routes_get_haikus_own_upper_bound() {
        for (provider, model) in [
            ("openrouter", "anthropic/claude-haiku-5-5"),
            ("gcp_vertex_ai", "claude-haiku-5-5@20261007"),
            ("aws_bedrock", "us.anthropic.claude-haiku-5-5"),
            ("databricks", "claude-haiku-5-5"),
        ] {
            let p = published_route_upper_bound(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model}"));
            close(p.input.unwrap(), 0.55);
            close(p.output.unwrap(), 2.75);
            close(p.cache_read.unwrap(), 0.055);
            close(p.cache_write.unwrap(), 1.1);
            // 200K window, 4K output: still far below the $3 default task gate.
            let usage = haiku_usage(200_000, 4_096, 0, 0, Some(0));
            let ceiling = super::super::cost_breakdown(&usage, &p).unwrap().total_cost;
            assert!(ceiling < 3.0, "{provider}: ${ceiling}");
        }
        // Direct Anthropic keeps the first-party envelope; other models get none.
        close(
            published_route_upper_bound("anthropic", "claude-haiku-5-5")
                .unwrap()
                .input
                .unwrap(),
            0.50,
        );
        assert!(published_route_upper_bound("openrouter", "anthropic/claude-opus-5-5").is_none());
    }
}
