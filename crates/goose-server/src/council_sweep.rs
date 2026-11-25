//! The Council's weekly pass.
//!
//! Hourly tick; a session is due Sunday 22:00 local onward (Monday catch-up if
//! the machine slept). No-ops unless `council_enabled` is on. Re-reads the flag
//! every tick so a Settings flip needs no restart.

use crate::state::AppState;
use chrono::{DateTime, Local};
use permagent::agent_health::{classify_error, ErrorClass, Outcome as HealthOutcome};
use permagent::council::preparation::{CODE_APPROVAL_REQUIRED, CODE_REFUSED};
use permagent::council::{self, debate, due, store};
use permagent::session::SessionManager;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const STARTUP_DELAY: Duration = Duration::from_secs(600);
const TICK: Duration = Duration::from_secs(3600);

pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        loop {
            run_once(&state).await;
            tokio::time::sleep(TICK).await;
        }
    });
}

async fn run_once(state: &AppState) {
    if !council::is_enabled() {
        tracing::debug!(target: "permagentd::council", "weekly pass idle (council_enabled=false)");
        return;
    }
    let pool = match state.session_manager().pool_clone().await {
        Ok(pool) => pool,
        Err(e) => {
            tracing::debug!(target: "permagentd::council", "weekly pass skipped: {e}");
            return;
        }
    };
    let last = match store::last_success_started_at(&pool).await {
        Ok(ts) => ts
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.with_timezone(&Local)),
        Err(e) => {
            tracing::warn!(target: "permagentd::council", "could not read last session: {e}");
            return;
        }
    };
    if !due::should_run(Local::now(), last) {
        return;
    }
    tracing::info!(target: "permagentd::council", "convening weekly council");
    // The occurrence reuses its attribution parent and Council-owned child;
    // only Council preparation begins the child's budget task, once.
    let manager = Arc::new(SessionManager::instance());
    let session_id = match council::preparation::weekly_parent(&manager).await {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(target: "permagentd::council", "weekly Council skipped; could not load attribution session: {e}");
            permagent::agent_health::record(
                &pool,
                council::AGENT_ID,
                HealthOutcome::Failed {
                    class: ErrorClass::Storage,
                },
            )
            .await;
            return;
        }
    };
    let caller = debate::LiveCaller::new(manager, session_id);
    let result = council::convene(&pool, store::Trigger::Weekly, None, &caller).await;
    // Every outcome is recorded, including a block `classify` below calls a
    // `Repeat`: the log goes quiet on an unchanged refusal, the owner's view
    // of the agent must not.
    permagent::agent_health::record(&pool, council::AGENT_ID, health_outcome(&result)).await;
    match result {
        Ok(c) => tracing::info!(
            target: "permagentd::council",
            session = %c.session_id,
            status = ?c.status,
            members = c.n_members,
            ok = c.n_ok,
            actions = c.n_actions,
            "weekly council finished"
        ),
        Err(e) => match classify(&e, &LAST_OUTCOME) {
            Outcome::Repeat => {
                tracing::debug!(target: "permagentd::council", "weekly council still blocked: {e}")
            }
            Outcome::Waiting => tracing::info!(
                target: "permagentd::council",
                "weekly council is waiting on its Decision Inbox card: {e}"
            ),
            Outcome::Refused => {
                tracing::info!(target: "permagentd::council", "weekly council not run: {e}")
            }
            Outcome::Failed => {
                tracing::warn!(target: "permagentd::council", "weekly council failed: {e}")
            }
        },
    }
}

/// How a weekly pass ended, for the agent-health record. A refusal over the
/// budget ceiling and a card still waiting on the owner are failures here: in
/// both the Council did not convene.
fn health_outcome(result: &Result<council::Convened, String>) -> HealthOutcome {
    match result {
        Ok(c) => match c.status {
            store::SessionStatus::Complete | store::SessionStatus::Partial => {
                HealthOutcome::Produced {
                    artifact: "council session",
                }
            }
            _ => HealthOutcome::Failed {
                class: c
                    .error
                    .as_deref()
                    .map_or(ErrorClass::Other, classify_error),
            },
        },
        // The owner's own choice (answering the approval card with cancel) makes
        // every hourly retry that week return "already admitted or cancelled".
        // That is not a failure of the Council and must not raise a notice.
        Err(e) if owner_cancelled(e) => HealthOutcome::NothingDue,
        Err(e) => {
            let code = e.split(':').next().unwrap_or_default();
            let class = if code == CODE_APPROVAL_REQUIRED {
                ErrorClass::AwaitingApproval
            } else if code == CODE_REFUSED {
                match classify_error(e) {
                    ErrorClass::OverBudget => ErrorClass::OverBudget,
                    _ => ErrorClass::Refused,
                }
            } else {
                classify_error(e)
            };
            HealthOutcome::Failed { class }
        }
    }
}

/// The two refusals that follow the owner cancelling the week's Council card.
fn owner_cancelled(error: &str) -> bool {
    error.contains("already admitted or cancelled")
        || error.contains("authorization was cancelled")
}

/// The last blocked outcome this process logged. The sweep retries hourly for
/// the whole week, so an unchanged block — a card still unanswered, an
/// occurrence already refused — would otherwise write the same line ~150 times.
static LAST_OUTCOME: Mutex<Option<String>> = Mutex::new(None);

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Identical to the last logged block: nothing new to say.
    Repeat,
    /// Budget admission raised (or found) a Decision Inbox card; the expected
    /// state until the user answers it, not a failure.
    Waiting,
    /// A deliberate refusal: cancelled, already run, hard limit.
    Refused,
    /// Anything else, including an approval the admission check rejected.
    Failed,
}

