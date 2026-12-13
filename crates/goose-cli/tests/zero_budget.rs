use permagent::config::GooseMode;
use permagent::cost_router::budget::{budget_verdict, BudgetBand, BudgetCeilings, BudgetConfig};
use permagent::session::{CostReservationOutcome, SessionManager, SessionType};

fn zero() -> BudgetConfig {
    let ceilings = BudgetCeilings {
        soft: 0.0,
        gate: 0.0,
        hard: 0.0,
    };
    BudgetConfig {
        task: ceilings,
        session: ceilings,
    }
}

#[test]
fn zero_budget_allows_free_tools_but_blocks_any_positive_spend() {
    assert_eq!(budget_verdict(0.0, 0.0, &zero()).band, BudgetBand::Ok);
    assert_eq!(
        budget_verdict(0.000001, 0.0, &zero()).band,
        BudgetBand::Hard
    );
    assert_eq!(
        budget_verdict(0.0, 0.000001, &zero()).band,
        BudgetBand::Hard
    );
    let c = BudgetConfig::default();
    assert_eq!(budget_verdict(c.task.gate, 0.0, &c).band, BudgetBand::Gate);
    assert_eq!(budget_verdict(c.task.hard, 0.0, &c).band, BudgetBand::Hard);
}

#[tokio::test]
async fn zero_budget_refuses_even_tiny_paid_reservations() {
    let dir = tempfile::tempdir().unwrap();
    let sm = SessionManager::new(dir.path().to_path_buf());
    let session = sm
        .create_session(
            dir.path().to_path_buf(),
            "zero budget".into(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    let task = sm.begin_budget_task(&session.id).await.unwrap();
    for (id, config) in [
        ("zero-task", zero()),
        (
            "zero-session",
            BudgetConfig {
                task: BudgetConfig::default().task,
                session: zero().session,
            },
        ),
    ] {
        let result = sm
            .reserve_provider_invocation(
                id,
                &session.id,
                Some(&task),
                0.000001,
                "2099-01-01T00:00:00Z",
                &config,
            )
            .await
            .unwrap();
        assert!(
            matches!(result, CostReservationOutcome::Refused { .. }),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn outstanding_paid_hold_still_counts_against_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let sm = SessionManager::new(dir.path().to_path_buf());
    let session = sm
        .create_session(
            dir.path().to_path_buf(),
            "held budget".into(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    let task = sm.begin_budget_task(&session.id).await.unwrap();
    let held = sm
        .reserve_provider_invocation(
            "held",
            &session.id,
            Some(&task),
            0.1,
            "2099-01-01T00:00:00Z",
            &BudgetConfig::default(),
        )
        .await
        .unwrap();
    assert!(matches!(held, CostReservationOutcome::Granted { .. }));
    let capped = BudgetCeilings {
        soft: 0.0,
        gate: 0.1005,
        hard: 0.1005,
    };
    let result = sm
        .reserve_provider_invocation(
            "paid-after-hold",
            &session.id,
            Some(&task),
            0.001,
            "2099-01-01T00:00:00Z",
            &BudgetConfig {
                task: capped,
                session: capped,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(result, CostReservationOutcome::Refused { .. }),
        "{result:?}"
    );
}
