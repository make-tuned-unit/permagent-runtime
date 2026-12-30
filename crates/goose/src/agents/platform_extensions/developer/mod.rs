pub mod edit;
pub mod issue_observable;
mod passive_files;
mod revisions;
pub mod search;
pub mod shell;
pub mod shell_call_log;
pub mod tree;
pub mod verify;

use crate::agents::extension::PlatformExtensionContext;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::ToolCallContext;
use anyhow::Result;
use async_trait::async_trait;
use edit::{EditTools, FileEditParams, FileReadParams, FileWriteParams};
use indoc::indoc;
use rmcp::model::{
    CallToolResult, Content, Implementation, InitializeResult, JsonObject, ListToolsResult,
    ServerCapabilities, Tool, ToolAnnotations,
};
use schemars::{schema_for, JsonSchema};
use search::{SearchParams, SearchTool};
use serde_json::Value;
use shell::{shell_display_name, ShellOutput, ShellParams, ShellTool};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tree::{TreeParams, TreeTool};
use verify::{VerifyParams, VerifyTool};

pub static EXTENSION_NAME: &str = "developer";

pub struct DeveloperClient {
    info: InitializeResult,
    manager: Arc<crate::session::SessionManager>,
    goal_session: bool,
    shell_tool: Arc<ShellTool>,
    tree_tool: Arc<TreeTool>,
    search_tool: Arc<SearchTool>,
    verify_tool: Arc<VerifyTool>,
}