fn classify(error: &str, last: &Mutex<Option<String>>) -> Outcome {
    let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
    if last.as_deref() == Some(error) {
        return Outcome::Repeat;
    }
    *last = Some(error.to_string());
    let code = error.split(':').next().unwrap_or_default();
    if code == CODE_APPROVAL_REQUIRED {
        Outcome::Waiting
    } else if code == CODE_REFUSED {
        Outcome::Refused
    } else {
        Outcome::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::council::preparation::CODE_UNKNOWN;

    #[test]
    fn an_unanswered_card_logs_once_as_waiting_then_goes_quiet() {
        let last = Mutex::new(None);
        let waiting =
            format!("{CODE_APPROVAL_REQUIRED}: approve the bounded convene (Decision Inbox: d1)");
        assert_eq!(classify(&waiting, &last), Outcome::Waiting);
        assert_eq!(classify(&waiting, &last), Outcome::Repeat);
        assert_eq!(classify(&waiting, &last), Outcome::Repeat);
        let refused = format!("{CODE_REFUSED}: already admitted or cancelled");
        assert_eq!(classify(&refused, &last), Outcome::Refused);
        assert_eq!(classify(&refused, &last), Outcome::Repeat);
    }

    /// A rejected approval or a storage fault is a real failure and says so,
    /// once, and again whenever it changes.
    #[test]
    fn failures_warn_and_a_changed_failure_warns_again() {
        let last = Mutex::new(None);
        let a = format!("{CODE_UNKNOWN}: unauthorized: approval actor may not fund this plan");
        let b = format!("{CODE_UNKNOWN}: database is locked");
        assert_eq!(classify(&a, &last), Outcome::Failed);
        assert_eq!(classify(&a, &last), Outcome::Repeat);
        assert_eq!(classify(&b, &last), Outcome::Failed);
        assert_eq!(classify("council_enabled is off", &last), Outcome::Failed);
    }

    fn convened(status: store::SessionStatus, error: Option<&str>) -> council::Convened {
        council::Convened {
            session_id: "s".into(),
            status,
            headline: String::new(),
            markdown: String::new(),
            n_members: 3,
            n_ok: 3,
            n_actions: 0,
            error: error.map(str::to_string),
        }
    }

    /// The live failure: the weekly plan ($101) against the $6 ceiling, refused
    /// every week for three weeks and never shown to the owner.
    #[test]
    fn a_hard_limit_refusal_is_recorded_as_over_budget() {
        let refused: Result<council::Convened, String> = Err(format!(
            "{CODE_REFUSED}: Council hard limit refused authorization: requested $101.00; ceiling $6.00."
        ));
        assert_eq!(
            health_outcome(&refused),
            HealthOutcome::Failed {
                class: ErrorClass::OverBudget
            }
        );
        let other: Result<council::Convened, String> =
            Err(format!("{CODE_REFUSED}: a council session is already running"));
        assert_eq!(
            health_outcome(&other),
            HealthOutcome::Failed {
                class: ErrorClass::Refused
            }
        );
    }

    #[test]
    fn the_owner_cancelling_the_card_is_not_a_council_failure() {
        for msg in [
            "This Council occurrence was already admitted or cancelled; it cannot run again",
            "Council authorization was cancelled for this occurrence",
        ] {
            let r: Result<council::Convened, String> = Err(format!("{CODE_REFUSED}: {msg}"));
            assert_eq!(health_outcome(&r), HealthOutcome::NothingDue, "{msg}");
        }
    }

    #[test]
    fn a_card_waiting_on_the_owner_and_a_failed_session_are_not_a_success() {
        let waiting: Result<council::Convened, String> =
            Err(format!("{CODE_APPROVAL_REQUIRED}: approve the bounded convene"));
        assert_eq!(
            health_outcome(&waiting),
            HealthOutcome::Failed {
                class: ErrorClass::AwaitingApproval
            }
        );
        let failed = Ok(convened(store::SessionStatus::Failed, Some("all seats errored")));
        assert!(matches!(
            health_outcome(&failed),
            HealthOutcome::Failed { .. }
        ));
        let complete = Ok(convened(store::SessionStatus::Complete, None));
        assert_eq!(
            health_outcome(&complete),
            HealthOutcome::Produced {
                artifact: "council session"
            }
        );
    }

    #[tokio::test]
    async fn a_refusal_lands_in_the_health_table_as_a_failing_council() {
        use permagent::agent_health as health;
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        health::apply_schema(&pool).await.unwrap();
        let refused: Result<council::Convened, String> =
            Err(format!("{CODE_REFUSED}: ceiling $6.00 exceeded"));
        for _ in 0..3 {
            health::record(&pool, council::AGENT_ID, health_outcome(&refused)).await;
        }
        let rows = health::load_all(&pool).await;
        let view = health::build_view(
            council::AGENT_ID,
            &rows[council::AGENT_ID],
            health::LiveFacts {
                enabled: Some(true),
                paused: false,
            },
            chrono::Utc::now(),
        );
        assert_eq!(view.state, health::HealthState::Failing);
        assert_eq!(view.last_error_class.as_deref(), Some("over_budget"));
    }
}
