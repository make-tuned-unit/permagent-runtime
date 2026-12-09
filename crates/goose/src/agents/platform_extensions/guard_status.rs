//! Read-only daemon Guard service bridge. No scanner/scheduling capability.
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::tool_execution::ToolCallContext;
use async_trait::async_trait;
use rmcp::model::{
    CallToolResult, Content, Implementation, InitializeResult, JsonObject, ListToolsResult,
    ServerCapabilities, Tool, ToolAnnotations,
};
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;

pub const EXTENSION_NAME: &str = "guard_status";

#[async_trait]
pub trait GuardStatusService: Send + Sync {
    async fn status(&self) -> Result<serde_json::Value, String>;
    async fn probe(&self) -> Result<serde_json::Value, String>;
}

// One daemon service per process, like the scheduler bridge. Registration is
// inert; clients never probe at construction/startup. CLI processes without a
// registered daemon service fail closed. Tests inject their own service.
static SERVICE: OnceLock<Arc<dyn GuardStatusService>> = OnceLock::new();
pub fn register_service(service: Arc<dyn GuardStatusService>) -> bool {
    SERVICE.set(service).is_ok()
}

pub struct GuardStatusClient {
    info: InitializeResult,
    service: Option<Arc<dyn GuardStatusService>>,
    use_global: bool,
}
impl Default for GuardStatusClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GuardStatusClient {
    pub fn new() -> Self {
        let mut client = Self::with_service(None);
        client.use_global = true;
        client
    }
    fn with_service(service: Option<Arc<dyn GuardStatusService>>) -> Self {
        Self {
            info: InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
                .with_server_info(Implementation::new(EXTENSION_NAME, "1.0.0"))
                .with_instructions("Read Guard status or explicitly check configured dependencies; neither starts scans or calls models. Worker-engine pending is not scan-service health, and a ready check is not a completed scan. No rescan action."),
            service,
            use_global: false,
        }
    }
    pub fn get_tools() -> Vec<Tool> {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
        .as_object()
        .unwrap()
        .clone();
        vec![
            Tool::new(
                "guard_status".to_string(),
                "Read configured Guard daemon service status and last dependency observation. Does not run a check or a scan.".to_string(),
                schema.clone(),
            )
            .annotate(ToolAnnotations::from_raw(Some("Guard status".to_string()), Some(true), Some(false), Some(true), Some(false))),
            Tool::new(
                "guard_check_dependencies".to_string(),
                "Check configured Guard SSH/Docker/scanner dependencies with bounded subprocesses. No scan, model call, or local Docker startup. Returns observation timestamp; readiness is not scan completion.".to_string(),
                schema,
            ),
        ]
    }
    async fn dispatch(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
    ) -> Result<serde_json::Value, String> {
        if !matches!(name, "guard_status" | "guard_check_dependencies") {
            return Err("Unknown Guard read tool; no scan action is available".into());
        }
        if arguments.as_ref().is_some_and(|args| !args.is_empty()) {
            return Err(
                "Guard read tools accept no arguments; target comes from daemon configuration"
                    .into(),
            );
        }
        // Resolve at call time: clients created before daemon registration
        // must not retain a permanently unavailable snapshot. Injected tests
        // never consult the process-global service.
        let service = self
            .service
            .clone()
            .or_else(|| {
                if self.use_global {
                    SERVICE.get().cloned()
                } else {
                    None
                }
            })
            .ok_or("Guard daemon service unavailable in this process")?;
        match name {
            "guard_status" => service.status().await,
            _ => service.probe().await,
        }
    }
}
#[async_trait]
impl McpClientTrait for GuardStatusClient {
    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        Ok(ListToolsResult {
            tools: Self::get_tools(),
            next_cursor: None,
            meta: None,
        })
    }
    async fn call_tool(
        &self,
        _ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let result = tokio::select! {
            _ = cancel_token.cancelled() => Err("Guard dependency request cancelled".to_string()),
            result = self.dispatch(name, arguments) => result,
        };
        // A voice turn goes to a cloud model: no SSH target, no raw error text.
        let result = if crate::events::voice_origin::is_voice_turn(&_ctx.session_id) {
            result.map(|v| redact_for_voice(&v))
        } else {
            result
        };
        Ok(match result {
            Ok(value) => CallToolResult::success(vec![Content::text(value.to_string())]),
            Err(error) => CallToolResult::error(vec![Content::text(error)]),
        })
    }
}

