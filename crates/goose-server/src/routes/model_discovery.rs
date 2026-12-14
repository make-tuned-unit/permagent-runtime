//! Manual trigger for automatic model discovery: `POST /config/models/refresh`
//! runs one pass now (price table, then every configured provider's model list,
//! ignoring the 24 h staleness window) and answers with the per-provider
//! summary. The same pass the daemon runs daily (`crate::model_discovery`); the
//! two share a lock, so a manual call during a daily pass answers 409.

use crate::model_discovery::{run_pass, PassReport};
use crate::routes::errors::ErrorResponse;
use axum::{routing::post, Json, Router};

pub async fn refresh_models() -> Result<Json<PassReport>, ErrorResponse> {
    run_pass(true)
        .await
        .map(Json)
        .map_err(|_| ErrorResponse::conflict("a model discovery pass is already running"))
}

pub fn routes() -> Router {
    Router::new().route("/config/models/refresh", post(refresh_models))
}