fn developer_instructions() -> &'static str {
    if cfg!(windows) {
        indoc! {"
            Use the developer extension to build software and operate a terminal.

            Make sure to use the tools *efficiently* - reading all the content you need in as few
            iterations as possible and then making the requested edits or running commands. You are
            responsible for managing your context window, and to minimize unnecessary turns which
            cost the user money.

            For editing software, prefer the flow of using tree to understand the codebase structure
            and file sizes. When you need to search, use the search tool - it returns summarized,
            token-efficient matches grouped by file and respects .gitignore. Then use read to gather
            the context you need, always reading before editing. Use write and edit to efficiently
            make changes. Test and verify as appropriate.
        "}
    } else {
        indoc! {"
            Use the developer extension to build software and operate a terminal.

            Make sure to use the tools *efficiently* - reading all the content you need in as few
            iterations as possible and then making the requested edits or running commands. You are
            responsible for managing your context window, and to minimize unnecessary turns which
            cost the user money.

            For editing software, prefer the flow of using tree to understand the codebase structure
            and file sizes. When you need to search, use the search tool - it returns summarized,
            token-efficient matches grouped by file and respects .gitignore (drop to rg via shell for
            raw matches). Then use read to gather the context you need, always reading before
            editing. Use write and edit to efficiently make changes. Test and verify as appropriate.
        "}
    }
}

impl DeveloperClient {
    pub fn new(context: PlatformExtensionContext) -> Result<Self> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(EXTENSION_NAME, "1.0.0").with_title("Developer"))
            .with_instructions(developer_instructions());

        Ok(Self {
            manager: Arc::clone(&context.session_manager),
            goal_session: context
                .session
                .as_ref()
                .and_then(|session| crate::session::goal_id(&session.extension_data))
                .is_some(),
            info,
            shell_tool: Arc::new(ShellTool::new()?),
            tree_tool: Arc::new(TreeTool::new()),
            search_tool: Arc::new(SearchTool::new()),
            verify_tool: Arc::new(VerifyTool::with_session_manager(Arc::clone(
                &context.session_manager,
            ))),
        })
    }

    fn schema<T: JsonSchema>() -> JsonObject {
        serde_json::to_value(schema_for!(T))
            .expect("schema serialization should succeed")
            .as_object()
            .expect("schema should serialize to an object")
            .clone()
    }

    pub fn parse_args<T: serde::de::DeserializeOwned>(
        arguments: Option<JsonObject>,
    ) -> Result<T, String> {
        let value = arguments
            .map(Value::Object)
            .ok_or_else(|| "Missing arguments".to_string())?;
        serde_json::from_value(value).map_err(|e| format!("Failed to parse arguments: {e}"))
    }

    pub(crate) fn get_tools() -> Vec<Tool> {
        vec![
            Tool::new(
                "read".to_string(),
                "Read a file as text. Optional `start_line`/`end_line` (1-based, inclusive) page through large files; an unpaged read is capped with a truncation notice. Refuses directories and an empty path. A binary file gets a short notice instead of raw bytes.".to_string(),
                Self::schema::<FileReadParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Read".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "write".to_string(),
                "Create a new file or overwrite an existing file. Creates parent directories if needed. If the file changed since your last read, reread it and merge those changes before retrying. The written file is read back and verified against the intended content before success is reported.".to_string(),
                Self::schema::<FileWriteParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Write".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(false),
            )),
            Tool::new(
                "edit".to_string(),
                "Edit a file by replacing `before` with `after` (use an empty `after` to delete). Use unique exact text. Whitespace and indentation differences are tolerated unless the file changed since your last read. Reread changed files before retrying a fuzzy edit. Ambiguous matches fail. If the search text is absent and the replacement is already present, the edit can succeed as a no-op. For supported languages, an edit that would introduce a new syntax error is rejected and the file left unchanged.".to_string(),
                Self::schema::<FileEditParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Edit".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(false),
            )),
            Tool::new(
                "shell".to_string(),
                format!(
                    "Execute a shell command in the current dir. Commands run under `{shell}` \
                     (set GOOSE_SHELL to override) - write command strings in that shell's \
                     syntax. Returns an object with stdout and stderr as separate fields. The \
                     output of each stream is limited to up to 2000 lines, and longer outputs \
                     will be saved to a temporary file whose path is returned so the rest can \
                     be read. Each command runs in a fresh process: `cd` does not persist \
                     between calls.",
                    shell = shell_display_name(),
                ),
                Self::schema::<ShellParams>(),
            )
            .with_output_schema::<ShellOutput>()
            .annotate(ToolAnnotations::from_raw(
                Some("Shell".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(true),
            )),
            Tool::new(
                "tree".to_string(),
                "List a directory tree with line counts. Traversal respects .gitignore rules \
                 and always skips .git/node_modules/target-style directories. Defaults to the \
                 working directory (path empty or \"/\"); tree lists only under the workspace \
                 root to keep output small - use shell or read_file for other paths. Output is capped (default depth 4, up to 400 entries) with a trailing \
                 truncation note - pass depth/limit or a subpath for more."
                    .to_string(),
                Self::schema::<TreeParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Tree".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "search".to_string(),
                "Search file contents by regex and get a SUMMARIZED result instead of every raw match: hits grouped by file, a per-file match count, the top matches per file (line number + a whitespace-collapsed context line), capped across files, with a trailing count of whatever was omitted. Broad queries stay token-cheap. Respects .gitignore. A zero-match result probes case-insensitive, literal, and unfiltered variants and suggests concrete retries. Prefer this for exploring a codebase; drop to `rg` via the shell tool only when you need every raw match. Params: pattern (regex, required); path (dir/file, default working dir; several paths separated by spaces, e.g. \"src docs\", when each exists - a path that exists as written is never split); glob (e.g. \"*.rs\"); file_type (ripgrep type, e.g. \"rust\"); max_per_file (default 5); max_files (default 20).".to_string(),
                Self::schema::<SearchParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Search".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "verify".to_string(),
                "Run this project's checks and get a structured PASS/FAIL. Auto-detection is change-scoped: documentation-only changes run deterministic `git diff --check` without a Rust build; narrow Rust changes run impacted Cargo package/target checks; a workspace-wide `cargo test --workspace --all-targets` is available only with explicit `scope: \"integration\"`. Other project markers use their package build/test scripts and run fail-fast. On failure it returns the failing command, its exit code, and the FULL captured errors (not a truncated tail) so you can fix them, then re-verify. When an AUTO-DETECTED test check reports that it collected no tests at all (pytest exit 5; jest/vitest exiting 1 with \"no test files found\"), that is NO CHECKS, not FAIL - a fresh scaffold with no tests yet is empty, not broken. An explicit `command` is never reinterpreted this way; its exit code is reported as-is. Use this to verify your work before declaring a task done. Params: command (optional - an explicit check command to run instead of auto-detecting); path (dir to verify, default working dir); scope (optional: auto, docs, rust, integration); risk (optional: low, standard, high); timeout_secs (per-check, default 600; 0 disables); acceptance_criteria (optional - this goal's acceptance criteria; when the only check available would otherwise be a syntax-only smoke check or NO CHECKS, pass them so mechanically-checkable ones - a file existing, a function/class being defined, a command exiting 0 - run as real checks instead; you do not have to pass this yourself when running as a dispatched goal worker - verify already loads your goal's own acceptance criteria automatically in that case, but passing it explicitly always works too and is required outside a goal-worker session). There is no built-in retry counter: repeated identical failures are bounded by the runaway-loop guard (nudge at 2, escalate at 3), so if focused fixes don't clear it, stop and ask the user.".to_string(),
                Self::schema::<VerifyParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Verify".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(true),
            )),
        ]
    }
}

