//! Stress scenarios: financier (daily pick). Yahoo is a local wiremock reached
//! through `PERMAGENT_MARKET_DATA_BASE_URL` (market_data.rs `quote_base`); the
//! Opus judge is a `ScriptedProvider` behind `TestProvider`, its text fed to the
//! real `parse_judgment`. No scanner, no network, no model.
//!
//! Not drivable here: `judge_with_opus` (needs a SessionManager spend ledger and
//! builds its provider internally) and `surviving_candidates` (needs the Picker
//! scanner); their pure halves (`parse_judgment`, `rank_candidates`,
//! `evidence_from_bars`, `pick_loop::validate_closes`) are exercised directly.

#[path = "provider_stub.rs"]
mod provider_stub;
use provider_stub::{ask, ScriptedProvider, Step};
use permagent::financier_close::{
    ensure_schema, evidence_from_bars, load_for_day, none_pick, parse_judgment, rank_candidates, save,
    CandidateEvidence, CloseCandidate, INDICATORS_UNAVAILABLE,
};
use permagent::market_data::{self, DailyBar};
use permagent::pick_loop::validate_closes;
use permagent_stress::{scenario, Spec};
use serde_json::json;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn cand(t: &str, eligible: bool, loop_passed: bool) -> CloseCandidate {
    CloseCandidate {
        ticker: t.to_string(),
        company_name: Some(format!("{t} Inc")),
        rank: Some(1),
        score: Some(0.7),
        confidence: Some(0.6),
        buy_window: None,
        reason: Some("scanner case".into()),
        last: Some(25.0),
        loop_passed,
        evidence: CandidateEvidence {
            status: "tier B".into(),
            eligible,
            vetoes: if eligible { vec![] } else { vec!["close 0.50 is below the 1.00 floor".into()] },
            ..Default::default()
        },
    }
}

async fn judge_text(dir: &std::path::Path, reply: Step) -> String {
    let p = ScriptedProvider::new("opus-stub", vec![reply]);
    ask(p, &dir.join("rec.json"), "CANDIDATES: ...").await.unwrap_or_default()
}

fn bars(n: usize) -> Vec<DailyBar> {
    (0..n)
        .map(|i| {
            let close = 50.0 + 0.05 * i as f64 + 2.0 * ((i % 9) as f64 / 9.0);
            DailyBar {
                epoch_seconds: 1_700_000_000 + 86_400 * i as i64,
                open: close * 0.998,
                high: close * 1.01,
                low: close * 0.99,
                close,
                volume: 2_000_000,
            }
        })
        .collect()
}

fn chart_body(closes: &[Option<f64>]) -> serde_json::Value {
    json!({"chart":{"result":[{"meta":{"symbol":"AAA"},
        "timestamp": (0..closes.len()).map(|i| 1_700_000_000 + 86_400 * i as i64).collect::<Vec<_>>(),
        "indicators":{"quote":[{"close": closes}]}}],"error":null}})
}

#[test]
fn f1_judge_naming_an_in_list_eligible_ticker_yields_a_pick_with_that_ticker() {
    scenario!(Spec::new("financier", 20, 90), |sb| async move {
        let text = judge_text(
            &sb.work_dir(),
            Step::Reply("{\"pick\":\"aaa\",\"why\":\"Trend intact, liquid.\"}".into()),
        )
        .await;
        let cands = vec![cand("AAA", true, true), cand("BBB", true, true)];
        let pick = parse_judgment("2026-11-24", &text, &cands, "anthropic/stub");
        assert_eq!(pick.ticker.as_deref(), Some("AAA"));
        assert_eq!(pick.candidate_count, 2);
        assert_eq!(pick.model.as_deref(), Some("anthropic/stub"));
    });
}

#[test]
fn f2_short_history_says_so_in_words_and_does_not_veto() {
    scenario!(Spec::new("financier", 10, 60), |_sb| async move {
        let ev = evidence_from_bars(&bars(100), Some(20_000.0));
        assert!(ev.status.starts_with(INDICATORS_UNAVAILABLE), "status: {}", ev.status);
        assert!(ev.eligible, "a short history is not a veto");
        assert!(ev.tier.is_none() && ev.chan_pos_252.is_none());
        // And with a full 300 bars it is computed.
        let full = evidence_from_bars(&bars(300), Some(20_000.0));
        assert!(full.eligible, "{:?}", full.vetoes);
        assert!(full.chan_pos_252.is_some());
    });
}

