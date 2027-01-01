//! Bounded source evidence for Grow.
//!
//! Route facts describe source declarations from the current working tree; they
//! do not prove deployment or a successful HTTP response. Their hashes bind the
//! observed bytes, while `base_commit` identifies only the repository's HEAD.
//! Only tracked files under the registered repository are considered. No event
//! semantics are inferred from names.
//! Optional journey labels come only from a tracked
//! `.permagent/growth-evidence.json` owner contract; they remain declarations
//! to review, not independently verified product semantics.

use permagent::projects::Project;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const MAX_TRACKED_PATHS_BYTES: usize = 512 * 1024;
const MAX_ROUTE_FILES: usize = 128;
const MAX_EVENT_CONTRACTS: usize = 32;
const MAX_SOURCE_FILE_BYTES: u64 = 64 * 1024;
const MAX_TOTAL_SOURCE_BYTES: u64 = 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteSurface {
    Page,
    ApiEndpoint,
}

impl RouteSurface {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::ApiEndpoint => "API endpoint",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRouteFact {
    pub id: String,
    pub route: String,
    pub source_path: String,
    /// Digest of bytes read from the current working tree, not the Git blob.
    pub source_sha256: String,
    /// Repository identity only; source bytes may be dirty relative to HEAD.
    pub base_commit: String,
    pub framework: &'static str,
    pub surface: RouteSurface,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEventFact {
    pub id: String,
    pub name: String,
    /// User supplied in the tracked project contract; never inferred from the
    /// event name or emitter file.
    pub journey: String,
    pub stage: String,
    pub source_kind: String,
    pub route: String,
    pub route_source_path: String,
    /// Digest of the current working-tree bytes for the route source.
    pub route_source_sha256: String,
    pub emitter_path: String,
    pub emitter_line: u32,
    /// Digest of the current working-tree bytes for the emitter.
    pub emitter_sha256: String,
    pub contract_path: String,
    /// Digest of the current working-tree bytes for the owner contract.
    pub contract_sha256: String,
    pub base_commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCopyFact {
    pub id: String,
    pub route_id: String,
    pub route: String,
    pub source_path: String,
    pub line: u32,
    pub href: String,
    pub current_text: String,
    pub event_id: String,
    pub event_name: String,
    pub journey: String,
    pub stage: String,
    pub source_kind: String,
    pub source_sha256: String,
    pub contract_path: String,
    pub contract_sha256: String,
    pub base_commit: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EventContractFile {
    schema_version: u32,
    event_contracts: Vec<EventContractInput>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EventContractInput {
    id: String,
    name: String,
    journey: String,
    stage: String,
    source_kind: String,
    route: String,
    emitter: EmitterReference,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EmitterReference {
    path: String,
    line: u32,
}

#[derive(Debug, Clone)]
struct StaticCtaCandidate {
    route_id: String,
    route: String,
    source_path: String,
    line: u32,
    href: String,
    current_text: String,
    event_name: String,
    source_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedStaticCta {
    href: String,
    event_name: String,
    text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceEvidenceContext {
    pub registered_root: Option<String>,
    pub base_commit: Option<String>,
    pub routes: Vec<SourceRouteFact>,
    pub events: Vec<SourceEventFact>,
    pub copies: Vec<SourceCopyFact>,
    /// Explicitly empty on failure; the reason is rendered, never guessed.
    pub unavailable_reason: Option<String>,
}

impl SourceEvidenceContext {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            unavailable_reason: Some(reason.into()),
            ..Default::default()
        }
    }

    pub fn render(&self) -> String {
        let Some(base_commit) = self.base_commit.as_deref() else {
            return format!(
                "Source evidence unavailable: {}. No current routes or emitters may be inferred.",
                self.unavailable_reason.as_deref().unwrap_or("not checked")
            );
        };
        let mut out = format!(
            "Observed working-tree source declarations based on Git HEAD `{base_commit}`; file hashes identify the observed bytes and those bytes may differ from HEAD. This does not establish deployment or HTTP success:\n"
        );
        if self.routes.is_empty() {
            out.push_str("- none found in the supported route declarations\n");
        } else {
            for route in &self.routes {
                out.push_str(&format!(
                    "- `{}`: source-declared {} `{}` from {} working-tree file `{}`; observed SHA256 `{}`\n",
                    route.id,
                    route.surface.label(),
                    route.route,
                    route.framework,
                    route.source_path,
                    route.source_sha256
                ));
            }
        }
        if self.events.is_empty() {
            out.push_str(
                "- no supported owner-configured event contract was admitted; this does not establish that the project has no tracking\n",
            );
        } else {
            for event in &self.events {
                out.push_str(&format!(
                    "- `source-event:{}`: event `{}` is owner-configured for journey `{}` stage `{}` from `{}` on source-declared route `{}` in working-tree file `{}` observed SHA256 `{}`; emitter `{}`:{} observed SHA256 `{}`, contract `{}` observed SHA256 `{}`; Git HEAD base `{}`. These observed working-tree bytes may differ from HEAD. This is a source contract, not a linked visitor cohort or measured outcome.\n",
                    event.id,
                    event.name,
                    event.journey,
                    event.stage,
                    event.source_kind,
                    event.route,
                    event.route_source_path,
                    event.route_source_sha256,
                    event.emitter_path,
                    event.emitter_line,
                    event.emitter_sha256,
                    event.contract_path,
                    event.contract_sha256,
                    event.base_commit,
                ));
            }
        }
        if self.copies.is_empty() {
            out.push_str("- no unambiguous static CTA copy targets with a matching owner event contract were found\n");
        } else {
            for copy in &self.copies {
                out.push_str(&format!(
                    "- `{}`: static CTA text `{}` at `{}:{}` links to `{}` and calls event `{}`; owner-configured journey `{}` stage `{}` source `{}`; working-tree SHA256 `{}`, event contract `{}` SHA256 `{}`, Git HEAD base `{}`. A text-only variant must preserve the href and event.\n",
                    copy.id,
                    copy.current_text,
                    copy.source_path,
                    copy.line,
                    copy.href,
                    copy.event_name,
                    copy.journey,
                    copy.stage,
                    copy.source_kind,
                    copy.source_sha256,
                    copy.contract_path,
                    copy.contract_sha256,
                    copy.base_commit,
                ));
            }
        }
        out
    }

    /// Re-check the repository and exact source file digests after a model
    /// response. A stale snapshot cannot authorize a source-bound suggestion.
    pub async fn is_current(&self, project: &Project) -> bool {
        let fresh = collect_source_evidence(project).await;
        self.base_commit == fresh.base_commit
            && self.registered_root == fresh.registered_root
            && self.routes == fresh.routes
            && self.events == fresh.events
            && self.copies == fresh.copies
            && self.unavailable_reason == fresh.unavailable_reason
    }
}

pub async fn collect_source_evidence(project: &Project) -> SourceEvidenceContext {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        collect_source_evidence_supported(project).await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = project;
        SourceEvidenceContext::unavailable(
            "secure source inspection is unavailable on this platform",
        )
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn collect_source_evidence_supported(project: &Project) -> SourceEvidenceContext {
    let Some(root_text) = project
        .root_path
        .as_deref()
        .filter(|root| !root.trim().is_empty())
    else {
        return SourceEvidenceContext::unavailable("project has no registered root");
    };
    let root = PathBuf::from(root_text);
    if !root.is_absolute() {
        return SourceEvidenceContext::unavailable("registered root is not absolute");
    }
    if path_contains_symlink(&root) {
        return SourceEvidenceContext::unavailable("registered root contains a symlink");
    }
    let Ok(canonical_root) = root.canonicalize() else {
        return SourceEvidenceContext::unavailable("registered root cannot be resolved");
    };
    if canonical_root != root || !canonical_root.is_dir() {
        return SourceEvidenceContext::unavailable(
            "registered root is not a canonical ordinary directory",
        );
    }

    let Some(git_root) = git_output(&canonical_root, &["rev-parse", "--show-toplevel"]).await
    else {
        return SourceEvidenceContext::unavailable(
            "registered root is not a readable Git worktree",
        );
    };
    let Ok(git_root) = PathBuf::from(git_root).canonicalize() else {
        return SourceEvidenceContext::unavailable("Git worktree root cannot be resolved");
    };
    if git_root != canonical_root {
        return SourceEvidenceContext::unavailable("registered root is not the Git worktree root");
    }
    let Some(commit) = git_output(&canonical_root, &["rev-parse", "HEAD"]).await else {
        return SourceEvidenceContext::unavailable("Git HEAD could not be read");
    };
    if commit.len() != 40 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return SourceEvidenceContext::unavailable("Git HEAD is not a full commit id");
    }
    let Some(files) = git_output_bytes(
        &canonical_root,
        &[
            "ls-files",
            "-z",
            "--",
            "*.js",
            "*.jsx",
            "*.ts",
            "*.tsx",
            "*.astro",
            ".permagent/growth-evidence.json",
        ],
        MAX_TRACKED_PATHS_BYTES,
    )
    .await
    else {
        return SourceEvidenceContext::unavailable(
            "tracked source inventory failed or exceeded its size limit",
        );
    };

    let tracked: HashSet<String> = files
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|bytes| std::str::from_utf8(bytes).ok())
        .map(str::to_string)
        .collect();
    let candidates: Vec<(String, &'static str, String, RouteSurface)> = tracked
        .iter()
        .filter_map(|path| route_from_source_path(path))
        .collect();
    if candidates.len() > MAX_ROUTE_FILES {
        return SourceEvidenceContext::unavailable("supported route file count exceeds its limit");
    }

    let mut routes = Vec::new();
    let mut cta_candidates = Vec::new();
    let mut total_bytes = 0u64;
    let mut source_cache: HashMap<String, (Vec<u8>, String)> = HashMap::new();
    for (source_path, framework, route, surface) in candidates {
        let Some((bytes, digest)) = read_tracked_source(&canonical_root, &source_path).await else {
            continue;
        };
        let size = bytes.len() as u64;
        if size > MAX_SOURCE_FILE_BYTES {
            continue;
        }
        total_bytes = total_bytes.saturating_add(size);
        if total_bytes > MAX_TOTAL_SOURCE_BYTES {
            return SourceEvidenceContext::unavailable(
                "supported route source bytes exceed their total limit",
            );
        }
        let route_id = format!("source-route:{source_path}");
        if surface == RouteSurface::Page {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                let anchor_count = count_anchor_openers(text);
                let ambiguous_link =
                    text.contains("<Link") || text.contains("href={") || text.contains("href = {");
                let parsed: Vec<_> = text
                    .lines()
                    .enumerate()
                    .filter_map(|(index, line)| {
                        parse_static_cta_line(line).map(|cta| (index + 1, cta))
                    })
                    .collect();
                if anchor_count == 1 && parsed.len() == 1 && !ambiguous_link {
                    let (line, cta) = parsed.into_iter().next().expect("one parsed CTA");
                    cta_candidates.push(StaticCtaCandidate {
                        route_id: route_id.clone(),
                        route: route.clone(),
                        source_path: source_path.clone(),
                        line: line as u32,
                        href: cta.href,
                        current_text: cta.text,
                        event_name: cta.event_name,
                        source_sha256: digest.clone(),
                    });
                }
            }
        }
        source_cache.insert(source_path.clone(), (bytes, digest.clone()));
        routes.push(SourceRouteFact {
            id: route_id,
            route,
            source_path,
            source_sha256: digest,
            base_commit: commit.clone(),
            framework,
            surface,
        });
    }
    routes.sort_by(|a, b| (&a.route, &a.source_path).cmp(&(&b.route, &b.source_path)));

    let contract_path = ".permagent/growth-evidence.json";
    let mut events = Vec::new();
    if tracked.contains(contract_path) {
        if let Some((contract_bytes, contract_digest)) =
            read_tracked_source(&canonical_root, contract_path).await
        {
            total_bytes = total_bytes.saturating_add(contract_bytes.len() as u64);
            if total_bytes > MAX_TOTAL_SOURCE_BYTES {
                return SourceEvidenceContext::unavailable(
                    "supported source evidence bytes exceed their total limit",
                );
            }
            if let Ok(document) = serde_json::from_slice::<EventContractFile>(&contract_bytes) {
                if document.schema_version == 1
                    && document.event_contracts.len() <= MAX_EVENT_CONTRACTS
                {
                    let mut ids = HashMap::new();
                    let mut names = HashMap::new();
                    for contract in &document.event_contracts {
                        *ids.entry(contract.id.clone()).or_insert(0usize) += 1;
                        *names.entry(contract.name.clone()).or_insert(0usize) += 1;
                    }
                    for contract in document.event_contracts {
                        if !valid_contract(&contract)
                            || !tracked.contains(&contract.emitter.path)
                            || ids.get(&contract.id) != Some(&1)
                            || names.get(&contract.name) != Some(&1)
                        {
                            continue;
                        }
                        let (emitter_bytes, emitter_digest) = if let Some(cached) =
                            source_cache.get(&contract.emitter.path)
                        {
                            cached.clone()
                        } else {
                            let Some(source) =
                                read_tracked_source(&canonical_root, &contract.emitter.path).await
                            else {
                                continue;
                            };
                            total_bytes = total_bytes.saturating_add(source.0.len() as u64);
                            if total_bytes > MAX_TOTAL_SOURCE_BYTES {
                                return SourceEvidenceContext::unavailable(
                                    "supported source evidence bytes exceed their total limit",
                                );
                            }
                            source_cache.insert(contract.emitter.path.clone(), source.clone());
                            source
                        };
                        let Some(line) = emitter_bytes
                            .split(|byte| *byte == b'\n')
                            .nth(contract.emitter.line.saturating_sub(1) as usize)
                            .and_then(|line| std::str::from_utf8(line).ok())
                        else {
                            continue;
                        };
                        if !is_supported_emitter_call(line, &contract.name) {
                            continue;
                        }
                        let mut matching_routes =
                            routes.iter().filter(|route| route.route == contract.route);
                        let Some(route_fact) = matching_routes.next() else {
                            continue;
                        };
                        if matching_routes.next().is_some() {
                            continue;
                        }
                        events.push(SourceEventFact {
                            id: contract.id,
                            name: contract.name,
                            journey: contract.journey,
                            stage: contract.stage,
                            source_kind: contract.source_kind,
                            route: contract.route,
                            route_source_path: route_fact.source_path.clone(),
                            route_source_sha256: route_fact.source_sha256.clone(),
                            emitter_path: contract.emitter.path,
                            emitter_line: contract.emitter.line,
                            emitter_sha256: emitter_digest,
                            contract_path: contract_path.into(),
                            contract_sha256: contract_digest.clone(),
                            base_commit: commit.clone(),
                        });
                    }
                }
            }
        }
    }
    events.sort_by(|a, b| a.id.cmp(&b.id));

    let mut copies = Vec::new();
    for candidate in cta_candidates {
        let mut matching_events = events.iter().filter(|event| {
            event.name == candidate.event_name
                && matches!(event.journey.as_str(), "free_download" | "paid_checkout")
        });
        let Some(event) = matching_events.next() else {
            continue;
        };
        if matching_events.next().is_some()
            || event.route != candidate.route
            || event.emitter_path != candidate.source_path
            || event.emitter_line != candidate.line
            || event.source_kind != "browser"
            || event.stage != "click"
            || event.emitter_sha256 != candidate.source_sha256
        {
            continue;
        }
        copies.push(SourceCopyFact {
            id: format!("source-copy:{}:{}", candidate.source_path, candidate.line),
            route_id: candidate.route_id,
            route: candidate.route,
            source_path: candidate.source_path,
            line: candidate.line,
            href: candidate.href,
            current_text: candidate.current_text,
            event_id: format!("source-event:{}", event.id),
            event_name: event.name.clone(),
            journey: event.journey.clone(),
            stage: event.stage.clone(),
            source_kind: event.source_kind.clone(),
            source_sha256: candidate.source_sha256,
            contract_path: event.contract_path.clone(),
            contract_sha256: event.contract_sha256.clone(),
            base_commit: event.base_commit.clone(),
        });
    }
    copies.sort_by(|a, b| {
        (&a.route, &a.source_path, a.line).cmp(&(&b.route, &b.source_path, b.line))
    });

    SourceEvidenceContext {
        registered_root: Some(canonical_root.to_string_lossy().into_owned()),
        base_commit: Some(commit),
        routes,
        events,
        copies,
        unavailable_reason: None,
    }
}

fn count_anchor_openers(text: &str) -> usize {
    // This is a conservative lexical screen, not a JSX parser: marker-like
    // text in comments or string/template literals can over-count and suppress
    // a candidate. Admission still requires exactly one whole-line static
    // anchor accepted by `parse_static_cta_line`, so this screen can reject
    // useful files but cannot make a dynamic one actionable.
    text.match_indices("<a")
        .filter(|(index, _)| {
            text.get(*index + 2..)
                .unwrap_or("")
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_whitespace() || matches!(next, '>' | '/'))
        })
        .count()
}

fn valid_contract(contract: &EventContractInput) -> bool {
    let valid_token = |value: &str| {
        !value.is_empty()
            && value.len() <= 100
            && value
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
    };
    valid_token(&contract.id)
        && valid_token(&contract.name)
        && matches!(
            contract.journey.as_str(),
            "free_download" | "paid_checkout" | "account_signup" | "other"
        )
        && matches!(
            contract.stage.as_str(),
            "click" | "start" | "complete" | "download"
        )
        && matches!(contract.source_kind.as_str(), "server" | "browser")
        && contract.emitter.line > 0
        && contract.route.starts_with('/')
        && !contract.route.contains("..")
        && !contract.emitter.path.is_empty()
        && !contract.emitter.path.starts_with('/')
        && !contract.emitter.path.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || !part
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
        })
}

/// The tracked project contract supplies journey and channel meaning; this
/// verifies only the exact, limited call syntax at its cited source line.
fn is_supported_emitter_call(line: &str, event_name: &str) -> bool {
    if parse_static_cta_line(line).is_some_and(|cta| cta.event_name == event_name) {
        return true;
    }
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.contains("/*")
        || trimmed.contains("*/")
        || event_name
            .chars()
            .any(|character| matches!(character, '\'' | '"' | '\\'))
    {
        return false;
    }
    for api in ["trackEvent", "track_event"] {
        let Some((before_api, after_api)) = line.split_once(api) else {
            continue;
        };
        let prefix = before_api.trim_end();
        if !prefix.is_empty()
            && !prefix.ends_with('.')
            && !prefix.ends_with("return")
            && !prefix.ends_with("await")
        {
            continue;
        }
        let Some(after_open) = after_api.trim_start().strip_prefix('(') else {
            continue;
        };
        let rest = after_open.trim_start();
        let Some(quote) = rest
            .chars()
            .next()
            .filter(|character| *character == '\'' || *character == '"')
        else {
            continue;
        };
        let Some(rest) = rest.strip_prefix(quote) else {
            continue;
        };
        let Some((quoted, after_quote)) = rest.split_once(quote) else {
            continue;
        };
        if quoted != event_name {
            continue;
        }
        let suffix = after_quote.trim_start();
        let Some(after_close) = suffix.strip_prefix(')') else {
            continue;
        };
        if after_close.trim().trim_end_matches(';').trim().is_empty() {
            return true;
        }
    }
    false
}

/// Recognize only a single-line literal anchor whose click handler directly
/// calls the supported analytics emitter. The copy operation later changes
/// only this literal child text; the exact href and event bytes are bound in
/// the resulting source fact.
fn parse_static_cta_line(line: &str) -> Option<ParsedStaticCta> {
    let mut rest = line.trim();
    rest = rest.strip_prefix("<a href=\"")?;
    let (href, tail) = rest.split_once('"')?;
    if href.len() > 2048
        || !(href.starts_with('/') && !href.starts_with("//") || href.starts_with("https://"))
        || href
            .chars()
            .any(|c| c.is_control() || c == '\\' || matches!(c, '{' | '}'))
    {
        return None;
    }
    rest = tail.strip_prefix(" onClick={() => trackEvent(\"")?;
    let (event_name, tail) = rest.split_once("\")}>")?;
    if event_name.is_empty()
        || !event_name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
    {
        return None;
    }
    let text = tail.strip_suffix("</a>")?;
    if text.trim() != text
        || text.is_empty()
        || text.len() > 128
        || text
            .chars()
            .any(|character| character.is_control() || matches!(character, '<' | '>' | '{' | '}'))
    {
        return None;
    }
    Some(ParsedStaticCta {
        href: href.to_string(),
        event_name: event_name.to_string(),
        text: text.to_string(),
    })
}

fn route_from_source_path(
    source_path: &str,
) -> Option<(String, &'static str, String, RouteSurface)> {
    let path = Path::new(source_path);
    if path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    let parts: Vec<&str> = source_path.split('/').collect();
    if let Some((base, framework)) = framework_root(&parts, "app", "next-app") {
        let relative = &parts[base..parts.len().saturating_sub(1)];
        let leaf = parts.last().copied()?;
        if !is_page_or_route_file(leaf) || has_unsupported_route_segment(relative) {
            return None;
        }
        let route = route_from_segments(relative)?;
        let surface = if leaf.starts_with("route.") {
            RouteSurface::ApiEndpoint
        } else {
            RouteSurface::Page
        };
        return Some((source_path.to_string(), framework, route, surface));
    }
    if let Some((base, framework)) = framework_root(&parts, "pages", "next-pages") {
        let leaf = parts.last().copied()?;
        if is_supported_js_file(leaf) && !leaf.starts_with('_') {
            let relative = &parts[base..];
            let is_api_endpoint = relative.len() > 1 && relative.first() == Some(&"api");
            if is_api_endpoint && !is_supported_api_file(leaf) {
                return None;
            }
            let mut segments = relative[..relative.len().saturating_sub(1)].to_vec();
            let name = leaf.split('.').next()?;
            if name != "index" {
                segments.push(name);
            }
            if !has_unsupported_route_segment(&segments) {
                let route = route_from_segments(&segments)?;
                let surface = if is_api_endpoint {
                    RouteSurface::ApiEndpoint
                } else {
                    RouteSurface::Page
                };
                return Some((source_path.to_string(), framework, route, surface));
            }
        }
    }
    if let Some((base, framework)) = framework_root(&parts, "pages", "astro") {
        let leaf = parts.last().copied()?;
        if !leaf.ends_with(".astro") {
            return None;
        }
        let relative = &parts[base..];
        let mut segments = relative[..relative.len().saturating_sub(1)].to_vec();
        let name = leaf.strip_suffix(".astro")?;
        if name != "index" {
            segments.push(name);
        }
        if has_unsupported_route_segment(&segments) {
            return None;
        }
        let route = route_from_segments(&segments)?;
        return Some((
            source_path.to_string(),
            framework,
            route,
            RouteSurface::Page,
        ));
    }
    None
}

fn framework_root(
    parts: &[&str],
    directory: &str,
    framework: &'static str,
) -> Option<(usize, &'static str)> {
    if parts.first() == Some(&directory) {
        Some((1, framework))
    } else if parts.get(0..2) == Some(["src", directory].as_slice()) {
        Some((2, framework))
    } else {
        None
    }
}

fn is_page_or_route_file(file: &str) -> bool {
    file.strip_prefix("page.")
        .is_some_and(|extension| matches!(extension, "js" | "jsx" | "ts" | "tsx"))
        || file
            .strip_prefix("route.")
            .is_some_and(|extension| matches!(extension, "js" | "ts"))
}

fn is_supported_js_file(file: &str) -> bool {
    file.rsplit_once('.')
        .is_some_and(|(_, extension)| matches!(extension, "js" | "jsx" | "ts" | "tsx"))
}

fn is_supported_api_file(file: &str) -> bool {
    file.rsplit_once('.')
        .is_some_and(|(_, extension)| matches!(extension, "js" | "ts"))
}

fn has_unsupported_route_segment(segments: &[&str]) -> bool {
    segments.iter().any(|segment| {
        segment.is_empty()
            || segment.starts_with('_')
            || segment.starts_with('@')
            || segment.contains('[')
            || segment.contains(']')
            || segment.contains('(')
            || segment.contains(')')
    })
}

fn route_from_segments(segments: &[&str]) -> Option<String> {
    if segments.iter().any(|segment| {
        segment.is_empty()
            || !segment
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "-_~.".contains(character))
    }) {
        return None;
    }
    if segments.is_empty() {
        Some("/".into())
    } else {
        Some(format!("/{}", segments.join("/")))
    }
}

fn path_contains_symlink(path: &Path) -> bool {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return true,
        }
    }
    false
}

