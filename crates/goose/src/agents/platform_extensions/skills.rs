use super::{parse_frontmatter, Source, SourceKind};
use crate::agents::builtin_skills;
use crate::agents::extension::PlatformExtensionContext;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::tool_execution::ToolCallContext;
use crate::config::paths::Paths;
use crate::config::Config;
use async_trait::async_trait;
use rmcp::model::{
    CallToolResult, Content, Implementation, InitializeResult, JsonObject, ListToolsResult,
    ServerCapabilities, ServerNotification, Tool,
};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::warn;

pub static EXTENSION_NAME: &str = "skills";

#[derive(Debug, Deserialize)]
struct SkillMetadata {
    name: String,
    description: String,
}

fn parse_skill_content(content: &str, path: PathBuf) -> Option<Source> {
    let (metadata, body): (SkillMetadata, String) = match parse_frontmatter(content) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => return None,
        Err(e) => {
            warn!("Failed to parse skill frontmatter: {}", e);
            return None;
        }
    };

    if metadata.name.contains('/') {
        warn!("Skill name '{}' contains '/', skipping", metadata.name);
        return None;
    }

    Some(Source {
        name: metadata.name,
        kind: SourceKind::Skill,
        description: metadata.description,
        path,
        content: body,
        supporting_files: Vec::new(),
    })
}

fn should_skip_dir(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(".git") | Some(".hg") | Some(".svn")
    )
}

fn walk_files_recursively<F, G>(
    dir: &Path,
    visited_dirs: &mut HashSet<PathBuf>,
    should_descend: &mut G,
    visit_file: &mut F,
) where
    F: FnMut(&Path),
    G: FnMut(&Path) -> bool,
{
    let canonical_dir = match std::fs::canonicalize(dir) {
        Ok(path) => path,
        Err(_) => return,
    };

    if !visited_dirs.insert(canonical_dir) {
        return;
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if should_descend(&path) {
                walk_files_recursively(&path, visited_dirs, should_descend, visit_file);
            }
        } else if path.is_file() {
            visit_file(&path);
        }
    }
}

fn scan_skills_from_dir(dir: &Path, seen: &mut HashSet<String>) -> Vec<Source> {
    let mut skill_files = Vec::new();
    let mut visited_dirs = HashSet::new();

    walk_files_recursively(
        dir,
        &mut visited_dirs,
        &mut |path| !should_skip_dir(path),
        &mut |path| {
            if path.file_name().and_then(|name| name.to_str()) == Some("SKILL.md") {
                skill_files.push(path.to_path_buf());
            }
        },
    );

    let mut sources = Vec::new();
    for skill_file in skill_files {
        let Some(skill_dir) = skill_file.parent() else {
            continue;
        };
        let content = match std::fs::read_to_string(&skill_file) {
            Ok(c) => c,
            Err(e) => {
                warn!("Failed to read skill file {}: {}", skill_file.display(), e);
                continue;
            }
        };

        if let Some(mut source) = parse_skill_content(&content, skill_dir.to_path_buf()) {
            if !seen.contains(&source.name) {
                // Find supporting files in the skill directory
                let mut files = Vec::new();
                let mut visited_support_dirs = HashSet::new();
                walk_files_recursively(
                    skill_dir,
                    &mut visited_support_dirs,
                    &mut |path| !should_skip_dir(path) && !path.join("SKILL.md").is_file(),
                    &mut |path| {
                        if path.file_name().and_then(|n| n.to_str()) != Some("SKILL.md") {
                            files.push(path.to_path_buf());
                        }
                    },
                );
                source.supporting_files = files;

                seen.insert(source.name.clone());
                sources.push(source);
            }
        }
    }
    sources
}