#[async_trait]
impl McpClientTrait for DeveloperClient {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancellation_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        Ok(ListToolsResult {
            tools: Self::get_tools(),
            next_cursor: None,
            meta: None,
        })
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let working_dir = ctx.working_dir.as_deref();
        // The native attempt journal supplies both the checkout and immutable
        // manifest. A resumed or stale attempt may never fall back to the
        // unrestricted developer client after finding a passive binding.
        if self.goal_session
            || working_dir.is_none_or(crate::security::write_jail::is_goal_worktree_path)
        {
            let scope = async {
                let pool = self.manager.pool_clone().await?;
                crate::goal_attempts::passive_file_scope(&pool, &ctx.session_id).await
            }
            .await;
            match scope {
                Ok(Some((root, manifest))) => {
                    let result = passive_files::call(&root, &manifest, name, arguments);
                    return Ok(result.unwrap_or_else(|e| {
                        CallToolResult::error(vec![Content::text(e.to_string())])
                    }));
                }
                Err(e) => {
                    return Ok(CallToolResult::error(vec![Content::text(format!(
                        "Cannot establish the worker's file boundary: {e}"
                    ))]))
                }
                Ok(None) => {}
            }
        }
        let edits = EditTools::for_session(&ctx.session_id);
        match name {
            "shell" | "bash" => match Self::parse_args::<ShellParams>(arguments) {
                Ok(params) => Ok(self
                    .shell_tool
                    .shell_with_cwd(params, working_dir, &cancel_token)
                    .await),
                Err(error) => Ok(ShellTool::error_result(&format!("Error: {error}"), None)),
            },
            "read" => match Self::parse_args::<FileReadParams>(arguments) {
                Ok(params) => Ok(edits.file_read_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                    "Error: {error}"
                ))
                .with_priority(0.0)])),
            },
            "write" => match Self::parse_args::<FileWriteParams>(arguments) {
                Ok(params) => Ok(edits.file_write_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                    "Error: {error}"
                ))
                .with_priority(0.0)])),
            },
            "edit" => match Self::parse_args::<FileEditParams>(arguments) {
                Ok(params) => Ok(edits.file_edit_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                    "Error: {error}"
                ))
                .with_priority(0.0)])),
            },
            "tree" => match Self::parse_args::<TreeParams>(arguments) {
                Ok(params) => Ok(self.tree_tool.tree_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                    "Error: {error}"
                ))
                .with_priority(0.0)])),
            },
            "search" => match Self::parse_args::<SearchParams>(arguments) {
                Ok(params) => Ok(self.search_tool.search_with_cwd(params, working_dir).await),
                Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                    "Error: {error}"
                ))
                .with_priority(0.0)])),
            },
            "verify" => match Self::parse_args::<VerifyParams>(arguments) {
                Ok(params) => {
                    let session_id = Some(ctx.session_id.as_str());
                    let checks = self
                        .verify_tool
                        .verify_with_cwd(params, working_dir, session_id);
                    // It starts one program after the other, and none after a Stop.
                    tokio::select! {
                        biased;
                        _ = cancel_token.cancelled() => {
                            Ok(ShellTool::error_result("Stopped before the checks ended.", None))
                        }
                        checked = checks => Ok(checked),
                    }
                }
                Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                    "Error: {error}"
                ))
                .with_priority(0.0)])),
            },
            _ => Ok(CallToolResult::error(vec![Content::text(format!(
                "Error: Unknown tool: {name}"
            ))
            .with_priority(0.0)])),
        }
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionManager;
    use rmcp::model::RawContent;
    use rmcp::object;
    use std::fs;

    #[test]
    fn developer_tools_are_flat() {
        let names: Vec<String> = DeveloperClient::get_tools()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();

        assert_eq!(
            names,
            vec!["read", "write", "edit", "shell", "tree", "search", "verify"]
        );
    }

    fn test_context(data_dir: std::path::PathBuf) -> PlatformExtensionContext {
        PlatformExtensionContext {
            extension_manager: None,
            session_manager: Arc::new(SessionManager::new(data_dir)),
            session: None,
        }
    }

    fn first_text(result: &CallToolResult) -> &str {
        match &result.content[0].raw {
            RawContent::Text(text) => &text.text,
            _ => panic!("expected text content"),
        }
    }

    /// `verify` starts programs of its own.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn verify_runs_nothing_after_a_stop() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();
        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let stop = CancellationToken::new();
        stop.cancel();

        let arguments = Some(object!({"command": "echo ran > ran.txt"}));
        let result = client.call_tool(&ctx, "verify", arguments, stop).await;

        assert_eq!(result.unwrap().is_error, Some(true));
        assert!(!cwd.join("ran.txt").exists());
    }

    #[tokio::test]
    async fn developer_client_uses_working_dir_for_file_tools() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let write = client
            .call_tool(
                &ctx,
                "write",
                Some(object!({
                    "path": "notes.txt",
                    "content": "first line"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(write.is_error, Some(false));
        assert_eq!(
            fs::read_to_string(cwd.join("notes.txt")).unwrap(),
            "first line"
        );

        let edit = client
            .call_tool(
                &ctx,
                "edit",
                Some(object!({
                    "path": "notes.txt",
                    "before": "first",
                    "after": "updated"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(edit.is_error, Some(false));
        assert_eq!(
            fs::read_to_string(cwd.join("notes.txt")).unwrap(),
            "updated line"
        );
    }

    // ── F1: `read` is wired end to end, not just a name in the tool surface ──
    //
    // Observed live (HARNESS_LOOP_LOG.md, Lane A2): glm-4.7 called a tool
    // literally named `read` 11 times across 8 tasks and got `-32002: Tool
    // 'read' not found` every time, because `get_tools()`/`call_tool` never
    // registered one. `developer_tools_are_flat` pins the name is now listed;
    // this pins the dispatch actually reads a real file through it.
    #[tokio::test]
    async fn developer_client_dispatches_read_with_working_dir() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(cwd.join("notes.txt"), "line1\nline2\nline3").unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);

        let full = client
            .call_tool(
                &ctx,
                "read",
                Some(object!({ "path": "notes.txt" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(full.is_error, Some(false));
        assert_eq!(first_text(&full), "line1\nline2\nline3");

        let ranged = client
            .call_tool(
                &ctx,
                "read",
                Some(object!({ "path": "notes.txt", "start_line": 2, "end_line": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(ranged.is_error, Some(false));
        assert_eq!(first_text(&ranged), "line2\n");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_uses_working_dir_for_shell_tool() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let result = client
            .call_tool(
                &ctx,
                "shell",
                Some(object!({
                    "command": "pwd"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let observed = std::fs::canonicalize(first_text(&result)).unwrap();
        let expected = std::fs::canonicalize(&cwd).unwrap();
        assert_eq!(observed, expected);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_aliases_bash_to_shell() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let result = client
            .call_tool(
                &ctx,
                "bash",
                Some(object!({ "command": "pwd" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{}", first_text(&result));
        let observed = std::fs::canonicalize(first_text(&result)).unwrap();
        let expected = std::fs::canonicalize(&cwd).unwrap();
        assert_eq!(observed, expected);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_dispatches_verify_with_working_dir() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        // An explicit command exercises the dispatch + execution path without
        // needing a real toolchain installed.
        let result = client
            .call_tool(
                &ctx,
                "verify",
                Some(object!({ "command": "exit 0" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        assert!(first_text(&result).starts_with("PASS"));
    }
}