async fn git_output(root: &Path, args: &[&str]) -> Option<String> {
    let bytes = git_output_bytes(root, args, 16 * 1024).await?;
    let text = String::from_utf8(bytes).ok()?;
    Some(text.trim().to_string())
}

async fn git_output_bytes(root: &Path, args: &[&str], max_bytes: usize) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().ok()?;
    let result = tokio::time::timeout(GIT_TIMEOUT, async {
        let stdout = child.stdout.take()?;
        let mut bytes = Vec::new();
        stdout
            .take(max_bytes.saturating_add(1) as u64)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() > max_bytes {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return None;
        }
        let status = child.wait().await.ok()?;
        status.success().then_some(bytes)
    })
    .await
    .ok()?;
    result
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn read_tracked_source(root: &Path, relative: &str) -> Option<(Vec<u8>, String)> {
    let relative_path = Path::new(relative);
    if relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let file = open_file_beneath(root, relative_path)?;
    read_opened_source(file).await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn read_opened_source(file: std::fs::File) -> Option<(Vec<u8>, String)> {
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    let file = tokio::fs::File::from_std(file);
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() as u64 > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    let digest = hex::encode(Sha256::digest(&bytes));
    Some((bytes, digest))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn open_file_beneath(root: &Path, relative: &Path) -> Option<std::fs::File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    // Open the canonical root component by component, then traverse the
    // tracked relative path using directory descriptors. O_NOFOLLOW on every
    // open prevents a concurrent symlink replacement from redirecting reads.
    let mut directory = std::fs::File::open("/").ok()?;
    for component in root.components() {
        let Component::Normal(name) = component else {
            if matches!(component, Component::RootDir) {
                continue;
            }
            return None;
        };
        let name = CString::new(name.as_bytes()).ok()?;
        // SAFETY: the parent descriptor remains open and the C path contains
        // no interior NUL. O_NOFOLLOW rejects symlink substitution.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: openat returned a newly owned descriptor.
        directory = unsafe { std::fs::File::from_raw_fd(fd) };
    }

    let components: Vec<_> = relative.components().collect();
    if components.is_empty() {
        return None;
    }
    for component in &components[..components.len() - 1] {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = CString::new(name.as_bytes()).ok()?;
        // SAFETY: same descriptor-relative no-follow contract as above.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: openat returned a newly owned descriptor.
        directory = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    let Component::Normal(name) = components.last()? else {
        return None;
    };
    let name = CString::new(name.as_bytes()).ok()?;
    // O_NONBLOCK prevents a substituted FIFO from stalling before fstat.
    // SAFETY: same descriptor-relative no-follow contract as above.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: openat returned a newly owned descriptor.
    Some(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn git(root: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn project_at(root: &Path) -> Project {
        Project {
            id: "p1".into(),
            user_id: "u".into(),
            slug: "fixture".into(),
            name: "Fixture".into(),
            description: String::new(),
            status: "active".into(),
            root_path: Some(root.canonicalize().unwrap().display().to_string()),
            site_url: None,
            repo_url: None,
            notes: String::new(),
            metadata_json: serde_json::json!({}),
            graph_entity_id: None,
            tags: vec![],
            created_at: String::new(),
            updated_at: String::new(),
            last_opened_at: String::new(),
        }
    }

    #[test]
    fn static_supported_routes_are_source_declared_with_explicit_framework_rules() {
        assert_eq!(
            route_from_source_path("src/app/page.tsx"),
            Some((
                "src/app/page.tsx".into(),
                "next-app",
                "/".into(),
                RouteSurface::Page
            ))
        );
        assert_eq!(
            route_from_source_path("app/api/checkout/route.ts"),
            Some((
                "app/api/checkout/route.ts".into(),
                "next-app",
                "/api/checkout".into(),
                RouteSurface::ApiEndpoint
            ))
        );
        assert_eq!(
            route_from_source_path("pages/to/candi.tsx"),
            Some((
                "pages/to/candi.tsx".into(),
                "next-pages",
                "/to/candi".into(),
                RouteSurface::Page
            ))
        );
        assert_eq!(
            route_from_source_path("pages/api/download.ts"),
            Some((
                "pages/api/download.ts".into(),
                "next-pages",
                "/api/download".into(),
                RouteSurface::ApiEndpoint
            ))
        );
        assert_eq!(
            route_from_source_path("pages/api.ts"),
            Some((
                "pages/api.ts".into(),
                "next-pages",
                "/api".into(),
                RouteSurface::Page
            ))
        );
        assert_eq!(
            route_from_source_path("src/pages/about/index.astro"),
            Some((
                "src/pages/about/index.astro".into(),
                "astro",
                "/about".into(),
                RouteSurface::Page
            ))
        );
    }

    #[test]
    fn cta_parser_accepts_only_one_literal_single_line_anchor() {
        let supported = r#"<a href="/api/download" onClick={() => trackEvent("download_click")}>Download guide</a>"#;
        let parsed = parse_static_cta_line(supported).unwrap();
        assert_eq!(parsed.href, "/api/download");
        assert_eq!(parsed.event_name, "download_click");
        assert_eq!(parsed.text, "Download guide");
        assert_eq!(count_anchor_openers(supported), 1);
        assert_eq!(count_anchor_openers("<a\thref=\"/other\">x</a>"), 1);
        assert!(parse_static_cta_line("<a\thref=\"/other\">x</a>").is_none());
        assert_eq!(
            count_anchor_openers("<a href=\"/ok\">ok</a>\n<a\n href=\"/multiline\">bad</a>"),
            2
        );
        assert!(parse_static_cta_line("{/* <a href=\"/fake\">fake</a> */}").is_none());
        assert!(parse_static_cta_line("<a href={destination} onClick={handler}>x</a>").is_none());
        assert_eq!(
            count_anchor_openers(&format!(
                "{supported}\n{{/* <a href=\"/fake\">fake</a> */}}"
            )),
            2
        );
        assert_eq!(
            count_anchor_openers(&format!(
                "{supported}\nconst sample = `<a href=\"/fake\">fake</a>`;"
            )),
            2
        );
    }

    #[test]
    fn dynamic_private_group_intercept_and_unsupported_files_are_not_routes() {
        for path in [
            "app/[slug]/page.tsx",
            "app/(marketing)/page.tsx",
            "app/_private/page.tsx",
            "app/@modal/page.tsx",
            "app/(.)checkout/page.tsx",
            "app/api/download/route.tsx",
            "pages/_app.tsx",
            "pages/api/download.tsx",
            "src/pages/[slug].astro",
            "src/app/nested/component.tsx",
            "pages/../secret.tsx",
            "website/app/page.tsx",
        ] {
            assert_eq!(route_from_source_path(path), None, "{path}");
        }
    }

    #[test]
    fn source_context_reports_unavailable_roots_explicitly() {
        let source = SourceEvidenceContext::unavailable("not a Git worktree");
        assert!(source.render().contains("not a Git worktree"));
        assert!(source.routes.is_empty());
    }

    #[tokio::test]
    async fn registered_non_git_root_does_not_fall_back_to_historical_paths() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("app/to/candi")).unwrap();
        std::fs::write(tmp.path().join("app/to/candi/page.tsx"), "export {}\n").unwrap();

        let evidence = collect_source_evidence(&project_at(tmp.path())).await;
        assert!(evidence.base_commit.is_none());
        assert!(evidence.routes.is_empty());
        assert!(evidence
            .unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("Git worktree")));
        assert!(evidence
            .render()
            .contains("No current routes or emitters may be inferred"));
    }

    #[tokio::test]
    async fn untracked_or_ignored_event_contracts_are_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.email", "grow-test@example.invalid"]);
        git(root, &["config", "user.name", "Grow test"]);
        std::fs::create_dir_all(root.join("app/api/checkout")).unwrap();
        std::fs::create_dir_all(root.join(".permagent")).unwrap();
        std::fs::write(
            root.join("app/api/checkout/route.ts"),
            "trackEvent(\"checkout_started\");\n",
        )
        .unwrap();
        std::fs::write(root.join(".gitignore"), ".permagent/growth-evidence.json\n").unwrap();
        git(root, &["add", "app", ".gitignore"]);
        git(root, &["commit", "-qm", "tracked endpoint"]);
        std::fs::write(
            root.join(".permagent/growth-evidence.json"),
            r#"{"schemaVersion":1,"eventContracts":[{"id":"fake","name":"checkout_started","journey":"paid_checkout","stage":"start","sourceKind":"server","route":"/api/checkout","emitter":{"path":"app/api/checkout/route.ts","line":1}}]}"#,
        )
        .unwrap();

        let evidence = collect_source_evidence(&project_at(root)).await;
        assert_eq!(evidence.routes.len(), 1);
        assert!(evidence.events.is_empty());
        assert!(evidence
            .render()
            .contains("does not establish that the project has no tracking"));
    }

    #[tokio::test]
    async fn collector_admits_only_tracked_static_routes_and_owner_contract_call_sites() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.email", "grow-test@example.invalid"]);
        git(root, &["config", "user.name", "Grow test"]);
        std::fs::create_dir_all(root.join("app/to/candi")).unwrap();
        std::fs::create_dir_all(root.join("app/api/download")).unwrap();
        std::fs::create_dir_all(root.join("app/api/checkout")).unwrap();
        std::fs::create_dir_all(root.join(".permagent")).unwrap();
        std::fs::write(
            root.join("app/to/candi/page.tsx"),
            "<a href=\"/api/download\" onClick={() => trackEvent(\"download_click\")}>Download guide</a>\ntrackEvent(\"buy_click\");\n",
        )
        .unwrap();
        std::fs::write(
            root.join("app/api/download/route.ts"),
            "trackEvent(\"download\");\n",
        )
        .unwrap();
        std::fs::write(
            root.join("app/api/checkout/route.ts"),
            "trackEvent(\"checkout_started\");\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".permagent/growth-evidence.json"),
            r#"{"schemaVersion":1,"eventContracts":[
              {"id":"browser-download","name":"download_click","journey":"free_download","stage":"click","sourceKind":"browser","route":"/to/candi","emitter":{"path":"app/to/candi/page.tsx","line":1}},
              {"id":"browser-buy","name":"buy_click","journey":"paid_checkout","stage":"click","sourceKind":"browser","route":"/to/candi","emitter":{"path":"app/to/candi/page.tsx","line":2}},
              {"id":"mislinked-completion","name":"checkout_complete","journey":"paid_checkout","stage":"complete","sourceKind":"browser","route":"/to/candi","emitter":{"path":"app/to/candi/page.tsx","line":2}},
              {"id":"server-download","name":"download","journey":"free_download","stage":"download","sourceKind":"server","route":"/api/download","emitter":{"path":"app/api/download/route.ts","line":1}},
              {"id":"checkout-start","name":"checkout_started","journey":"paid_checkout","stage":"start","sourceKind":"server","route":"/api/checkout","emitter":{"path":"app/api/checkout/route.ts","line":1}}
            ]}"#,
        )
        .unwrap();
        git(root, &["add", "app", ".permagent/growth-evidence.json"]);
        git(root, &["commit", "-qm", "fixture source"]);
        let tracked_route = root.join("app/to/candi/page.tsx");
        let committed_route = std::fs::read_to_string(&tracked_route).unwrap();
        std::fs::write(
            &tracked_route,
            format!("{committed_route}// working-tree edit\n"),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("app/to/untracked")).unwrap();
        std::fs::write(root.join("app/to/untracked/page.tsx"), "secret;\n").unwrap();

        let project = project_at(root);
        let evidence = collect_source_evidence(&project).await;
        let rendered_source = evidence.render();
        assert!(rendered_source.contains("working-tree source declarations based on Git HEAD"));
        assert!(rendered_source.contains("bytes may differ from HEAD"));
        let route_fact = evidence
            .routes
            .iter()
            .find(|route| route.route == "/to/candi")
            .unwrap();
        assert_eq!(
            Some(route_fact.base_commit.as_str()),
            evidence.base_commit.as_deref()
        );
        assert_eq!(evidence.routes.len(), 3);
        assert!(evidence
            .routes
            .iter()
            .any(|route| route.route == "/to/candi"));
        assert!(!evidence
            .routes
            .iter()
            .any(|route| route.route.contains("untracked")));
        assert_eq!(evidence.events.len(), 4);
        assert_eq!(evidence.copies.len(), 1);
        assert_eq!(evidence.copies[0].route, "/to/candi");
        assert_eq!(evidence.copies[0].journey, "free_download");
        assert_eq!(evidence.copies[0].event_name, "download_click");
        assert_eq!(evidence.copies[0].href, "/api/download");
        assert_eq!(evidence.copies[0].current_text, "Download guide");
        assert!(!evidence
            .events
            .iter()
            .any(|event| event.id == "mislinked-completion"));
        let browser_download = evidence
            .events
            .iter()
            .find(|event| event.id == "browser-download")
            .unwrap();
        let server_download = evidence
            .events
            .iter()
            .find(|event| event.id == "server-download")
            .unwrap();
        assert_eq!(browser_download.journey, "free_download");
        assert_eq!(browser_download.source_kind, "browser");
        assert_eq!(server_download.journey, "free_download");
        assert_eq!(server_download.source_kind, "server");
        assert_ne!(browser_download.name, server_download.name);
        let browser_buy = evidence
            .events
            .iter()
            .find(|event| event.id == "browser-buy")
            .unwrap();
        let checkout_start = evidence
            .events
            .iter()
            .find(|event| event.id == "checkout-start")
            .unwrap();
        assert_eq!(browser_buy.journey, "paid_checkout");
        assert_eq!(browser_buy.stage, "click");
        assert_eq!(checkout_start.journey, "paid_checkout");
        assert_eq!(checkout_start.stage, "start");
        assert!(evidence.is_current(&project).await);

        let route_id = "source-route:app/to/candi/page.tsx";
        let summary = super::super::growth_actions::AnalyticsSummary {
            pageviews: 42,
            top_pages: vec![("/to/candi".into(), 19)],
            top_events: vec![
                ("download_click".into(), 7),
                ("download".into(), 6),
                ("buy_click".into(), 2),
                ("checkout_started".into(), 1),
            ],
            ..Default::default()
        };
        let context = super::super::growth_evidence::EvidenceContext::from_summary_and_source(
            &summary, &evidence,
        );
        let reply = serde_json::json!({"actions":[{
            "claimKind":"route_measurement_review",
            "factIds":[route_id, "analytics.path_pageviews.0"],
            "operation":"review_source_declared_route",
            "routeId":route_id,
            "route":null,"event":null,"journey":null,"outcomeMetric":null,
            "targetMetric":null,"targetDir":null
        }]});
        let (actions, rejected) =
            super::super::growth_evidence::admit_reply(&reply.to_string(), &context);
        assert_eq!(rejected, 0);
        assert_eq!(actions.len(), 1);
        assert_eq!(
            actions[0].title,
            "Review source-declared page route /to/candi"
        );
        assert_eq!(actions[0].action_mode, "review_only");
        assert!(actions[0].target_metric.is_none());
        assert!(actions[0]
            .evidence
            .contains("Deployment and HTTP behavior are unknown."));
        assert!(actions[0].evidence.contains("observed working-tree file"));
        assert!(actions[0].evidence.contains("Git HEAD base"));
        let endpoint_reply = serde_json::json!({"actions":[{
            "claimKind":"route_measurement_review",
            "factIds":["source-route:app/api/checkout/route.ts"],
            "operation":"review_source_declared_route",
            "routeId":"source-route:app/api/checkout/route.ts",
            "route":null,"event":null,"journey":null,"outcomeMetric":null,
            "targetMetric":null,"targetDir":null
        }]});
        let (endpoint_actions, endpoint_rejected) =
            super::super::growth_evidence::admit_reply(&endpoint_reply.to_string(), &context);
        assert_eq!(endpoint_rejected, 0);
        assert_eq!(endpoint_actions.len(), 1);
        assert_eq!(
            endpoint_actions[0].title,
            "Review source-declared API endpoint /api/checkout"
        );
        assert!(endpoint_actions[0]
            .evidence
            .contains("Endpoint request counts"));
        assert!(!endpoint_actions[0].evidence.contains("pageviews"));
        let mut missing_route_reference = reply.clone();
        missing_route_reference["actions"][0]["factIds"] =
            serde_json::json!(["analytics.path_pageviews.0"]);
        assert!(super::super::growth_evidence::admit_reply(
            &missing_route_reference.to_string(),
            &context,
        )
        .0
        .is_empty());

        let event_reply = serde_json::json!({"actions":[{
            "claimKind":"event_contract_review",
            "factIds":["source-event:browser-download", "analytics.event.0"],
            "operation":"review_source_event_contract",
            "routeId":null,"route":null,"event":null,"journey":null,
            "outcomeMetric":null,"targetMetric":null,"targetDir":null
        }]});
        let (event_actions, event_rejected) =
            super::super::growth_evidence::admit_reply(&event_reply.to_string(), &context);
        assert_eq!(event_rejected, 0);
        assert_eq!(event_actions.len(), 1);
        assert_eq!(event_actions[0].action_mode, "review_only");
        assert!(event_actions[0].evidence.contains("channel `browser`"));
        assert!(event_actions[0].evidence.contains("does not link visitors"));
        assert!(event_actions[0].target_metric.is_none());
        let mut mislinked_event = event_reply;
        mislinked_event["actions"][0]["factIds"][1] =
            serde_json::Value::String("analytics.event.1".into());
        assert!(
            super::super::growth_evidence::admit_reply(&mislinked_event.to_string(), &context,)
                .0
                .is_empty()
        );

        std::fs::write(
            root.join("app/to/candi/page.tsx"),
            "trackEvent(\"download_click\");\ntrackEvent(\"buy_click\");\n// changed\n",
        )
        .unwrap();
        assert!(!evidence.is_current(&project).await);
    }

    #[tokio::test]
    async fn collector_rejects_a_tracked_route_when_a_parent_directory_becomes_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(
            &root,
            &["config", "user.email", "grow-test@example.invalid"],
        );
        git(&root, &["config", "user.name", "Grow test"]);
        std::fs::create_dir_all(root.join("app/api/download")).unwrap();
        std::fs::write(root.join("app/api/download/route.ts"), "export {}\n").unwrap();
        git(&root, &["add", "app/api/download/route.ts"]);
        git(&root, &["commit", "-qm", "tracked route"]);

        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("route.ts"), "secret route\n").unwrap();
        let canonical_root = root.canonicalize().unwrap();
        let opened = open_file_beneath(&canonical_root, Path::new("app/api/download/route.ts"))
            .expect("open original tracked file before path substitution");
        std::fs::rename(
            root.join("app/api/download"),
            root.join("app/api/download-saved"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("app/api/download")).unwrap();

        let (opened_bytes, _) = read_opened_source(opened)
            .await
            .expect("opened descriptor remains bound to the original file");
        assert_eq!(opened_bytes, b"export {}\n");
        assert!(
            read_tracked_source(&canonical_root, "app/api/download/route.ts")
                .await
                .is_none()
        );
        let evidence = collect_source_evidence(&project_at(&root)).await;
        assert!(evidence.base_commit.is_some());
        assert!(evidence.routes.is_empty());
        assert!(evidence.events.is_empty());
    }

    #[tokio::test]
    async fn collector_rejects_final_symlinks_and_fifo_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("app/api")).unwrap();
        let outside = tmp.path().join("outside.ts");
        std::fs::write(&outside, "secret sentinel\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("app/api/linked.ts")).unwrap();
        assert!(read_tracked_source(&root, "app/api/linked.ts")
            .await
            .is_none());

        let fifo = root.join("app/api/stream.ts");
        let fifo_cstr = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo_cstr is a valid NUL-terminated path under the fixture
        // root; mode is restricted to the current test user.
        let status = unsafe { libc::mkfifo(fifo_cstr.as_ptr(), 0o600) };
        assert_eq!(status, 0, "could not create FIFO fixture");
        assert!(read_tracked_source(&root, "app/api/stream.ts")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn collector_rejects_a_registered_root_that_is_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let canonical_tmp = tmp.path().canonicalize().unwrap();
        let real = canonical_tmp.join("repo");
        std::fs::create_dir_all(&real).unwrap();
        git(&real, &["init", "-q", "-b", "main"]);
        let alias = canonical_tmp.join("repo-alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();

        let mut project = project_at(&real);
        project.root_path = Some(alias.display().to_string());
        let evidence = collect_source_evidence(&project).await;
        assert!(evidence.base_commit.is_none());
        assert!(evidence
            .unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("symlink")));
    }
}
