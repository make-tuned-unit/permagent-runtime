//! The per-Review spending cap (owner decision §12.2: the strongest model, at
//! most $1.00 per Review, covering the analyst and the Council together).
//!
//! The rule is "never START a call that could cross the cap". Every call is
//! priced at its worst case before it is made — its input tokens, estimated
//! pessimistically from the text, plus its whole output allowance — and held
//! against the cap. When it returns, the hold is replaced by what the
//! provider's own usage says it cost at the canonical price
//! (`providers::canonical`). A call that failed after dispatch keeps its
//! worst case: whether it consumed tokens is unknown, and an unknown must
//! count against the cap, never for it.
//!
//! An unpriced model is billed at the provider's worst known price
//! (`worst_case_pricing`) — the same fail-closed rule as the cost ledger — so
//! a missing price can only make the cap fire early, never late.

use crate::providers::base::Usage;
use crate::providers::canonical::published_prices::{
    exact_settlement, published_route_upper_bound,
};
use crate::providers::canonical::{cost_of, maybe_get_pricing, worst_case_pricing, Pricing};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// A price to plan with, and whether it is the model's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rate {
    pub pricing: Pricing,
    /// False when the model is unpriced and the provider's worst case stands in.
    pub exact: bool,
}

/// The canonical price of `provider/model`, else the provider's worst case.
/// `None` only when nothing at all is priced for the provider — such a call
/// cannot be bounded and is refused.
pub fn rate_for(provider: &str, model: &str) -> Option<Rate> {
    // A model whose bill depends on the prompt tier and cache TTL (Haiku 5.5)
    // is planned at its published upper bound, not the provider's worst case;
    // its settlement below is exact when the usage is complete.
    if let Some(pricing) = published_route_upper_bound(provider, model) {
        return Some(Rate {
            pricing,
            exact: false,
        });
    }
    if let Some(pricing) = maybe_get_pricing(provider, model) {
        if pricing.input.is_some() && pricing.output.is_some() {
            return Some(Rate {
                pricing,
                exact: true,
            });
        }
    }
    worst_case_pricing(provider).map(|pricing| Rate {
        pricing,
        exact: false,
    })
}

/// A pessimistic token count for `chars` characters of prompt: English runs
/// about four characters a token, so three over-counts, plus a fixed overhead
/// for message framing. Over-counting only makes the cap fire early.
pub fn estimate_tokens(chars: usize) -> u64 {
    (chars as u64).div_ceil(3) + 64
}

/// The most a call can cost: every input token plus the full output allowance.
pub fn worst_case_usd(rate: &Rate, input_tokens: u64, max_output_tokens: u64) -> f64 {
    let input = rate.pricing.input.unwrap_or(0.0) * input_tokens as f64 / 1_000_000.0;
    let output = rate.pricing.output.unwrap_or(0.0) * max_output_tokens as f64 / 1_000_000.0;
    input + output
}

/// One call, as the review records it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CallSpend {
    /// analyst | round1 | round2 | chair.
    pub role: String,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    pub cost_usd: f64,
    /// The worst case it was held at before it ran.
    pub held_usd: f64,
    /// ok | failed (charged at its worst case).
    pub status: String,
    /// The price was the provider's worst case, not the model's own.
    #[serde(default)]
    pub estimated_price: bool,
}

#[derive(Debug, Default)]
struct State {
    spent: f64,
    held: f64,
    calls: Vec<CallSpend>,
}

/// The review's meter. Shared by reference between the analyst step and the
/// Council's seats, which run concurrently, hence the lock.
#[derive(Debug)]
pub struct SpendMeter {
    cap_usd: f64,
    state: Mutex<State>,
}

/// A worst case held against the cap for one call in flight.
#[derive(Debug)]
#[must_use = "a hold must be settled or failed, or its worst case stays held"]
pub struct Hold {
    usd: f64,
    rate: Rate,
    role: String,
    provider: String,
    model: String,
}

impl Hold {
    pub fn usd(&self) -> f64 {
        self.usd
    }
}

