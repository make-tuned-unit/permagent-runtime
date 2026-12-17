//! The daemon half of the agent's `analytics_explain_change` tool.
//!
//! The tool lives in the goose crate, which cannot call this crate. The one
//! thing it needs from the daemon is "pull this project's analytics now", which
//! is exactly what the Grow panel's Refresh does. All pacing (stale after 15
//! minutes, once per five minutes per project, a bounded wait) is decided on
//! the goose side; this only performs the pull.

use permagent::analytics_explain::AnalyticsDrainService;
use permagent::projects::Project;
use sqlx::{Pool, Sqlite};

pub struct DaemonDrain;

#[async_trait::async_trait]
impl AnalyticsDrainService for DaemonDrain {
    async fn drain(&self, pool: Pool<Sqlite>, project: Project) -> Result<Option<usize>, String> {
        crate::analytics_drain::drain_now(&pool, &project).await
    }
}
