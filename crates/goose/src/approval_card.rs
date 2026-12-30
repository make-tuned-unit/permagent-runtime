//! The Decision Inbox card of a tool call that waits for the owner's yes.
//!
//! The answer goes to a waiter in this process, so a card is worth something
//! only as long as its turn waits. When the wait ends without an answer (Stop,
//! a deleted chat, a crash), the card ends with it.

use crate::decisions::{create_decision_with_id, supersede_decision, NewDecision};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use uuid::Uuid;

const WAIT_ENDED: &str = "The chat no longer waits for this answer.";
const PROCESS_GONE: &str = "Permagent was restarted, so nothing waits for this answer any more.";

/// The process a card's answer goes to. The start time tells it from a later
/// process that got the same number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitingProcess {
    pub pid: u32,
    pub started: u64,
}

impl WaitingProcess {
    /// `None` where this system does not say when a process started.
    pub fn this_one() -> Option<Self> {
        let pid = std::process::id();
        started_at(pid).map(|started| Self { pid, started })
    }

    fn is_alive(&self) -> bool {
        started_at(self.pid) == Some(self.started)
    }
}

/// When the process with this number started, in the system's own unit.
#[cfg(target_os = "macos")]
fn started_at(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is a `proc_bsdinfo`, which PROC_PIDTBSDINFO fills, and
    // `size` is its size. All zeroes are a valid value of it.
    let info = unsafe {
        let filled = libc::proc_pidinfo(
            libc::c_int::try_from(pid).ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        if filled != size {
            return None;
        }
        info.assume_init()
    };
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// When the process with this number started, in the system's own unit.
#[cfg(target_os = "linux")]
fn started_at(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name in parentheses can hold spaces; the start time is field 22.
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn started_at(_pid: u32) -> Option<u64> {
    None
}

/// Closes its card when it is dropped, unless the answer came.
pub(crate) struct ApprovalCard {
    id: String,
    pool: Pool<Sqlite>,
    answered: bool,
}

impl ApprovalCard {
    /// File the card. In a task of its own, which holds the guard from before
    /// the insert: when the caller is dropped at this `await`, the insert still
    /// ends, and then the card closes.
    pub(crate) async fn file(pool: &Pool<Sqlite>, request: NewDecision) -> Result<Self, String> {
        let card = Self {
            id: Uuid::now_v7().to_string(),
            pool: pool.clone(),
            answered: false,
        };
        let filed = tokio::spawn(async move {
            create_decision_with_id(&card.pool, card.id.clone(), request).await?;
            Ok::<_, String>(card)
        });
        filed.await.map_err(|e| e.to_string())?
    }

    /// The waiter has its answer; whoever gave it settles the card.
    pub(crate) fn answered(mut self) {
        self.answered = true;
    }
}

impl Drop for ApprovalCard {
    fn drop(&mut self) {
        if self.answered {
            return;
        }
        // Without a runtime the process is ending: see `close_orphaned`.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (id, pool) = (std::mem::take(&mut self.id), self.pool.clone());
        runtime.spawn(async move {
            // Changes an open card only: an answer that came first stays.
            if let Err(e) = supersede_decision(&pool, &id, WAIT_ENDED).await {
                tracing::warn!("Failed to close approval card {id} after its wait: {e}");
            }
        });
    }
}

/// Close the open approval cards that no living process waits for. For the
/// start of the daemon; the cards of a second one that runs stay open.
/// Returns how many were closed.
pub async fn close_orphaned(pool: &Pool<Sqlite>) -> Result<usize, String> {
    let open: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, payload_json FROM decisions WHERE kind = 'tool_approval' AND status = 'open'",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut closed = 0;
    for (id, payload) in open {
        let waits = serde_json::from_str::<serde_json::Value>(&payload)
            .ok()
            .and_then(|mut payload| payload.get_mut("waiting_process").map(|p| p.take()))
            .and_then(|process| serde_json::from_value::<WaitingProcess>(process).ok())
            .is_some_and(|process| process.is_alive());
        if !waits && supersede_decision(pool, &id, PROCESS_GONE).await? {
            closed += 1;
        }
    }
    Ok(closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decisions::get_decision;
    use crate::session::SessionManager;

    fn request(process: Option<WaitingProcess>) -> NewDecision {
        let mut payload = serde_json::json!({
            "session_id": "chat",
            "request_id": "call",
            "tool_name": "write_file",
        });
        if let Some(process) = process {
            payload["waiting_process"] = serde_json::to_value(process).unwrap();
        }
        NewDecision {
            kind: "tool_approval".to_string(),
            headline: Some("Approve tool call: write_file".to_string()),
            detail: Some("fixture".to_string()),
            payload,
            ..Default::default()
        }
    }

    async fn pool(root: &tempfile::TempDir) -> Pool<Sqlite> {
        let sessions = SessionManager::new(root.path().to_path_buf());
        sessions.pool_clone().await.expect("pool")
    }

    async fn status(pool: &Pool<Sqlite>, id: &str) -> (String, Option<String>) {
        let card = get_decision(pool, id).await.unwrap().expect("the card");
        assert_eq!(card.kind, "tool_approval", "stored as malformed");
        (card.status, card.answer_note)
    }

    #[tokio::test]
    async fn at_start_only_the_cards_of_a_living_process_stay() {
        let root = tempfile::tempdir().unwrap();
        let pool = pool(&root).await;
        let this = WaitingProcess::this_one().expect("this system names a start time");
        let reused = WaitingProcess {
            started: this.started - 1,
            ..this.clone()
        };
        let mut ids = Vec::new();
        for process in [Some(this), Some(reused), None] {
            let id = Uuid::now_v7().to_string();
            create_decision_with_id(&pool, id.clone(), request(process))
                .await
                .unwrap();
            ids.push(id);
        }

        assert_eq!(close_orphaned(&pool).await.unwrap(), 2);

        assert_eq!(status(&pool, &ids[0]).await.0, "open");
        for id in &ids[1..] {
            let closed = ("superseded".to_string(), Some(PROCESS_GONE.to_string()));
            assert_eq!(status(&pool, id).await, closed);
        }
    }

    #[tokio::test]
    async fn a_card_closes_with_its_wait_and_not_after_an_answer() {
        let root = tempfile::tempdir().unwrap();
        let pool = pool(&root).await;

        let answered = ApprovalCard::file(&pool, request(None)).await.unwrap();
        let answered_id = answered.id.clone();
        answered.answered();

        let left = ApprovalCard::file(&pool, request(None)).await.unwrap();
        let left_id = left.id.clone();
        drop(left);

        // The close is a task of its own and tells nobody: look until it ran.
        let closed = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let now = status(&pool, &left_id).await;
                if now.0 != "open" {
                    return now;
                }
                tokio::task::yield_now().await;
            }
        });
        let closed = closed.await.expect("the card stayed open");
        assert_eq!(closed.0, "superseded");
        assert_eq!(closed.1.as_deref(), Some(WAIT_ENDED));
        assert_eq!(status(&pool, &answered_id).await.0, "open");
    }
}
