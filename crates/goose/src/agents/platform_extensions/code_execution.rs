use crate::agents::extension::PlatformExtensionContext;
use crate::agents::extension_manager::get_tool_owner;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::tool_execution::ToolCallContext;
use anyhow::Result;
use async_trait::async_trait;
use pctx_code_mode::{
    config::ToolDisclosure,
    descriptions::{tools as tool_descriptions, workflow::get_workflow_description},
    model::{CallbackConfig, ExecuteBashInput, ExecuteInput, GetFunctionDetailsInput},
    registry::CallbackFn,
    CodeMode,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, Content, Implementation, InitializeResult, JsonObject,
    ListToolsResult, ServerCapabilities, Tool as McpTool, ToolAnnotations,
};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{hash_map::DefaultHasher, HashMap};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

pub static EXTENSION_NAME: &str = "code_execution";
const MAX_NESTED_CALLBACKS_PER_SCRIPT: usize = 16;

pub struct CodeExecutionClient {
    info: InitializeResult,
    context: PlatformExtensionContext,
    disclosure: ToolDisclosure,
    state: RwLock<Option<CodeModeState>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct ToolGraphNode {
    /// Tool name in format "server/tool" (e.g., "developer/shell")
    tool: String,
    /// Brief description of what this call does (e.g., "list files in /src")
    description: String,
    /// Indices of nodes this depends on (empty if no dependencies)
    #[serde(default)]
    depends_on: Vec<usize>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ExecuteWithToolGraph {
    #[serde(flatten)]
    input: ExecuteInput,
    /// DAG of tool calls showing execution flow. Each node represents a tool call.
    /// Use depends_on to show data flow (e.g., node 1 uses output from node 0).
    #[serde(default)]
    tool_graph: Vec<ToolGraphNode>,
}

impl CodeExecutionClient {
    pub fn new(context: PlatformExtensionContext, disclosure: ToolDisclosure) -> Result<Self> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new(EXTENSION_NAME.to_string(), "1.0.0".to_string())
                    .with_title("Code Mode"),
            )
            .with_instructions(get_workflow_description(disclosure));

        Ok(Self {
            info,
            context,
            disclosure,
            state: RwLock::new(None),
        })
    }

    async fn load_callback_configs(&self, session_id: &str) -> Option<Vec<CallbackConfig>> {
        let manager = self
            .context
            .extension_manager
            .as_ref()
            .and_then(|w| w.upgrade())?;

        let tools = manager
            .get_prefixed_tools_excluding(session_id, EXTENSION_NAME)
            .await
            .ok()?;

        let mut cfgs = vec![];
        for tool in tools {
            let (name, namespace) = if let Some((prefix, tool_name)) = tool.name.split_once("__") {
                (tool_name.to_string(), Some(prefix.to_string()))
            } else if let Some(owner) = get_tool_owner(&tool) {
                (tool.name.to_string(), Some(owner))
            } else {
                (tool.name.to_string(), None)
            };

            cfgs.push(CallbackConfig {
                name,
                namespace,
                description: tool.description.as_ref().map(|d| {
                    format!(
                        "{d}\nReturns a guarded nested-call envelope. Check `status`; only `completed` is success. Read the tool's declared output under `result`."
                    )
                }),
                input_schema: Some(json!(tool.input_schema)),
                output_schema: Some(nested_tool_output_schema(
                    tool.output_schema.as_ref().map(|s| json!(s)),
                )),
            })
        }
        Some(cfgs)
    }

    /// Get the cached CodeMode, rebuilding if callback configs have changed
    async fn get_code_mode(&self, session_id: &str) -> Result<CodeMode, String> {
        let cfgs = self
            .load_callback_configs(session_id)
            .await
            .ok_or("Failed to load callback configs")?;
        let current_hash = CodeModeState::hash(&cfgs);

        // Use cache if no state change
        {
            let guard = self.state.read().await;
            if let Some(state) = guard.as_ref() {
                if state.hash == current_hash {
                    return Ok(state.code_mode.clone());
                }
            }
        }

        // Rebuild CodeMode & cache
        let mut guard = self.state.write().await;
        // Double-check after acquiring write lock
        if let Some(state) = guard.as_ref() {
            if state.hash == current_hash {
                return Ok(state.code_mode.clone());
            }
        }

        let state = CodeModeState::new(cfgs)?;
        let code_mode = state.code_mode.clone();
        *guard = Some(state);

        Ok(code_mode)
    }