impl SpendMeter {
    pub fn new(cap_usd: f64) -> Self {
        SpendMeter {
            cap_usd,
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn cap_usd(&self) -> f64 {
        self.cap_usd
    }

    /// Settled spend so far.
    pub fn spent_usd(&self) -> f64 {
        self.lock().spent
    }

    /// What is left for new calls: the cap less settled spend and live holds.
    pub fn remaining_usd(&self) -> f64 {
        let s = self.lock();
        (self.cap_usd - s.spent - s.held).max(0.0)
    }

    pub fn calls(&self) -> Vec<CallSpend> {
        self.lock().calls.clone()
    }

    /// Hold a call's worst case, or refuse it because it could cross the cap.
    pub fn hold(
        &self,
        role: &str,
        provider: &str,
        model: &str,
        prompt_chars: usize,
        max_output_tokens: u64,
    ) -> Result<Hold, String> {
        let rate = rate_for(provider, model).ok_or_else(|| {
            format!("{provider}/{model} has no known price, so its cost cannot be bounded")
        })?;
        let usd = worst_case_usd(&rate, estimate_tokens(prompt_chars), max_output_tokens);
        let mut s = self.lock();
        let left = self.cap_usd - s.spent - s.held;
        if usd > left + 1e-9 {
            return Err(format!(
                "{role} on {provider}/{model} could cost up to ${usd:.2}, more than the ${:.2} left \
                 of this review's ${:.2} cap",
                left.max(0.0),
                self.cap_usd
            ));
        }
        s.held += usd;
        Ok(Hold {
            usd,
            rate,
            role: role.to_string(),
            provider: provider.to_string(),
            model: model.to_string(),
        })
    }

    /// The call returned: replace its hold with what its usage cost. Usage
    /// with no token counts at all is charged at the hold, as unknown.
    pub fn settle(&self, hold: Hold, usage: &Usage) -> f64 {
        let has_usage = usage.input_tokens.is_some() || usage.output_tokens.is_some();
        let mut exact_price = false;
        let mut settled_estimated = false;
        let cost = if has_usage {
            let published = maybe_get_pricing(&hold.provider, &hold.model);
            match exact_settlement(&hold.provider, &hold.model, usage, published.as_ref()) {
                Some(settled) => {
                    exact_price = !settled.estimated;
                    settled_estimated = settled.estimated;
                    settled.breakdown.total_cost
                }
                None => cost_of(usage, &hold.rate.pricing).unwrap_or(hold.usd),
            }
        } else {
            hold.usd
        };
        let mut s = self.lock();
        s.held = (s.held - hold.usd).max(0.0);
        s.spent += cost;
        s.calls.push(CallSpend {
            role: hold.role,
            provider: hold.provider,
            model: hold.model,
            input_tokens: i64::from(usage.input_tokens.unwrap_or(0)),
            output_tokens: i64::from(usage.output_tokens.unwrap_or(0)),
            cost_usd: cost,
            held_usd: hold.usd,
            status: if has_usage { "ok" } else { "failed" }.to_string(),
            estimated_price: settled_estimated || (!hold.rate.exact && !exact_price),
        });
        cost
    }

    /// The call failed after it may have been sent: its worst case is spent.
    pub fn fail(&self, hold: Hold) -> f64 {
        self.settle(hold, &Usage::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: i32, output: i32) -> Usage {
        Usage::new(Some(input), Some(output), None)
    }

    #[test]
    fn the_strongest_model_is_priced_from_the_published_table() {
        let rate = rate_for("anthropic", "claude-opus-5-5").expect("priced");
        assert!(rate.exact, "Opus 5.5 carries its own published price");
        assert_eq!(rate.pricing.input, Some(4.0));
        assert_eq!(rate.pricing.output, Some(20.0));
    }

    #[test]
    fn haiku_55_is_planned_at_its_upper_bound_and_settles_exactly() {
        let rate = rate_for("anthropic", "claude-haiku-5-5").expect("priced");
        assert!(!rate.exact);
        assert_eq!(rate.pricing.output, Some(2.50));
        let meter = SpendMeter::new(1.0);
        let hold = meter
            .hold("chair", "anthropic", "claude-haiku-5-5", 3_000, 2_000)
            .unwrap();
        assert!(hold.usd < 0.01, "held at the Haiku bound, not a worst case");
        let complete =
            Usage::new(Some(2_000), Some(1_000), None).with_cache_tokens(Some(0), Some(0));
        let cost = meter.settle(hold, &complete);
        assert!((cost - 0.0007).abs() < 1e-12, "{cost}");
        assert!(!meter.calls()[0].estimated_price);
    }

    /// A Bedrock-style or reseller Haiku 5.5 is planned and settled at Haiku's
    /// own long-tier price (x1.1), marked estimated, not the provider's worst case.
    #[test]
    fn non_anthropic_haiku_routes_use_haikus_own_price() {
        for (provider, model) in [
            ("aws_bedrock", "us.anthropic.claude-haiku-5-5"),
            ("openrouter", "anthropic/claude-haiku-5-5"),
            ("gcp_vertex_ai", "claude-haiku-5-5@20261007"),
        ] {
            let rate = rate_for(provider, model).expect("priced");
            assert!(!rate.exact, "{provider}");
            assert!(
                (rate.pricing.output.unwrap() - 2.75).abs() < 1e-9,
                "{provider}"
            );
            let meter = SpendMeter::new(1.0);
            let hold = meter.hold("chair", provider, model, 3_000, 2_000).unwrap();
            let u = Usage::new(Some(2_000), Some(1_000), None).with_cache_tokens(Some(0), Some(0));
            let cost = meter.settle(hold, &u);
            assert!((cost - 0.00385).abs() < 1e-9, "{provider} {cost}");
            assert!(meter.calls()[0].estimated_price, "{provider}");
        }
    }

    #[test]
    fn an_unpriced_model_is_billed_at_the_providers_worst_case() {
        let rate = rate_for("anthropic", "zz-unpriced-model").expect("worst case");
        assert!(!rate.exact);
        let opus = rate_for("anthropic", "claude-opus-5-5").unwrap();
        assert!(rate.pricing.output.unwrap() >= opus.pricing.output.unwrap());
    }

    #[test]
    fn a_call_that_could_cross_the_cap_is_never_started() {
        let meter = SpendMeter::new(0.10);
        // 12k output tokens at $20/M is $0.24 on its own.
        let err = meter
            .hold("analyst", "anthropic", "claude-opus-5-5", 30_000, 12_000)
            .unwrap_err();
        assert!(err.contains("cap"), "{err}");
        assert_eq!(meter.spent_usd(), 0.0);
        assert!((meter.remaining_usd() - 0.10).abs() < 1e-9);
    }

    #[test]
    fn a_hold_is_replaced_by_the_actual_cost_and_frees_the_rest() {
        let meter = SpendMeter::new(1.0);
        let hold = meter
            .hold("analyst", "anthropic", "claude-opus-5-5", 40_000, 12_000)
            .unwrap();
        let held = hold.usd();
        assert!(held > 0.24 && held < 0.35, "{held}");
        assert!((meter.remaining_usd() - (1.0 - held)).abs() < 1e-9);
        // 10k in at $4/M + 3k out at $20/M = $0.04 + $0.06.
        let cost = meter.settle(hold, &usage(10_000, 3_000));
        assert!((cost - 0.10).abs() < 1e-9, "{cost}");
        assert!((meter.spent_usd() - 0.10).abs() < 1e-9);
        assert!((meter.remaining_usd() - 0.90).abs() < 1e-9);
        let calls = meter.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, "ok");
        assert_eq!(calls[0].output_tokens, 3_000);
    }

    #[test]
    fn a_failed_call_keeps_its_worst_case() {
        let meter = SpendMeter::new(1.0);
        let hold = meter
            .hold("round1", "anthropic", "claude-opus-5-5", 3_000, 2_000)
            .unwrap();
        let held = hold.usd();
        assert!((meter.fail(hold) - held).abs() < 1e-12);
        assert!((meter.spent_usd() - held).abs() < 1e-12);
        assert_eq!(meter.calls()[0].status, "failed");
    }

    #[test]
    fn concurrent_holds_cannot_together_cross_the_cap() {
        let meter = SpendMeter::new(0.10);
        // Each seat call is about $0.042 at worst.
        let a = meter.hold("round1", "anthropic", "claude-opus-5-5", 3_000, 2_000);
        let b = meter.hold("round1", "anthropic", "claude-opus-5-5", 3_000, 2_000);
        let c = meter.hold("round1", "anthropic", "claude-opus-5-5", 3_000, 2_000);
        assert!(a.is_ok() && b.is_ok());
        assert!(c.is_err(), "the third would cross $0.10");
        meter.fail(a.unwrap());
        meter.fail(b.unwrap());
        assert!(meter.spent_usd() <= 0.10);
    }
}