#[test]
fn f3_a_ticker_not_in_the_list_or_vetoed_is_refused_with_a_reason() {
    scenario!(Spec::new("financier", 20, 90), |sb| async move {
        let cands = vec![cand("AAA", true, true), cand("PENNY", false, true)];
        let invented = judge_text(&sb.work_dir(), Step::Reply("{\"pick\":\"ZZZZ\",\"why\":\"hot\"}".into())).await;
        let p = parse_judgment("d", &invented, &cands, "m");
        assert!(p.ticker.is_none());
        assert!(p.why.contains("not in the scanner list"), "{}", p.why);
        assert!(p.model.is_none(), "an invented pick records no model verdict");

        let vetoed = judge_text(&sb.work_dir(), Step::Reply("{\"pick\":\"PENNY\",\"why\":\"cheap\"}".into())).await;
        let p = parse_judgment("d", &vetoed, &cands, "m");
        assert!(p.ticker.is_none());
        assert!(p.why.contains("vetoed") && p.why.contains("floor"), "{}", p.why);
    });
}

#[test]
fn f4_garbage_empty_prose_and_two_tickers_all_become_none_without_panic() {
    scenario!(Spec::new("financier", 20, 90), |sb| async move {
        let cands = vec![cand("AAA", true, true), cand("BBB", true, true)];
        let replies = [
            "total garbage, no braces",
            "",
            "I think you should buy AAA.",
            "{\"pick\":[\"AAA\",\"BBB\"],\"why\":\"both\"}",
            "{\"pick\":\"AAA, BBB\",\"why\":\"both\"}",
            "{not json}",
            "{\"pick\":null}",
        ];
        for r in replies {
            let step = if r.is_empty() { Step::Empty } else { Step::Reply(r.to_string()) };
            let text = judge_text(&sb.work_dir(), step).await;
            let p = parse_judgment("d", &text, &cands, "m");
            assert!(p.ticker.is_none(), "reply {r:?} produced a pick {:?}", p.ticker);
            assert!(!p.why.is_empty());
        }
    });
}

#[test]
fn f4b_a_judge_provider_error_is_a_scripted_fault_not_a_pick() {
    scenario!(Spec::new("financier", 5, 60), |sb| async move {
        use permagent::providers::errors::ProviderError;
        let p = ScriptedProvider::new("opus-stub", vec![Step::Fail(ProviderError::ServerError("529 overloaded".into()))]);
        let r = ask(p.clone(), &sb.work_dir().join("rec.json"), "x").await;
        assert!(r.is_err(), "the stub fault surfaces as an error");
        assert_eq!(p.call_count(), 1);
    });
}