    /// Build the guarded callbacks the killable worker invokes over IPC.
    fn build_callback_registry(
        &self,
        ctx: &ToolCallContext,
        code_mode: &CodeMode,
        execution_id: &str,
        cancellation_token: CancellationToken,
    ) -> Result<(HashMap<String, CallbackFn>, Arc<AtomicUsize>), String> {
        let executor = ctx
            .guarded_nested_executor()
            .ok_or("Guarded nested tool executor unavailable; Code Mode call refused")?;
        let parent_request_id = ctx
            .tool_call_request_id
            .clone()
            .ok_or("Parent tool request id unavailable; Code Mode call refused")?;
        if ctx.nested_execution_policy().is_none() {
            return Err(
                "Guarded nested execution policy unavailable; Code Mode call refused".into(),
            );
        }
        let calls_started = Arc::new(AtomicUsize::new(0));
        let nested_dispatches = Arc::new(AtomicUsize::new(0));
        let parent_step_id =
            crate::agents::platform_extensions::step_journal::current_step_id_for_session(
                &ctx.session_id,
            );
        let mut callbacks = HashMap::new();
        for cfg in code_mode.callbacks() {
            let full_name = format!(
                "{}{}",
                cfg.namespace
                    .clone()
                    .map(|n| format!("{n}__"))
                    .unwrap_or_default(),
                cfg.name
            );
            let callback = create_tool_callback(
                ctx,
                parent_request_id.clone(),
                execution_id.to_string(),
                full_name,
                executor.clone(),
                cancellation_token.clone(),
                calls_started.clone(),
                nested_dispatches.clone(),
                parent_step_id.clone(),
            );
            callbacks.insert(cfg.id(), callback);
        }

        Ok((callbacks, nested_dispatches))
    }

    /// Handle the list_functions tool call
    async fn handle_list_functions(&self, session_id: &str) -> Result<Vec<Content>, String> {
        let code_mode = self.get_code_mode(session_id).await?;
        let output = code_mode.list_functions();

        Ok(vec![Content::text(output.code)])
    }

    /// Handle the get_function_details tool call
    async fn handle_get_function_details(
        &self,
        session_id: &str,
        arguments: Option<JsonObject>,
    ) -> Result<Vec<Content>, String> {
        let input: GetFunctionDetailsInput = arguments
            .map(|args| serde_json::from_value(Value::Object(args)))
            .transpose()
            .map_err(|e| format!("Failed to parse arguments: {e}"))?
            .ok_or("Missing arguments for get_function_details")?;

        let code_mode = self.get_code_mode(session_id).await?;
        let output = code_mode.get_function_details(input);

        Ok(vec![Content::text(output.code)])
    }

    /// Handle the execute bash tool call
    async fn handle_execute_bash(
        &self,
        session_id: &str,
        arguments: Option<JsonObject>,
        cancellation_token: CancellationToken,
    ) -> Result<Vec<Content>, String> {
        let input: ExecuteBashInput = arguments
            .map(|args| serde_json::from_value(Value::Object(args)))
            .transpose()
            .map_err(|e| format!("Failed to parse arguments: {e}"))?
            .ok_or("Missing arguments for execute_bash")?;
        let command = input.command;
        let code_mode = self.get_code_mode(session_id).await?;

        let output = crate::agents::platform_extensions::code_mode_worker::execute_bash(
            command,
            code_mode.callbacks().to_vec(),
            self.disclosure,
            cancellation_token,
        )
        .await?;

        Ok(vec![Content::text(output)])
    }