fn discover_skills(working_dir: &Path) -> Vec<Source> {
    let mut sources = Vec::new();
    let mut seen = HashSet::new();

    let home = dirs::home_dir();
    let config = Paths::config_dir();

    let local_dirs = vec![
        working_dir.join(".goose/skills"),
        working_dir.join(".claude/skills"),
        working_dir.join(".agents/skills"),
    ];

    let global_dirs: Vec<PathBuf> = [
        home.as_ref().map(|h| h.join(".agents/skills")),
        Some(config.join("skills")),
        home.as_ref().map(|h| h.join(".claude/skills")),
        home.as_ref().map(|h| h.join(".config/agents/skills")),
    ]
    .into_iter()
    .flatten()
    .collect();

    for dir in local_dirs {
        sources.extend(scan_skills_from_dir(&dir, &mut seen));
    }
    for dir in global_dirs {
        sources.extend(scan_skills_from_dir(&dir, &mut seen));
    }

    for content in builtin_skills::get_all() {
        if let Some(source) = parse_skill_content(content, PathBuf::new()) {
            if !seen.contains(&source.name) {
                seen.insert(source.name.clone());
                sources.push(Source {
                    kind: SourceKind::BuiltinSkill,
                    ..source
                });
            }
        }
    }

    sources
}

pub fn list_installed_skills(working_dir: Option<&Path>) -> Vec<Source> {
    let dir = working_dir
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    discover_skills(&dir)
}

/// Config key for the most skills listed in the system-prompt index.
const SKILLS_INDEX_MAX_KEY: &str = "skills_index_max";
const DEFAULT_SKILLS_INDEX_MAX: usize = 40;
/// Config key for the most bytes the skills index may take (applied after the
/// entry cap).
const SKILLS_INDEX_MAX_BYTES_KEY: &str = "skills_index_max_bytes";
const DEFAULT_SKILLS_INDEX_MAX_BYTES: usize = 4096;
/// Room kept free for the overflow line when the byte cap decides the cut.
const SKILLS_INDEX_OVERFLOW_RESERVE_BYTES: usize = 96;
/// Hard cap on the description part of one index line.
const SKILLS_INDEX_DESCRIPTION_MAX_CHARS: usize = 120;

/// The first sentence of a skill description, whitespace collapsed and hard
/// capped at [`SKILLS_INDEX_DESCRIPTION_MAX_CHARS`] (an ellipsis marks a cut).
fn short_skill_description(description: &str) -> String {
    let collapsed = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut end = collapsed.len();
    for (idx, ch) in collapsed.char_indices() {
        if matches!(ch, '.' | '!' | '?')
            && collapsed
                .get(idx + ch.len_utf8()..)
                .and_then(|rest| rest.chars().next())
                .is_none_or(|next| next == ' ')
        {
            end = idx + ch.len_utf8();
            break;
        }
    }
    let sentence = collapsed.get(..end).unwrap_or(&collapsed);
    if sentence.chars().count() <= SKILLS_INDEX_DESCRIPTION_MAX_CHARS {
        return sentence.to_string();
    }
    let mut cut: String = sentence
        .chars()
        .take(SKILLS_INDEX_DESCRIPTION_MAX_CHARS - 1)
        .collect();
    cut.push('…');
    cut
}

/// The skills section of the extension instructions: one short line per skill,
/// at most `max_entries` of them. Builtin skills and skills under one of
/// `priority_dirs` (the working dir and the Permagent store) come first, then
/// other libraries, then skills whose description is a placeholder (empty,
/// "test skill", or under 8 chars); each group stays sorted by name. The index
/// stops at `max_entries` lines or `max_bytes` bytes, whichever comes first. Skills cut from the index
/// are still loadable by name with `load_skill`, which discovers them afresh.
fn build_skills_index(
    mut skills: Vec<&Source>,
    priority_dirs: &[PathBuf],
    max_entries: usize,
    max_bytes: usize,
) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let tier = |s: &Source| -> u8 {
        let description = s.description.trim();
        if description.chars().count() < 8 || description.eq_ignore_ascii_case("test skill") {
            return 2;
        }
        let first_party = s.path.as_os_str().is_empty()
            || priority_dirs.iter().any(|dir| s.path.starts_with(dir));
        if first_party {
            0
        } else {
            1
        }
    };
    skills.sort_by(|a, b| (tier(a), &a.name, &a.path).cmp(&(tier(b), &b.name, &b.path)));

    let mut index = String::from(
        "\n\nYou have these skills at your disposal, when it is clear they can help you solve a problem or you are asked to use them:",
    );
    let line_budget = max_bytes.saturating_sub(SKILLS_INDEX_OVERFLOW_RESERVE_BYTES);
    let mut listed = 0;
    for skill in skills.iter().take(max_entries) {
        let description = short_skill_description(&skill.description);
        let line = if description.is_empty() {
            format!("\n• {}", skill.name)
        } else {
            format!("\n• {} - {}", skill.name, description)
        };
        if index.len() + line.len() > line_budget {
            break;
        }
        index.push_str(&line);
        listed += 1;
    }
    if skills.len() > listed {
        index.push_str(&format!(
            "\n{} more skills are installed; call load_skill with a name, or ask the user.",
            skills.len() - listed
        ));
    }
    index
}