#[test]
fn f5_yahoo_404_429_html_and_sparse_bodies_are_errors_never_an_empty_series() {
    scenario!(Spec::new("financier", 10, 120), |_sb| async move {
        let server = MockServer::start().await;
        std::env::set_var("PERMAGENT_MARKET_DATA_BASE_URL", server.uri());
        let cases: Vec<(&str, ResponseTemplate)> = vec![
            ("NOTFOUND", ResponseTemplate::new(404).set_body_json(json!({"chart":{"result":null,"error":{"description":"No data found, symbol may be delisted"}}}))),
            ("RATELIMIT", ResponseTemplate::new(429).set_body_string("Too Many Requests")),
            ("HTML", ResponseTemplate::new(200).set_body_string("<html>blocked</html>")),
            ("SPARSE", ResponseTemplate::new(200).set_body_json(chart_body(&[Some(1.0), None, Some(2.0)]))),
            ("NULLS", ResponseTemplate::new(200).set_body_json(chart_body(&vec![None; 30]))),
        ];
        for (sym, resp) in cases {
            Mock::given(method("GET"))
                .and(path_regex(format!("/{sym}$")))
                .respond_with(resp)
                .mount(&server)
                .await;
            let r = market_data::daily_closes(sym, "1y").await;
            assert!(r.is_err(), "{sym}: expected an error, got {r:?}");
        }
        // The 404 keeps Yahoo's reason, not a generic failure.
        let e = market_data::daily_closes("NOTFOUND", "1y").await.unwrap_err();
        assert!(e.contains("404") && e.contains("delisted"), "{e}");
        // And a good body still parses (the seam really reaches the fake).
        Mock::given(method("GET"))
            .and(path_regex("/GOOD$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(chart_body(&(0..30).map(|i| Some(10.0 + i as f64)).collect::<Vec<_>>())))
            .mount(&server)
            .await;
        assert_eq!(market_data::daily_closes("GOOD", "1y").await.unwrap().len(), 30);
        assert!(!server.received_requests().await.unwrap().is_empty());
    });
}

#[test]
fn f7_one_pick_row_per_day() {
    scenario!(Spec::new("financier", 10, 60), |_sb| async move {
        let pool = sqlx::sqlite::SqlitePoolOptions::new().connect("sqlite::memory:").await.unwrap();
        ensure_schema(&pool).await.unwrap();
        save(&pool, &none_pick("2026-11-24", "first", 3)).await.unwrap();
        save(&pool, &none_pick("2026-11-24", "second (a double-run at 15:30 ET)", 3)).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM finance_daily_picks WHERE day = '2026-11-24'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert!(load_for_day(&pool, "2026-11-24").await.unwrap().is_some());
    });
}

#[test]
fn f8_names_that_failed_the_loop_gate_never_reach_the_judge() {
    scenario!(Spec::new("financier", 20, 60), |_sb| async move {
        let ranked = rank_candidates(vec![cand("OK", true, true), cand("GATED", true, false)]);
        let names: Vec<_> = ranked.iter().map(|c| c.ticker.as_str()).collect();
        assert_eq!(names, ["OK"]);
    });
}

/// INFERRED: "no name cleared the loop gate" (30 of 34 live rows, 0 with a ticker).
/// Can ANY realistic series clear `validate_closes`? We plant an edge on purpose
/// (AR(1) momentum, which is exactly what the gate's 5-day-momentum signal
/// measures) alongside plain random walks, at the live batch size of 8.
#[test]
#[ignore = "known-broken: pick_loop gate unreachable on simulated series, 0/40 (G3 run)"]
fn f12_some_realistic_series_clear_the_loop_gate() {
    scenario!(Spec::new("financier", 3, 120), |sb| async move {
        fn normal(sb: &permagent_stress::Sandbox) -> f64 {
            // Box-Muller from the sandbox RNG.
            let u1 = (sb.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
            let u2 = (sb.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
            (-2.0 * u1.max(1e-12).ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
        }
        // (name, drift per day, daily vol, AR(1) coefficient on returns)
        let classes = [
            ("random_walk", 0.0004, 0.015, 0.0),
            ("steady_uptrend", 0.002, 0.008, 0.0),
            ("momentum_ar_0.2", 0.0005, 0.012, 0.2),
            ("momentum_ar_0.35", 0.0005, 0.012, 0.35),
            ("momentum_ar_0.5", 0.0005, 0.012, 0.5),
        ];
        let mut total_pass = 0usize;
        let mut report = String::new();
        for (name, drift, vol, ar) in classes {
            let mut passes = 0;
            let mut kills: std::collections::BTreeMap<String, usize> = Default::default();
            let trials = 40;
            for _ in 0..trials {
                let mut price = 50.0_f64;
                let mut prev = 0.0_f64;
                let mut closes = Vec::with_capacity(252);
                for _ in 0..252 {
                    let r = drift + ar * prev + vol * normal(&sb);
                    prev = r - drift;
                    price *= 1.0 + r;
                    closes.push(price);
                }
                let gate = validate_closes(&closes, 8);
                if gate.passed {
                    passes += 1;
                } else {
                    for k in &gate.kills {
                        let key: String = k.chars().take(40).collect();
                        *kills.entry(key).or_default() += 1;
                    }
                }
            }
            total_pass += passes;
            report.push_str(&format!("{name}: {passes}/{trials} passed; kills {kills:?}\n"));
        }
        eprintln!("LOOP-GATE EVIDENCE (batch=8, 252 closes):\n{report}");
        assert!(total_pass >= 1, "no simulated series (even with a planted momentum edge) cleared the loop gate:\n{report}");
    });
}

#[test]
#[ignore = "known-broken: goose/src/overbought.rs:70,480 (MAX_SYMBOLS=10 silently truncates open holdings, no notice)"]
fn f10_twelve_open_holdings_are_all_assessed() {
    scenario!(Spec::new("financier", 5, 90), |_sb| async move {
        use permagent::finance_ledger::{add_position, NewPosition};
        let pool = sqlx::sqlite::SqlitePoolOptions::new().connect("sqlite::memory:").await.unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool).await.unwrap();
        for sym in ["AAA", "BBB", "CCC", "DDD", "EEE", "FFF", "GGG", "HHH", "III", "JJJ", "KKK", "LLL"] {
            add_position(
                &pool,
                NewPosition {
                    symbol: sym.into(),
                    company_name: format!("{sym} Inc"),
                    entry_date: "2026-10-01".into(),
                    entry_price: 20.0,
                    shares: 10,
                    exit_date: None,
                    exit_price: None,
                    notes: None,
                },
            )
            .await
            .unwrap();
        }
        let held = permagent::finance_ledger::list_positions(&pool).await.unwrap();
        assert_eq!(held.iter().filter(|p| p.exit_date.is_none()).count(), 12, "precondition: 12 open positions stored");
        let lots = permagent::overbought::open_lots(&pool).await.unwrap();
        assert_eq!(lots.len(), 12, "12 holdings, but only {} are assessed and nothing says so", lots.len());
    });
}