    /// Handle the execute typescript tool call
    async fn handle_execute_typescript(
        &self,
        ctx: &ToolCallContext,
        execution_id: String,
        arguments: Option<JsonObject>,
        cancellation_token: CancellationToken,
    ) -> Result<Vec<Content>, String> {
        let args: ExecuteWithToolGraph = arguments
            .map(|args| serde_json::from_value(Value::Object(args)))
            .transpose()
            .map_err(|e| format!("Failed to parse arguments: {e}"))?
            .ok_or("Missing arguments for execute_typescript")?;

        let code_mode = self.get_code_mode(&ctx.session_id).await?;
        let execution_cancellation = cancellation_token.child_token();
        // The callback registry and nested tool work share this token. Ensure
        // dropping or timing out the worker also cancels any callback descendants.
        let _execution_cancellation_guard = execution_cancellation.clone().drop_guard();
        let (callbacks, nested_dispatches) = self.build_callback_registry(
            ctx,
            &code_mode,
            &execution_id,
            execution_cancellation.clone(),
        )?;
        let code = args.input.code.clone();
        let disclosure = self.disclosure;
        let output = crate::agents::platform_extensions::code_mode_worker::execute(
            code,
            code_mode.callbacks().to_vec(),
            disclosure,
            callbacks,
            nested_dispatches,
            cancellation_token,
            execution_cancellation,
        )
        .await?;

        Ok(vec![Content::text(output)])
    }
}

fn mark_code_mode_execution(mut result: CallToolResult, execution_id: &str) -> CallToolResult {
    result.structured_content = Some(json!({
        "kind": "permagent.code_mode_execution.v1",
        "execution_id": execution_id,
    }));
    result
}

#[allow(clippy::too_many_arguments)]
fn create_tool_callback(
    parent_context: &ToolCallContext,
    parent_request_id: String,
    execution_id: String,
    full_name: String,
    executor: Arc<dyn crate::agents::tool_execution::GuardedNestedToolExecutor>,
    parent_cancellation: CancellationToken,
    calls_started: Arc<AtomicUsize>,
    nested_dispatches: Arc<AtomicUsize>,
    parent_step_id: Option<String>,
) -> CallbackFn {
    let callback_execution_id = execution_id.clone();
    let parent_context = crate::agents::ToolCallContext::new(
        parent_context.session_id.clone(),
        parent_context.working_dir.clone(),
        parent_context.tool_call_request_id.clone(),
    )
    .with_nested_execution_id(execution_id)
    .with_model(parent_context.model.clone())
    .with_nested_execution(
        parent_context
            .goose_mode()
            .expect("guarded Code Mode context has a Goose mode"),
        parent_context.is_headless(),
        executor.clone(),
    )
    .with_headless_coding_coordinator(parent_context.is_headless_coding_coordinator());
    Arc::new(move |args: Option<Value>| {
        let parent_context = crate::agents::ToolCallContext::new(
            parent_context.session_id.clone(),
            parent_context.working_dir.clone(),
            parent_context.tool_call_request_id.clone(),
        )
        .with_nested_execution_id(callback_execution_id.clone())
        .with_model(parent_context.model.clone())
        .with_nested_execution(
            parent_context
                .goose_mode()
                .expect("guarded Code Mode context has a Goose mode"),
            parent_context.is_headless(),
            executor.clone(),
        )
        .with_headless_coding_coordinator(parent_context.is_headless_coding_coordinator());
        let parent_request_id = parent_request_id.clone();
        let full_name = full_name.clone();
        let executor = executor.clone();
        let cancellation = parent_cancellation.child_token();
        let calls_started = calls_started.clone();
        let nested_dispatches = nested_dispatches.clone();
        let parent_step_id = parent_step_id.clone();
        let scope_step_id = parent_step_id.clone();
        let callback_future = async move {
            // If the worker aborts this callback future, cancel nested work that
            // the guarded executor may have spawned using the same token.
            let _callback_cancellation_guard = cancellation.clone().drop_guard();
            let call_number = calls_started.fetch_add(1, Ordering::Relaxed) + 1;
            let request_id = format!("{parent_request_id}.nested.{call_number}");
            if call_number > MAX_NESTED_CALLBACKS_PER_SCRIPT {
                record_nested_tool_receipt(
                    &parent_request_id,
                    &request_id,
                    &full_name,
                    "blocked_limit",
                    parent_step_id.as_deref(),
                );
                return Ok(serde_json::json!({
                    "status": "blocked",
                    "tool": full_name,
                    "request_id": request_id,
                    "reason": format!("Code Mode callback limit of {MAX_NESTED_CALLBACKS_PER_SCRIPT} reached"),
                }));
            }
            if cancellation.is_cancelled() {
                record_nested_tool_receipt(
                    &parent_request_id,
                    &request_id,
                    &full_name,
                    "cancelled_before_dispatch",
                    parent_step_id.as_deref(),
                );
                return Ok(serde_json::json!({
                    "status": "blocked",
                    "tool": full_name,
                    "request_id": request_id,
                    "reason": "parent execution was cancelled",
                }));
            }
            let tool_call = {
                let mut params = CallToolRequestParams::new(full_name.clone());
                if let Some(args) = args.and_then(|v| v.as_object().cloned()) {
                    params = params.with_arguments(args);
                }
                params
            };
            nested_dispatches.fetch_add(1, Ordering::Relaxed);
            let outcome = executor
                .execute_nested(
                    &parent_context,
                    tool_call,
                    request_id.clone(),
                    cancellation.clone(),
                )
                .await;
            match outcome {
                Ok(value) => {
                    let status = value
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("completed");
                    record_nested_tool_receipt(
                        &parent_request_id,
                        &request_id,
                        &full_name,
                        status,
                        parent_step_id.as_deref(),
                    );
                    Ok(value)
                }
                Err(error) => {
                    record_nested_tool_receipt(
                        &parent_request_id,
                        &request_id,
                        &full_name,
                        "failed",
                        parent_step_id.as_deref(),
                    );
                    Err(error)
                }
            }
        };
        let future: Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> =
            if let Some(step_id) = scope_step_id {
                Box::pin(async move {
                    crate::agents::platform_extensions::step_journal::in_step_id(
                        &step_id,
                        callback_future,
                    )
                    .await
                })
            } else {
                Box::pin(callback_future)
            };
        future
    })
}