pub struct SkillsClient {
    info: InitializeResult,
    working_dir: PathBuf,
    /// Handle to the shared spectral pool, so a `load_skill` run can be recorded
    /// to the skill-execution history (see `record_skill_run`).
    session_manager: std::sync::Arc<crate::session::SessionManager>,
}

impl SkillsClient {
    pub fn new(context: PlatformExtensionContext) -> anyhow::Result<Self> {
        let working_dir = context
            .session
            .as_ref()
            .map(|s| s.working_dir.clone())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let session_manager = context.session_manager.clone();

        let mut instructions = String::new();
        if context.session.is_some() {
            let sources = discover_skills(&working_dir);
            let skills: Vec<&Source> = sources
                .iter()
                .filter(|s| s.kind == SourceKind::Skill || s.kind == SourceKind::BuiltinSkill)
                .collect();
            let max_entries = Config::global()
                .get_param::<usize>(SKILLS_INDEX_MAX_KEY)
                .unwrap_or(DEFAULT_SKILLS_INDEX_MAX);
            let max_bytes = Config::global()
                .get_param::<usize>(SKILLS_INDEX_MAX_BYTES_KEY)
                .unwrap_or(DEFAULT_SKILLS_INDEX_MAX_BYTES);
            let priority_dirs = [working_dir.clone(), Paths::skills_dir()];
            instructions = build_skills_index(skills, &priority_dirs, max_entries, max_bytes);
        }

        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(EXTENSION_NAME, "1.0.0").with_title("Skills"))
            .with_instructions(instructions);

        Ok(Self {
            info,
            working_dir,
            session_manager,
        })
    }

    /// Record a `load_skill` run against the skill-execution history when the
    /// loaded skill is a Permagent-managed one (its on-disk `SKILL.md` carries a
    /// `permagent_id`). Running a saved skill IS a run, so it must count toward
    /// the usage history the Skills Library shows — previously only the
    /// repetition-detection sweep recorded runs, so skills invoked directly via
    /// `load_skill` never showed up. Best-effort: a filesystem-only skill (no
    /// `permagent_id`) or any DB error is a silent no-op and never fails the tool.
    async fn record_skill_run(&self, skill: &Source, session_id: &str) {
        // Cheap filesystem peek FIRST: only Permagent-managed skills (on-disk
        // SKILL.md carrying a permagent_id) have execution history to record.
        // Resolving the id here avoids opening the DB pool for builtins and
        // hand-authored skills (the common case).
        if skill.path.as_os_str().is_empty()
            || crate::skill_md::read_skill_folder(&skill.path)
                .ok()
                .and_then(|parsed| parsed.meta.permagent_id())
                .is_none()
        {
            return;
        }

        let session = if session_id.is_empty() {
            None
        } else {
            Some(session_id)
        };
        match self.session_manager.pool_clone().await {
            Ok(pool) => {
                if let Err(e) =
                    crate::skills::record_loaded_skill_run(&pool, &skill.path, session).await
                {
                    warn!("failed to record load_skill run: {e}");
                }
            }
            Err(e) => warn!("skill-run history unavailable (no db pool): {e}"),
        }
    }

    /// The full, static tool inventory. Extracted from `list_tools` so the
    /// self-knowledge completeness guard derives its inventory from the REAL
    /// list — add a tool here and CI fails until the registry `description`
    /// names it.
    pub(crate) fn get_tools() -> Vec<Tool> {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["name"],
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Name of the skill to load. Use \"skill-name/path\" to load a supporting file."
                }
            }
        });

        vec![Tool::new(
            "load_skill",
            "Load a skill's full content into your context so you can follow its instructions.\n\n\
             Skills are listed in your system instructions. When you need to use one, \
             load it first to get the detailed instructions.\n\n\
             Examples:\n\
             - load_skill(name: \"gdrive\") → Loads the gdrive skill instructions\n\
             - load_skill(name: \"my-skill/template.md\") → Loads a supporting file"
                .to_string(),
            schema.as_object().unwrap().clone(),
        )]
    }
}