/// Plain status plus a reason class; never the host, user or raw error text.
pub fn redact_for_voice(value: &serde_json::Value) -> serde_json::Value {
    let pre = value
        .get("dependency_preflight")
        .or_else(|| value.get("preflight"));
    let (checked, ready, error) = match pre {
        Some(p) if !p.is_null() => (
            p.get("checked_at").cloned(),
            p.get("dependencies_ready").and_then(|v| v.as_bool()),
            p.get("error")
                .and_then(|v| v.as_str())
                .map(str::to_ascii_lowercase),
        ),
        _ => (None, None, None),
    };
    let reason = match (ready, error.as_deref()) {
        (Some(true), _) => "ready",
        (None, _) => "not_checked",
        (Some(false), Some(e))
            if e.contains("ssh") || e.contains("connect") || e.contains("host") =>
        {
            "remote_unreachable"
        }
        (Some(false), Some(e)) if e.contains("docker") => "docker_unavailable",
        (Some(false), Some(e)) if e.contains("scanner") || e.contains("strix") => "scanner_missing",
        (Some(false), _) => "dependency_check_failed",
    };
    let enabled = value
        .get("service")
        .unwrap_or(value)
        .get("enabled")
        .cloned();
    serde_json::json!({
        "service_enabled": enabled,
        "dependencies_ready": ready,
        "reason": reason,
        "checked_at": checked,
        "note": "last observed dependencies, not continuous monitoring; not a completed scan",
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn voice_redaction_drops_target_and_raw_error() {
        let v = serde_json::json!({"enabled": true, "target": "root@10.0.0.7", "dependency_preflight":
            {"checked_at":"t","target":"root@10.0.0.7","dependencies_ready":false,"error":"ssh: connect to host 10.0.0.7 port 22: refused"}});
        let out = super::redact_for_voice(&v).to_string();
        assert!(!out.contains("10.0.0.7") && !out.contains("root") && !out.contains("refused"));
        assert!(out.contains("remote_unreachable"));
        assert!(
            super::redact_for_voice(&serde_json::json!({"dependency_preflight":null}))
                .to_string()
                .contains("not_checked")
        );
    }
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Fake {
        reads: AtomicUsize,
        probes: AtomicUsize,
    }
    #[async_trait]
    impl GuardStatusService for Fake {
        async fn status(&self) -> Result<serde_json::Value, String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({"dependency_preflight":null}))
        }
        async fn probe(&self) -> Result<serde_json::Value, String> {
            self.probes.fetch_add(1, Ordering::SeqCst);
            Ok(
                serde_json::json!({"checked_at":"2026-11-13T02:00:00Z","target":"configured-remote","dependencies_ready":true,"scan_started":false}),
            )
        }
    }
    #[tokio::test]
    async fn guard_read_bridge_is_inert_and_keeps_probe_explicit() {
        let service = Arc::new(Fake::default());
        let client = GuardStatusClient::with_service(Some(service.clone()));
        assert_eq!(service.probes.load(Ordering::SeqCst), 0);
        client.dispatch("guard_status", None).await.unwrap();
        assert_eq!(service.reads.load(Ordering::SeqCst), 1);
        assert_eq!(service.probes.load(Ordering::SeqCst), 0);
        let result = client
            .dispatch("guard_check_dependencies", None)
            .await
            .unwrap();
        assert_eq!(result["target"], "configured-remote");
        assert_eq!(result["scan_started"], false);
        assert_eq!(service.probes.load(Ordering::SeqCst), 1);
        assert!(client.dispatch("guard_request_rescan", None).await.is_err());
        assert!(client
            .dispatch(
                "guard_check_dependencies",
                Some(
                    serde_json::json!({"target":"other"})
                        .as_object()
                        .unwrap()
                        .clone()
                )
            )
            .await
            .is_err());
        assert_eq!(service.probes.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn guard_read_bridge_without_daemon_refuses() {
        let client = GuardStatusClient::with_service(None);
        assert!(client
            .dispatch("guard_status", None)
            .await
            .unwrap_err()
            .contains("unavailable"));
        assert!(client
            .dispatch("guard_check_dependencies", None)
            .await
            .is_err());
    }
}