fn nested_tool_output_schema(original: Option<Value>) -> Value {
    let definitions = original
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|schema| schema.get("$defs"))
        .cloned();
    let mut envelope = json!({
        "type": "object",
        "properties": {
            "status": {
                "type": "string",
                "enum": ["completed", "error", "blocked", "cancelled_effect_unknown"]
            },
            "tool": { "type": "string" },
            "request_id": { "type": "string" },
            "result": original.unwrap_or_else(|| json!({})),
            "is_error": { "type": "boolean" },
            "reason": { "type": "string" }
        },
        "required": ["status", "tool", "request_id"],
        "additionalProperties": false
    });
    if let Some(definitions) = definitions {
        envelope["$defs"] = definitions;
    }
    envelope
}

fn record_nested_tool_receipt(
    parent_request_id: &str,
    request_id: &str,
    tool: &str,
    status: &str,
    parent_step_id: Option<&str>,
) {
    tracing::info!(
        target: "permagent.nested_tool_receipt",
        parent_request_id,
        nested_request_id = request_id,
        tool,
        status,
        parent_step_id,
        "nested tool execution receipt"
    );
}

impl CodeExecutionClient {
    /// The static tool list for one disclosure mode — `list_tools` is exactly
    /// this for `self.disclosure`, so every branch's tools are enumerable
    /// without a constructed client.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn tools_for_disclosure(disclosure: &ToolDisclosure) -> Vec<McpTool> {
        fn schema<T: JsonSchema>() -> JsonObject {
            serde_json::to_value(schema_for!(T))
                .map(|v| v.as_object().unwrap().clone())
                .expect("valid schema")
        }