#[async_trait]
impl McpClientTrait for SkillsClient {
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
        _cancellation_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        if name != "load_skill" {
            return Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown tool: {}",
                name
            ))]));
        }

        let skill_name = arguments
            .as_ref()
            .and_then(|args| args.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if skill_name.is_empty() {
            return Ok(CallToolResult::error(vec![Content::text(
                "Missing required parameter: name",
            )]));
        }

        let skills = discover_skills(&self.working_dir);

        // Direct skill match
        if let Some(skill) = skills.iter().find(|s| s.name == skill_name) {
            let mut output = format!(
                "# Loaded Skill: {} ({})\n\n{}\n",
                skill.name,
                skill.kind,
                skill.to_load_text()
            );

            if !skill.supporting_files.is_empty() {
                output.push_str(&format!(
                    "\n## Supporting Files\n\nSkill directory: {}\n\n",
                    skill.path.display()
                ));
                for file in &skill.supporting_files {
                    if let Ok(relative) = file.strip_prefix(&skill.path) {
                        let rel_str = relative.to_string_lossy().replace('\\', "/");
                        output.push_str(&format!(
                            "- {} → load_skill(name: \"{}/{}\")\n",
                            rel_str, skill.name, rel_str
                        ));
                    }
                }
            }

            output.push_str("\n---\nThis knowledge is now available in your context.");

            // Loading a saved skill to follow it IS a run — record it to the
            // skill-execution history so the Skills Library usage count reflects
            // real use, not just repetition-detected use. Best-effort no-op for
            // filesystem-only / builtin skills.
            self.record_skill_run(skill, &ctx.session_id).await;

            return Ok(CallToolResult::success(vec![Content::text(output)]));
        }

        // Supporting file match (skill_name contains '/')
        if let Some((parent_skill_name, raw_relative_path)) = skill_name.split_once('/') {
            let relative_path = raw_relative_path.replace('\\', "/");
            if let Some(skill) = skills.iter().find(|s| {
                s.name == parent_skill_name
                    && matches!(s.kind, SourceKind::Skill | SourceKind::BuiltinSkill)
            }) {
                let canonical_skill_dir = skill
                    .path
                    .canonicalize()
                    .unwrap_or_else(|_| skill.path.clone());

                for file_path in &skill.supporting_files {
                    let Ok(rel) = file_path.strip_prefix(&skill.path) else {
                        continue;
                    };
                    if rel.to_string_lossy().replace('\\', "/") != relative_path {
                        continue;
                    }

                    return Ok(match file_path.canonicalize() {
                        Ok(canonical) if canonical.starts_with(&canonical_skill_dir) => {
                            match std::fs::read_to_string(&canonical) {
                                Ok(content) => {
                                    CallToolResult::success(vec![Content::text(format!(
                                        "# Loaded: {}\n\n{}\n\n---\nFile loaded into context.",
                                        skill_name, content
                                    ))])
                                }
                                Err(e) => CallToolResult::error(vec![Content::text(format!(
                                    "Failed to read '{}': {}",
                                    skill_name, e
                                ))]),
                            }
                        }
                        Ok(_) => CallToolResult::error(vec![Content::text(format!(
                            "Refusing to load '{}': resolves outside the skill directory",
                            skill_name
                        ))]),
                        Err(e) => CallToolResult::error(vec![Content::text(format!(
                            "Failed to resolve '{}': {}",
                            skill_name, e
                        ))]),
                    });
                }

                let available: Vec<String> = skill
                    .supporting_files
                    .iter()
                    .filter_map(|f| {
                        f.strip_prefix(&skill.path)
                            .ok()
                            .map(|r| r.to_string_lossy().replace('\\', "/"))
                    })
                    .take(10)
                    .collect();

                return Ok(if available.is_empty() {
                    CallToolResult::error(vec![Content::text(format!(
                        "Skill '{}' has no supporting files.",
                        skill.name
                    ))])
                } else {
                    CallToolResult::error(vec![Content::text(format!(
                        "File '{}' not found. Available: {}",
                        skill_name,
                        available.join(", ")
                    ))])
                });
            }
        }

        // No match — suggest similar skills
        let suggestions: Vec<&str> = skills
            .iter()
            .filter(|s| {
                s.name.to_lowercase().contains(&skill_name.to_lowercase())
                    || skill_name.to_lowercase().contains(&s.name.to_lowercase())
            })
            .take(3)
            .map(|s| s.name.as_str())
            .collect();

        Ok(if suggestions.is_empty() {
            CallToolResult::error(vec![Content::text(format!(
                "Skill '{}' not found.",
                skill_name
            ))])
        } else {
            CallToolResult::error(vec![Content::text(format!(
                "Skill '{}' not found. Did you mean: {}?",
                skill_name,
                suggestions.join(", ")
            ))])
        })
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }

    async fn subscribe(&self) -> mpsc::Receiver<ServerNotification> {
        let (_tx, rx) = mpsc::channel(1);
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_load_skill_from_filesystem() {
        let temp_dir = TempDir::new().unwrap();
        let skill_dir = temp_dir.path().join(".goose/skills/my-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: my-skill\ndescription: A test skill\n---\nDo the thing.",
        )
        .unwrap();

        let session = std::sync::Arc::new(crate::session::Session {
            working_dir: temp_dir.path().to_path_buf(),
            ..crate::session::Session::default()
        });
        let client = SkillsClient::new(PlatformExtensionContext {
            extension_manager: None,
            session_manager: Arc::new(crate::session::SessionManager::instance()),
            session: Some(session),
        })
        .unwrap();

        let ctx = ToolCallContext::new("test".to_string(), None, None);
        let args: JsonObject =
            serde_json::from_value(serde_json::json!({"name": "my-skill"})).unwrap();
        let result = client
            .call_tool(&ctx, "load_skill", Some(args), CancellationToken::new())
            .await
            .unwrap();

        assert!(!result.is_error.unwrap_or(false));
        let text = match &result.content[0].raw {
            rmcp::model::RawContent::Text(t) => &t.text,
            _ => panic!("expected text"),
        };
        assert!(text.contains("my-skill"));
        assert!(text.contains("Do the thing"));
    }

    #[tokio::test]
    async fn test_load_skill_not_found_returns_error() {
        let client = SkillsClient::new(PlatformExtensionContext {
            extension_manager: None,
            session_manager: Arc::new(crate::session::SessionManager::instance()),
            session: None,
        })
        .unwrap();

        let ctx = ToolCallContext::new("test".to_string(), None, None);
        let args: JsonObject =
            serde_json::from_value(serde_json::json!({"name": "nonexistent"})).unwrap();
        let result = client
            .call_tool(&ctx, "load_skill", Some(args), CancellationToken::new())
            .await
            .unwrap();

        assert!(result.is_error.unwrap_or(false));
    }

    fn index_source(name: &str, description: &str, path: &str) -> Source {
        Source {
            name: name.to_string(),
            kind: SourceKind::Skill,
            description: description.to_string(),
            path: PathBuf::from(path),
            content: String::new(),
            supporting_files: Vec::new(),
        }
    }

    #[test]
    fn the_skills_index_lists_one_short_line_per_skill_and_caps_at_the_configured_count_20261020() {
        let long = format!(
            "First sentence stays. {}",
            "Second sentence is dropped. ".repeat(40)
        );
        let one_long_sentence = "x".repeat(900);
        let sources = vec![
            index_source("zeta", &long, "/store/skills/zeta"),
            index_source("alpha", &one_long_sentence, "/store/skills/alpha"),
            index_source(
                "other-lib",
                "Lives in another library.",
                "/elsewhere/other-lib",
            ),
            index_source("beta", "", "/store/skills/beta"),
            index_source(
                "gamma",
                "Gamma helps.\nIt spans lines.",
                "/store/skills/gamma",
            ),
        ];
        let refs: Vec<&Source> = sources.iter().collect();
        let priority = [PathBuf::from("/store/skills")];

        let index = build_skills_index(refs.clone(), &priority, 4, 4096);
        let lines: Vec<&str> = index.lines().collect();

        // Two newlines, the intro line, four entries, one overflow line.
        assert_eq!(lines.len(), 2 + 1 + 4 + 1, "{index}");
        assert_eq!(lines[3], format!("• alpha - {}…", "x".repeat(119)));
        assert_eq!(lines[4], "• gamma - Gamma helps.");
        assert_eq!(lines[5], "• zeta - First sentence stays.");
        assert_eq!(lines[6], "• other-lib - Lives in another library.");
        assert_eq!(
            lines[7],
            "1 more skills are installed; call load_skill with a name, or ask the user."
        );
        assert!(
            !index.contains("• beta"),
            "a placeholder description ranks after other libraries and falls under the cap"
        );
        assert!(!index.contains("Second sentence"));

        // A cap at or above the count lists everything with no overflow line.
        let all = build_skills_index(refs.clone(), &priority, 5, 4096);
        assert!(all.contains("• beta"));
        assert!(!all.contains("more skills are installed"));
        assert!(build_skills_index(Vec::new(), &priority, 4, 4096).is_empty());

        // The byte cap cuts after the entry cap and the overflow line counts
        // every skill it cut. 400 bytes leave room for the intro, the long line and one short one.
        let tight = build_skills_index(refs, &priority, 5, 400);
        assert!(tight.len() <= 400, "{} bytes", tight.len());
        assert!(tight.contains("• alpha"));
        assert!(tight.contains("more skills are installed"));
        assert!(!tight.contains("• zeta"));
    }

    #[tokio::test]
    async fn load_skill_loads_a_skill_that_the_capped_index_did_not_list_20261020() {
        let temp_dir = TempDir::new().unwrap();
        for name in ["aaa-listed", "zzz-unlisted"] {
            let skill_dir = temp_dir.path().join(".goose/skills").join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: A test skill\n---\nBody of {name}."),
            )
            .unwrap();
        }
        let sources = discover_skills(temp_dir.path());
        let skills: Vec<&Source> = sources
            .iter()
            .filter(|s| s.kind == SourceKind::Skill || s.kind == SourceKind::BuiltinSkill)
            .collect();
        let index = build_skills_index(skills, &[temp_dir.path().to_path_buf()], 1, 4096);
        assert!(index.contains("• aaa-listed"));
        assert!(
            !index.contains("zzz-unlisted"),
            "the cap must cut it: {index}"
        );
        assert!(index.contains("more skills are installed"));

        let session = std::sync::Arc::new(crate::session::Session {
            working_dir: temp_dir.path().to_path_buf(),
            ..crate::session::Session::default()
        });
        let client = SkillsClient::new(PlatformExtensionContext {
            extension_manager: None,
            session_manager: Arc::new(crate::session::SessionManager::instance()),
            session: Some(session),
        })
        .unwrap();
        let ctx = ToolCallContext::new("test".to_string(), None, None);
        let args: JsonObject =
            serde_json::from_value(serde_json::json!({"name": "zzz-unlisted"})).unwrap();
        let result = client
            .call_tool(&ctx, "load_skill", Some(args), CancellationToken::new())
            .await
            .unwrap();

        assert!(!result.is_error.unwrap_or(false));
        let text = match &result.content[0].raw {
            rmcp::model::RawContent::Text(t) => &t.text,
            _ => panic!("expected text"),
        };
        assert!(text.contains("Body of zzz-unlisted."));
    }

    #[test]
    fn the_skills_index_in_the_extension_instructions_honours_the_configured_cap_20261020() {
        let temp_dir = TempDir::new().unwrap();
        for name in ["aaa-listed", "zzz-unlisted"] {
            let skill_dir = temp_dir.path().join(".goose/skills").join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: A real skill for {name}.\n---\nBody."),
            )
            .unwrap();
        }
        let session = std::sync::Arc::new(crate::session::Session {
            working_dir: temp_dir.path().to_path_buf(),
            ..crate::session::Session::default()
        });
        // `get_param` checks the upper-cased env key first, so this exercises
        // the real `skills_index_max` key and the working-dir priority wiring.
        let client = {
            let _env = env_lock::lock_env([("SKILLS_INDEX_MAX", Some("1"))]);
            SkillsClient::new(PlatformExtensionContext {
                extension_manager: None,
                session_manager: Arc::new(crate::session::SessionManager::instance()),
                session: Some(session),
            })
            .unwrap()
        };

        let instructions = client
            .get_info()
            .unwrap()
            .instructions
            .clone()
            .unwrap_or_default();
        assert!(instructions.contains("• aaa-listed - A real skill for aaa-listed."));
        assert!(!instructions.contains("zzz-unlisted"), "{instructions}");
        assert!(instructions.contains("more skills are installed"));
    }
}