        // Empty schema for list_functions (no parameters)
        let empty_schema: JsonObject = serde_json::from_value(json!({
            "type": "object",
            "properties": {},
            "required": []
        }))
        .expect("valid schema");

        match disclosure {
            ToolDisclosure::Catalog => {
                vec![
                    McpTool::new(
                        "list_functions".to_string(),
                        tool_descriptions::LIST_FUNCTIONS.to_string(),
                        empty_schema,
                    )
                    .annotate(ToolAnnotations::from_raw(
                        Some("List functions".to_string()),
                        Some(true),
                        Some(false),
                        Some(true),
                        Some(false),
                    )),
                    McpTool::new(
                        "get_function_details".to_string(),
                        tool_descriptions::GET_FUNCTION_DETAILS.to_string(),
                        schema::<GetFunctionDetailsInput>(),
                    )
                    .annotate(ToolAnnotations::from_raw(
                        Some("Get function details".to_string()),
                        Some(true),
                        Some(false),
                        Some(true),
                        Some(false),
                    )),
                    McpTool::new(
                        "execute_typescript".to_string(),
                        tool_descriptions::EXECUTE_TYPESCRIPT_CATALOG.to_string(),
                        schema::<ExecuteWithToolGraph>(),
                    )
                    .annotate(ToolAnnotations::from_raw(
                        Some("Execute TypeScript".to_string()),
                        Some(false),
                        Some(true),
                        Some(false),
                        Some(true),
                    )),
                ]
            }
            ToolDisclosure::Filesystem => {
                vec![
                    McpTool::new(
                        "execute_bash".to_string(),
                        tool_descriptions::EXECUTE_BASH.to_string(),
                        schema::<ExecuteBashInput>(),
                    )
                    .annotate(ToolAnnotations::from_raw(
                        Some("Execute Bash".to_string()),
                        Some(false),
                        Some(true),
                        Some(false),
                        Some(true),
                    )),
                    McpTool::new(
                        "execute_typescript".to_string(),
                        tool_descriptions::EXECUTE_TYPESCRIPT_FILESYSTEM.to_string(),
                        schema::<ExecuteWithToolGraph>(),
                    )
                    .annotate(ToolAnnotations::from_raw(
                        Some("Execute TypeScript".to_string()),
                        Some(false),
                        Some(true),
                        Some(false),
                        Some(true),
                    )),
                ]
            }
            ToolDisclosure::Sidecar => {
                vec![McpTool::new(
                    "execute_typescript".to_string(),
                    tool_descriptions::EXECUTE_TYPESCRIPT_SIDECAR.to_string(),
                    schema::<ExecuteWithToolGraph>(),
                )
                .annotate(ToolAnnotations::from_raw(
                    Some("Execute TypeScript".to_string()),
                    Some(false),
                    Some(true),
                    Some(false),
                    Some(true),
                ))]
            }
        }
    }

    /// The full tool SUPERSET across every disclosure mode, deduplicated by
    /// name in first-seen order. `list_tools` is `tools_for_disclosure` for the
    /// configured mode, so a tool added to ANY branch lands here automatically
    /// — the drift-proof inventory for the self-knowledge completeness guard:
    /// add a tool to a branch and CI fails until the registry `description`
    /// names it. (That guard is its only consumer, hence the test-only allow.)
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn all_possible_tools() -> Vec<McpTool> {
        let mut seen = std::collections::HashSet::new();
        [
            ToolDisclosure::Catalog,
            ToolDisclosure::Filesystem,
            ToolDisclosure::Sidecar,
        ]
        .iter()
        .flat_map(Self::tools_for_disclosure)
        .filter(|t| seen.insert(t.name.to_string()))
        .collect()
    }
}

#[async_trait]
impl McpClientTrait for CodeExecutionClient {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancellation_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        Ok(ListToolsResult {
            meta: None,
            next_cursor: None,
            tools: Self::tools_for_disclosure(&self.disclosure),
        })
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancellation_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let session_id = &ctx.session_id;
        let (result, execution_id) = match name {
            "list_functions" => (self.handle_list_functions(session_id).await, None),
            "get_function_details" => (
                self.handle_get_function_details(session_id, arguments)
                    .await,
                None,
            ),
            "execute_bash" => (
                self.handle_execute_bash(session_id, arguments, cancellation_token)
                    .await,
                None,
            ),
            "execute_typescript" => {
                let execution_id = uuid::Uuid::new_v4().to_string();
                let result = self
                    .handle_execute_typescript(
                        ctx,
                        execution_id.clone(),
                        arguments,
                        cancellation_token,
                    )
                    .await;
                (result, Some(execution_id))
            }
            _ => (Err(format!("Unknown tool: {name}")), None),
        };

        let mut output = match result {
            Ok(content) => CallToolResult::success(content),
            Err(error) => CallToolResult::error(vec![Content::text(format!("Error: {error}"))]),
        };
        if let Some(execution_id) = execution_id {
            output = mark_code_mode_execution(output, &execution_id);
        }
        Ok(output)
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }

    async fn get_moim(&self, session_id: &str) -> Option<String> {
        let code_mode = self.get_code_mode(session_id).await.ok()?;

        let disclosure_style_moim = match self.disclosure {
            ToolDisclosure::Catalog => {
                let functions = code_mode.list_functions().functions;
                let sandbox_only: Vec<_> = functions
                    .iter()
                    .filter(|f| !crate::agents::extension_manager::is_first_class_extension(&f.namespace))
                    .map(|f| format!("{}.{}", f.namespace, f.name))
                    .collect();
                let mut msg = String::new();
                if !sandbox_only.is_empty() {
                    msg.push_str(&format!(
                        "Additional functions available ONLY via execute_typescript (do NOT call these as direct tool calls): {}",
                        sandbox_only.join(", ")
                    ));
                }
                msg.push_str("\n\n                Use the list_functions & get_function_details tools to see tool signatures and input/output types before calling execute_typescript.");
                msg
            }
            ToolDisclosure::Filesystem => {
                let available_filepaths: Vec<_> = code_mode
                    .virtual_fs().keys().map(String::from).collect();
                format!("Use execute_bash to search and read the tool signatures and input/output types before calling execute_typescript. The available files are: {}", available_filepaths.join(", "))
            },
            ToolDisclosure::Sidecar => "Prioritize calling tools with the execute_typescript tool, especially when multiple tools can be called in one script.".into(),
        };

        Some(format!(
            indoc::indoc! {r#"
                Batch operations into one execute_typescript call when they are independent or form a predictable chain, and no new model judgment is needed between them.
                - Independent calls may run together when their outcomes do not affect each other.
                - A deterministic chain may use an earlier result as input to a later call in the same script.
                - If a result is ambiguous, changes the plan, or requires a conditional decision or approval, stop the script, inspect the result, and decide what to do next.
                Nested tool callbacks return an envelope with `status`, `tool`, and `request_id`; completed and MCP-error calls include the tool's declared value under `result`. Inspect `status` before consuming `result`.

                {}
            "#},
            disclosure_style_moim
        ))
    }
}

pub fn get_tool_disclosure() -> ToolDisclosure {
    let config = crate::config::Config::global();
    let tool_disclosure_str: String = config
        .get_param("CODE_MODE_TOOL_DISCLOSURE")
        .unwrap_or_else(|_| "catalog".to_string());
    serde_json::from_value(serde_json::json!(tool_disclosure_str)).unwrap_or_default()
}

struct CodeModeState {
    code_mode: CodeMode,
    hash: u64,
}

impl CodeModeState {
    fn new(cfgs: Vec<CallbackConfig>) -> Result<Self, String> {
        let hash = Self::hash(&cfgs);

        let code_mode = CodeMode::default()
            .with_callbacks(&cfgs)
            .map_err(|e| format!("failed adding callback configs to CodeMode: {e}"))?;

        Ok(Self { code_mode, hash })
    }

    /// Compute order-independent hash of callback configs
    fn hash(cfgs: &[CallbackConfig]) -> u64 {
        let mut cfg_strings: Vec<_> = cfgs
            .iter()
            .filter_map(|c| serde_json::to_string(c).ok())
            .collect();
        cfg_strings.sort();

        let mut hasher = DefaultHasher::new();
        for s in cfg_strings {
            s.hash(&mut hasher);
        }
        hasher.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_scope_is_host_attached_to_success_and_error_results() {
        let success = mark_code_mode_execution(CallToolResult::success(vec![]), "scope-success");
        let error = mark_code_mode_execution(
            CallToolResult::error(vec![Content::text("failed")]),
            "scope-error",
        );
        for (result, expected) in [(&success, "scope-success"), (&error, "scope-error")] {
            assert_eq!(
                result
                    .structured_content
                    .as_ref()
                    .and_then(|value| value.get("kind"))
                    .and_then(Value::as_str),
                Some("permagent.code_mode_execution.v1")
            );
            assert_eq!(
                result
                    .structured_content
                    .as_ref()
                    .and_then(|value| value.get("execution_id"))
                    .and_then(Value::as_str),
                Some(expected)
            );
        }
    }
    use crate::config::GooseMode;

    struct CountingNestedExecutor {
        calls: std::sync::atomic::AtomicUsize,
        request_ids: std::sync::Mutex<Vec<String>>,
        observations: std::sync::Mutex<Vec<NestedObservation>>,
    }

    struct NestedObservation {
        session_id: String,
        working_dir: Option<std::path::PathBuf>,
        parent_request_id: Option<String>,
        model: Option<String>,
        mode: Option<crate::config::GooseMode>,
        execution_step_id: Option<String>,
    }

    #[async_trait]
    impl crate::agents::tool_execution::GuardedNestedToolExecutor for CountingNestedExecutor {
        async fn execute_nested(
            &self,
            parent: &ToolCallContext,
            _tool_call: CallToolRequestParams,
            request_id: String,
            _cancellation_token: CancellationToken,
        ) -> Result<Value, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.request_ids.lock().unwrap().push(request_id);
            self.observations.lock().unwrap().push(NestedObservation {
                session_id: parent.session_id.clone(),
                working_dir: parent.working_dir.clone(),
                parent_request_id: parent.tool_call_request_id.clone(),
                model: parent.model.clone(),
                mode: parent.goose_mode(),
                execution_step_id:
                    crate::agents::platform_extensions::step_journal::current_step_id_for_session(
                        &parent.session_id,
                    ),
            });
            Ok(json!({"status": "completed"}))
        }
    }

    #[test]
    fn execute_bash_is_annotated_as_mutating() {
        let tool = CodeExecutionClient::tools_for_disclosure(&ToolDisclosure::Filesystem)
            .into_iter()
            .find(|tool| tool.name == "execute_bash")
            .expect("filesystem disclosure includes execute_bash");
        let annotations = tool.annotations.expect("execute_bash is annotated");

        assert_eq!(annotations.title.as_deref(), Some("Execute Bash"));
        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.destructive_hint, Some(true));
        assert_eq!(annotations.idempotent_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(true));
    }

    #[tokio::test]
    async fn nested_callback_limit_is_shared_and_request_ids_are_unique() {
        let executor = Arc::new(CountingNestedExecutor {
            calls: AtomicUsize::new(0),
            request_ids: std::sync::Mutex::new(Vec::new()),
            observations: std::sync::Mutex::new(Vec::new()),
        });
        let context = ToolCallContext::new(
            "session-inherited".into(),
            Some(std::path::PathBuf::from("/tmp/nested-inherited")),
            Some("parent".into()),
        )
        .with_model(Some("model-inherited".into()))
        .with_nested_execution(GooseMode::Auto, false, executor.clone());
        let shared_limit = Arc::new(AtomicUsize::new(0));
        let nested_dispatches = Arc::new(AtomicUsize::new(0));
        let (callback_a, callback_b) =
            crate::agents::platform_extensions::step_journal::in_step_id(
                "step-callback-crossing",
                async {
                    let parent_step_id = crate::agents::platform_extensions::step_journal::
                        current_step_id_for_session("session-inherited")
                    .unwrap();
                    (
                        create_tool_callback(
                            &context,
                            "parent".into(),
                            "scope-a".into(),
                            "alpha/tool".into(),
                            executor.clone(),
                            CancellationToken::new(),
                            shared_limit.clone(),
                            nested_dispatches.clone(),
                            Some(parent_step_id.clone()),
                        ),
                        create_tool_callback(
                            &context,
                            "parent".into(),
                            "scope-b".into(),
                            "beta/tool".into(),
                            executor.clone(),
                            CancellationToken::new(),
                            shared_limit,
                            nested_dispatches,
                            Some(parent_step_id),
                        ),
                    )
                },
            )
            .await;

        let calls = (0..MAX_NESTED_CALLBACKS_PER_SCRIPT + 4)
            .map(|index| {
                let callback = if index % 2 == 0 {
                    callback_a.clone()
                } else {
                    callback_b.clone()
                };
                callback(Some(json!({})))
            })
            .collect::<Vec<_>>();
        let results = futures::future::join_all(calls)
            .await
            .into_iter()
            .map(|result| result.unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            executor.calls.load(Ordering::Relaxed),
            MAX_NESTED_CALLBACKS_PER_SCRIPT
        );
        assert_eq!(
            results
                .iter()
                .filter(|result| result["status"] == "blocked")
                .count(),
            4
        );
        let observations = executor.observations.lock().unwrap();
        assert_eq!(observations.len(), MAX_NESTED_CALLBACKS_PER_SCRIPT);
        assert!(observations.iter().all(|observation| {
            observation.session_id == "session-inherited"
                && observation.working_dir.as_deref()
                    == Some(std::path::Path::new("/tmp/nested-inherited"))
                && observation.parent_request_id.as_deref() == Some("parent")
                && observation.model.as_deref() == Some("model-inherited")
                && observation.mode == Some(GooseMode::Auto)
                && observation.execution_step_id.as_deref() == Some("step-callback-crossing")
        }));
        assert_eq!(
            crate::agents::platform_extensions::step_journal::current_step_id_for_session(
                "session-inherited"
            ),
            None,
            "the test caller scope must have ended before callback invocation"
        );
        let mut request_ids = executor.request_ids.lock().unwrap().clone();
        request_ids.sort();
        let mut expected_request_ids = (1..=MAX_NESTED_CALLBACKS_PER_SCRIPT)
            .map(|n| format!("parent.nested.{n}"))
            .collect::<Vec<_>>();
        expected_request_ids.sort();
        assert_eq!(request_ids, expected_request_ids);
    }

    #[test]
    fn function_details_schema_matches_nested_runtime_envelope() {
        let declared_tool_output = json!({
            "type": "object",
            "properties": { "ok": { "type": "boolean" } },
            "required": ["ok"]
        });
        let state = CodeModeState::new(vec![CallbackConfig {
            name: "read".into(),
            namespace: Some("sample".into()),
            description: Some("test tool".into()),
            input_schema: Some(json!({"type": "object"})),
            output_schema: Some(nested_tool_output_schema(Some(
                declared_tool_output.clone(),
            ))),
        }])
        .unwrap();
        let details = state
            .code_mode
            .get_function_details(GetFunctionDetailsInput {
                functions: vec![pctx_code_mode::model::FunctionId {
                    mod_name: "Sample".into(),
                    fn_name: "read".into(),
                }],
            });
        assert!(details.code.contains("status"), "{}", details.code);
        assert!(details.code.contains("result"), "{}", details.code);
        assert!(details.code.contains("ok"), "{}", details.code);

        let runtime = crate::agents::tool_execution::nested_result_value(
            "sample__read",
            "parent.nested.1",
            CallToolResult::success(vec![Content::text(r#"{"ok":true}"#)]),
        );
        assert_eq!(runtime["status"], "completed");
        assert_eq!(runtime["result"]["ok"], true);
        assert_eq!(runtime["request_id"], "parent.nested.1");
    }
}
