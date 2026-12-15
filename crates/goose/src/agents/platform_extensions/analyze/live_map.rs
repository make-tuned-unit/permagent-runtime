//! Live code map: the codebase map built in-process from the tree an agent is
//! actually working in. No Brain, no daemon, no model tokens.
//!
//! ## Freshness contract (read this before "optimising" anything here)
//!
//! A goal worker's map is built from ITS OWN worktree at the moment the
//! worktree exists (`goal_engine` calls [`super::super::code_map::worker_code_map_block`]
//! right after cutting the worktree). That per-dispatch build IS the freshness
//! guarantee. Nothing may substitute a map built earlier — at harness launch,
//! for the main checkout, or for a previous dispatch — because such a map
//! misses merges that land while the harness runs, describes the main checkout
//! rather than the worktree, and never sees the worker's own edits. The launch
//! build only PRE-WARMS the process-wide parse cache below so the dispatch
//! build is cheap; it is never what a worker's map is read from.
//!
//! ## What is cached, and by what key
//!
//! - **Per-file parses** are cached process-wide by CONTENT, not by path or
//!   mtime: every fresh goal worktree gets new mtimes, so an mtime-keyed cache
//!   would re-parse the whole repo on every dispatch. In a git repo the key is
//!   the file's blob id from the index (`git ls-files -s`) plus its extension
//!   (the extension picks the grammar); a modified or untracked file is keyed
//!   by a hash of its bytes on disk. Only outside a git repo does the key fall
//!   back to (path, size, mtime). Two worktrees of the same commit therefore
//!   share every parse, and a file edited in place gets a new key and is
//!   re-parsed.
//! - **Whole maps** are remembered per canonical root together with the tree's
//!   identity — a hash over every listed path and its content key, i.e. the
//!   HEAD tree as staged in the index plus a fingerprint of modified and
//!   untracked files. A request whose identity matches reuses the assembled map
//!   without touching the parse cache; any added, deleted or edited file, or a
//!   moved HEAD, changes the identity.
//!
//! ## Which files
//!
//! In a git repo: tracked files plus untracked-but-not-ignored ones (from
//! `git ls-files`, which also yields the blob ids the cache needs), minus
//! hidden paths (a `.`-prefixed component — the same exclusion
//! [`super::AnalyzeClient::collect_files`]' walker applies), gitlinks and
//! symlinks. Outside git: `collect_files` itself (`.gitignore`/hidden aware).
//! Only files in a language the analyzer parses are parsed; lockfiles,
//! minified bundles, files over [`MAX_PARSE_BYTES`] and binaries (a NUL byte)
//! are never parsed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use super::parser::{FileAnalysis, Parser};
use super::repo_map::{self, FileTags};
use super::{format, languages, AnalyzeClient};
use crate::agents::platform_extensions::code_map;

// ── Tunables ───────────────────────────────────────────────────────────

/// Longest a dispatch waits for its worktree map. The build keeps running in
/// the background past this and fills the caches, so the next request reuses
/// it; the brief says the map is missing and why.
pub const DISPATCH_BUILD_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest a `map_query` call waits for a live build (a first query in a cold
/// process may have to parse the whole tree).
pub const MAP_QUERY_BUILD_TIMEOUT: Duration = Duration::from_secs(30);
/// The operator's map budget knob, shared with the coding harness's own
/// session-start map (`goose-cli`'s `session/builder.rs`). 0 disables maps.
pub const REPO_MAP_TOKENS_KEY: &str = "PERMAGENT_CODING_REPO_MAP_TOKENS";
/// Default budget, in tokens, for a goal worker's WHOLE map block (J4,
/// 2026-09-29: was 4,096 — 16.3k characters, about 85% of every benchmark
/// worker's brief, while only the first "Start here" entry mattered). The
/// block now carries only the goal's files and their neighbours; `map_query`
/// answers the rest. [`REPO_MAP_TOKENS_KEY`] still overrides it.
pub const DEFAULT_MAP_TOKENS: usize = 1_500;
/// The module's chars-per-token heuristic (the one `RepoMap` budgets with).
pub const CHARS_PER_TOKEN: usize = 4;
/// Most "Start here" files a default-profile brief lists (was 12).
pub const START_HERE_MAX: usize = 5;
/// Most "Start here" files a compact-profile brief lists.
pub const START_HERE_MAX_COMPACT: usize = 4;
/// A "Start here" entry (other than a file the goal names) is listed only
/// when its score is at least this percentage of the top entry's score.
pub const START_HERE_RELATIVE_THRESHOLD_PCT: u64 = 40;
/// Files larger than this are never parsed. Generous on purpose: a large
/// hand-written module (multi-megabyte ones exist) is often the one
/// a worker most needs mapped; minified bundles are excluded by name instead,
/// and binaries by content.
pub const MAX_PARSE_BYTES: u64 = 4 * 1024 * 1024;
/// Most identifiers fed to the ranker as "mentioned".
const MAX_MENTIONED: usize = 32;
/// Below this many spare characters the ranked section is left out rather
/// than rendered as a stub.
const MIN_RANKED_CHARS: usize = 160;
/// Parse-cache size bound; the cache is cleared (not grown) past it.
const PARSE_CACHE_MAX_ENTRIES: usize = 200_000;
/// Distinct roots whose assembled map is remembered. Each holds its own copy
/// of the tag index (the parses themselves are shared), so keep this small:
/// the next build of an evicted root re-assembles from the parse cache.
const BUILDS_MAX_ROOTS: usize = 4;

/// File names that are never parsed even when their extension is supported.
const NEVER_PARSE_NAMES: &[&str] = &[
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "Cargo.lock",
    "poetry.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
    "bun.lockb",
];

/// Goal words that never locate anything by themselves. Deliberately small:
/// how informative a word is for PATHS is measured per repo instead (see
/// [`PATH_TERM_COMMON_SHARE`]), not guessed from a list.
const PATH_TERM_STOPWORDS: &[&str] = &[
    "should", "would", "could", "must", "need", "needs", "only", "each", "some", "more", "than",
    "then", "does", "after", "before", "where", "what", "because", "still", "test", "tests",
];

/// A goal word matching more than this share of the repo's file paths (or
/// more than [`PATH_TERM_COMMON_FLOOR`] files, whichever is larger) is a
/// directory-level word — "page" under `pages/`, "src" — that names a
/// neighbourhood, not a file. It may add weight to a file that qualified for
/// another reason but never qualifies one by itself. 12%: once a word covers
/// more than about one file in eight it no longer narrows where to look; the
/// floor keeps small repos, where any word covers a large share, usable.
const PATH_TERM_COMMON_SHARE: f64 = 0.12;
const PATH_TERM_COMMON_FLOOR: usize = 3;

/// Symbol names that say nothing about a goal even when a goal word equals
/// them. With [`MAX_DEFINERS`] this keeps generic names (get, set, keys,
/// page) from seeding "Start here" or steering the ranking.
const GENERIC_SYMBOL_NAMES: &[&str] = &[
    "get", "set", "new", "add", "run", "use", "make", "key", "keys", "page", "pages", "list",
    "item", "items", "data", "value", "values", "name", "type", "show", "view", "load", "save",
    "open", "read", "write", "find", "test", "main", "init", "index", "update", "create", "delete",
    "remove", "handle", "render", "start", "stop", "call", "send", "post", "fetch", "parse",
    "format", "build", "check", "clear", "close", "reset", "apply", "default", "from", "into",
    "next", "size", "text", "link", "home", "app", "config",
];

/// A name defined in more files than this is ambiguous: a goal word matching
/// it, or a reference through it, carries no signal about which file matters.
const MAX_DEFINERS: usize = 3;
/// Symbols listed per file in the brief's ranked section (most-referenced
/// first, "+N more" after), so one large file cannot take the budget.
pub const SYMBOLS_PER_FILE: usize = 12;
/// One-hop neighbours of the "Start here" files shown in the ranked section.
const NEIGHBOURS_MAX: usize = 8;

/// Most literal strings taken from a goal (URL slugs, quoted text, …).
const LITERALS_MAX: usize = 8;
/// Content hits kept per literal; the scan stops once every literal has these.
const LITERAL_HITS_MAX: usize = 8;
/// Text files larger than this are neither searched for goal literals nor
/// offered as "Start here" (parsed source files are exempt: they are code).
pub const TEXT_FILE_MAX_BYTES: u64 = 512 * 1024;
/// Total bytes one literal scan may read.
const LITERAL_SCAN_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Most identifier-shaped goal tokens (`utm_source`, `permagentAnalyticsEvents`,
/// `window.location.search`) searched for in file content and symbol names.
const IDENT_LITERALS_MAX: usize = 12;
/// Content hits kept per identifier. Larger than [`LITERAL_HITS_MAX`] so that
/// "how many files mention it" can be told apart from "mentioned by a few".
const IDENT_HITS_MAX: usize = 40;
/// An identifier (or shared prefix) mentioned in at least this share of the
/// tree's files — or [`IDENT_COMMON_FLOOR`] files, whichever is larger, and
/// never more than [`IDENT_HITS_MAX`] — is the repo's vocabulary, not a
/// pointer: its mere mention ties no file to the goal (defining or calling it
/// still does). Evidence: in the 2026-09-29 run (a 281-file Next.js app)
/// `utm_source` was mentioned by 9 files, every one relevant; a function
/// called from 20 files says nothing about which caller matters.
const IDENT_COMMON_SHARE: f64 = 0.05;
const IDENT_COMMON_FLOOR: usize = 16;
/// Shortest identifier, separators removed, searched for by content: shorter
/// ones (`is_ok`, `e-mail`) match ordinary text.
const IDENT_MIN_CHARS: usize = 6;
/// Leading words never used as a shared identifier prefix (`get_*`, `is_*`):
/// they start identifiers of every kind and point nowhere.
const PREFIX_STOPWORDS: &[&str] = &[
    "get", "set", "has", "is", "on", "use", "add", "new", "old", "the", "for", "max", "min", "num",
    "str", "int", "to", "of", "by", "can", "with", "from", "and", "not", "all", "api", "app",
    "src", "lib", "test", "tests", "default", "handle",
];
/// Score of a file defining an identifier the goal names. Above
/// 100/[`START_HERE_RELATIVE_THRESHOLD_PCT`]% of a caller's score (20), so the
/// callers of a named function stay neighbours in the symbol section rather
/// than crowding "Start here" beside its definition.
const SCORE_DEFINES: u64 = 60;
/// Score of a file whose content mentions a goal identifier it neither defines
/// nor calls (a schema column, a string key, a docs table), plus
/// [`SCORE_IDENT_EXTRA`] per further identifier (up to three).
const SCORE_IDENT_MENTION: u64 = 40;
const SCORE_IDENT_EXTRA: u64 = 20;
/// Score of a file mentioning names with the goal identifiers' shared prefix
/// (`captureUtmParams` for a goal naming `utm_source` and `utm_medium`).
const SCORE_PREFIX_MENTION: u64 = 25;
/// File extensions that make a dotted token a file name, not a property path
/// (besides every extension the analyzer parses).
const DOC_FILE_EXTENSIONS: &[&str] = &[
    "md", "mdx", "txt", "json", "yaml", "yml", "toml", "ini", "cfg", "html", "htm", "css", "scss",
    "sass", "less", "sql", "sh", "lock", "xml", "csv", "env", "log", "svg",
];
/// The line a brief carries when no file qualifies for "Start here".
pub const START_HERE_NONE_LINE: &str = "Start here: none — no file could be tied to this goal \
                                        with confidence; use `map_query` with the names in the \
                                        task.\n";
/// Extensions not worth opening to check. Only a shortcut: whether a file is
/// text is decided by its content (a NUL byte), so an unlisted binary is
/// still excluded.
const MEDIA_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "bmp", "tif", "tiff", "mp3", "mp4", "mov",
    "webm", "wav", "ogg", "pdf", "zip", "gz", "tgz", "bz2", "xz", "7z", "woff", "woff2", "ttf",
    "otf", "eot", "wasm", "so", "dylib", "dll", "exe", "bin", "jar", "class", "o", "a", "db",
    "sqlite", "psd",
];

// ── Content-keyed parse cache ─────────────────────────────────────────

/// What a per-file parse is cached under. See the module doc.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ContentKey {
    /// Git blob id from the index, plus the extension (it picks the grammar).
    Blob { oid: String, ext: String },
    /// Hash of the bytes on disk (a modified or untracked file in a repo).
    Bytes { hash: String, ext: String },
    /// Outside git only: path + size + mtime.
    Stat {
        path: PathBuf,
        size: u64,
        mtime: Option<SystemTime>,
    },
}

/// One file's parse, shared by every tree that holds identical content.
struct Parsed {
    analysis: FileAnalysis,
    tags: FileTags,
}

/// `None` records "not parseable" so a binary or oversize file is not retried.
type ParseCache = HashMap<ContentKey, Option<Arc<Parsed>>>;

static PARSE_CACHE: LazyLock<Mutex<ParseCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static BUILDS: LazyLock<Mutex<HashMap<PathBuf, LiveMap>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ── The map ────────────────────────────────────────────────────────────

/// A live map of one tree. Cheap to clone (shared buffers).
#[derive(Clone)]
pub struct LiveMap {
    /// Canonical root the map describes; every path below is relative to it.
    pub root: PathBuf,
    /// Full HEAD commit id, when the root is in a git repo with a commit.
    pub head: Option<String>,
    /// HEAD's commit time (unix seconds).
    pub head_time: Option<i64>,
    /// `Some(prefix)` inside a git repo (`""` at the repo's top level), `None`
    /// outside git.
    pub git_prefix: Option<String>,
    /// Identity of the tree this map was assembled from (see module doc).
    pub identity: String,
    /// When this exact tree state was first assembled into a map.
    pub built_at: chrono::DateTime<chrono::Utc>,
    /// Newest known change to the tree (unix seconds): HEAD's commit time or a
    /// modified/untracked file's mtime, whichever is later.
    pub tree_newest: Option<i64>,
    /// Files listed under the root (parseable or not).
    pub total_files: usize,
    /// Files that parsed into the map.
    pub parsed_files: usize,
    /// Files this particular call had to parse (cache misses). 0 on a warm build.
    pub parsed_now: usize,
    /// Every listed file, relative to `root`, `/`-separated.
    pub rel_files: Arc<Vec<String>>,
    /// Def/ref tags per parsed file, keyed by absolute path under `root`.
    pub tags: Arc<HashMap<PathBuf, FileTags>>,
    parsed: Arc<Vec<(PathBuf, Arc<Parsed>)>>,
    tree_text: Arc<OnceLock<String>>,
}

impl LiveMap {
    /// Seven-character HEAD, when there is one.
    pub fn short_head(&self) -> Option<&str> {
        self.head
            .as_deref()
            .map(|h| h.get(..h.len().min(7)).unwrap_or(h))
    }

    /// "commit abc1234" / "a git repository with no commits" / "a directory
    /// that is not a git repository" — what the map was built from.
    pub fn provenance(&self) -> String {
        match (self.short_head(), &self.git_prefix) {
            (Some(sha), _) => format!("commit {sha}"),
            (None, Some(_)) => "a git repository with no commits yet".to_string(),
            (None, None) => "a directory that is not a git repository".to_string(),
        }
    }

    /// What the map's paths are relative to, in the worker's terms.
    pub fn path_base(&self) -> String {
        match self.git_prefix.as_deref().map(|p| p.trim_end_matches('/')) {
            Some("") => "the repository root".to_string(),
            Some(prefix) => format!("`{prefix}/` inside the repository"),
            None => "the project directory".to_string(),
        }
    }

    /// The tree-style structure map — the same renderer (and, over the same
    /// file set, the same text) as [`super::build_code_map`], so a slice of it
    /// reads exactly like a slice of a stored map. Rendered once per map, on
    /// first use.
    pub fn tree_text(&self) -> &str {
        self.tree_text.get_or_init(|| {
            let analyses: Vec<FileAnalysis> = self
                .parsed
                .iter()
                .map(|(abs, p)| {
                    let mut a = p.analysis.clone();
                    a.path = abs.clone();
                    a
                })
                .collect();
            format::format_structure(&analyses, &self.root, 0, self.total_files)
        })
    }
}

/// Build (or reuse) the live map of `root`. Blocking and CPU-bound: call it
/// from `spawn_blocking` (see [`build_live_map`]).
pub fn live_map(root: &Path) -> Result<LiveMap, String> {
    let listing = list_tree(root)?;

    if let Some(hit) = lock(&BUILDS)
        .get(&listing.root)
        .filter(|b| b.identity == listing.identity)
    {
        let mut hit = hit.clone();
        hit.parsed_now = 0;
        return Ok(hit);
    }

    // Resolve every candidate against the content-keyed cache; parse misses.
    let mut resolved: Vec<Option<Option<Arc<Parsed>>>> = {
        let cache = lock(&PARSE_CACHE);
        listing
            .entries
            .iter()
            .map(|e| cache.get(&e.key).cloned())
            .collect()
    };
    let misses: Vec<usize> = (0..listing.entries.len())
        .filter(|&i| resolved[i].is_none())
        .collect();
    let parsed_results: Vec<(usize, Option<Arc<Parsed>>)> = misses
        .par_iter()
        .map(|&i| (i, parse_entry(&listing.entries[i])))
        .collect();
    let parsed_now = parsed_results.iter().filter(|(_, p)| p.is_some()).count();
    {
        let mut cache = lock(&PARSE_CACHE);
        if cache.len() + parsed_results.len() > PARSE_CACHE_MAX_ENTRIES {
            cache.clear();
        }
        for (i, p) in &parsed_results {
            cache.insert(listing.entries[*i].key.clone(), p.clone());
        }
    }
    for (i, p) in parsed_results {
        resolved[i] = Some(p);
    }

    let mut parsed: Vec<(PathBuf, Arc<Parsed>)> = Vec::new();
    let mut tags: HashMap<PathBuf, FileTags> = HashMap::new();
    for (entry, slot) in listing.entries.iter().zip(resolved) {
        if let Some(Some(p)) = slot {
            tags.insert(entry.abs.clone(), p.tags.clone());
            parsed.push((entry.abs.clone(), p));
        }
    }

    let map = LiveMap {
        root: listing.root.clone(),
        head: listing.git.as_ref().and_then(|g| g.head.clone()),
        head_time: listing.git.as_ref().and_then(|g| g.head_time),
        git_prefix: listing.git.as_ref().map(|g| g.prefix.clone()),
        identity: listing.identity,
        built_at: chrono::Utc::now(),
        tree_newest: listing.tree_newest,
        total_files: listing.rel_files.len(),
        parsed_files: parsed.len(),
        parsed_now,
        rel_files: Arc::new(listing.rel_files),
        tags: Arc::new(tags),
        parsed: Arc::new(parsed),
        tree_text: Arc::new(OnceLock::new()),
    };

    let mut builds = lock(&BUILDS);
    if builds.len() >= BUILDS_MAX_ROOTS && !builds.contains_key(&map.root) {
        if let Some(oldest) = builds
            .iter()
            .min_by_key(|(_, b)| b.built_at)
            .map(|(k, _)| k.clone())
        {
            builds.remove(&oldest);
        }
    }
    builds.insert(map.root.clone(), map.clone());
    Ok(map)
}

/// [`live_map`] off the async runtime, with a bounded wait. An empty tree (no
/// parseable source) is an error here, with the reason spelled out, so every
/// caller can say why there is no map instead of silently skipping it.
pub async fn build_live_map(root: PathBuf, timeout: Duration) -> Result<LiveMap, String> {
    let shown = root.display().to_string();
    let task = tokio::task::spawn_blocking(move || live_map(&root));
    let map = match tokio::time::timeout(timeout, task).await {
        Ok(Ok(result)) => result?,
        Ok(Err(join)) => return Err(format!("the map build task failed: {join}")),
        Err(_) => {
            return Err(format!(
                "building the map of {shown} took longer than {}s (it keeps running in the \
                 background, so the next request reuses it)",
                timeout.as_secs()
            ))
        }
    };
    if map.parsed_files == 0 {
        return Err(format!(
            "no source file under {shown} is in a language the analyzer parses"
        ));
    }
    Ok(map)
}

/// The configured map budget in tokens (`PERMAGENT_CODING_REPO_MAP_TOKENS`,
/// env or config; default [`DEFAULT_MAP_TOKENS`]). 0 means maps are disabled.
pub fn configured_map_tokens() -> usize {
    crate::config::Config::global()
        .get_param::<usize>(REPO_MAP_TOKENS_KEY)
        .unwrap_or(DEFAULT_MAP_TOKENS)
}

// ── Listing ────────────────────────────────────────────────────────────

struct GitInfo {
    head: Option<String>,
    head_time: Option<i64>,
    prefix: String,
}

struct Entry {
    abs: PathBuf,
    key: ContentKey,
    /// Bytes already read while hashing (modified/untracked files).
    bytes: Option<Vec<u8>>,
}

struct Listing {
    root: PathBuf,
    git: Option<GitInfo>,
    entries: Vec<Entry>,
    rel_files: Vec<String>,
    identity: String,
    tree_newest: Option<i64>,
}

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        // Read-only: never take the index lock a worker's own git needs.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn git_info(root: &Path) -> Option<GitInfo> {
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    let prefix = String::from_utf8_lossy(&prefix).trim().to_string();
    let (head, head_time) = match git(root, &["log", "-1", "--format=%H %ct"]) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out);
            let mut parts = text.split_whitespace();
            (
                parts.next().map(str::to_string),
                parts.next().and_then(|t| t.parse::<i64>().ok()),
            )
        }
        None => (None, None),
    };
    Some(GitInfo {
        head,
        head_time,
        prefix,
    })
}

fn nul_split(bytes: &[u8]) -> impl Iterator<Item = String> + '_ {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
}

fn is_hidden(rel: &str) -> bool {
    rel.split('/').any(|c| c.starts_with('.'))
}

fn extension_of(rel: &str) -> Option<String> {
    let name = rel.rsplit('/').next()?;
    let (_, ext) = name.rsplit_once('.')?;
    Some(ext.to_string())
}

/// Whether a file is worth parsing at all (before its size/content is known).
fn parse_candidate(rel: &str) -> Option<String> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if NEVER_PARSE_NAMES.contains(&name) || name.contains(".min.") {
        return None;
    }
    let ext = extension_of(rel)?;
    languages::lang_for_ext(&ext)?;
    Some(ext)
}

fn mtime_secs(t: SystemTime) -> Option<i64> {
    t.duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn list_tree(root: &Path) -> Result<Listing, String> {
    let root =
        std::fs::canonicalize(root).map_err(|e| format!("cannot open {}: {e}", root.display()))?;
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }
    match git_info(&root) {
        Some(info) => list_git_tree(root, info),
        None => Ok(list_plain_tree(root)),
    }
}

fn list_git_tree(root: PathBuf, info: GitInfo) -> Result<Listing, String> {
    let staged = git(&root, &["ls-files", "-s", "-z"])
        .ok_or_else(|| format!("`git ls-files` failed in {}", root.display()))?;
    let modified: HashSet<String> = git(&root, &["ls-files", "-z", "-m"])
        .map(|b| nul_split(&b).collect())
        .unwrap_or_default();
    let deleted: HashSet<String> = git(&root, &["ls-files", "-z", "-d"])
        .map(|b| nul_split(&b).collect())
        .unwrap_or_default();
    let untracked: Vec<String> = git(&root, &["ls-files", "-z", "-o", "--exclude-standard"])
        .map(|b| nul_split(&b).collect())
        .unwrap_or_default();

    // path -> index blob id, for regular tracked files (no gitlinks/symlinks).
    let mut tracked: Vec<(String, Option<String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for record in nul_split(&staged) {
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or("");
        let oid = fields.next().unwrap_or("").to_string();
        let stage = fields.next().unwrap_or("0");
        if mode == "160000" || mode == "120000" || !seen.insert(path.to_string()) {
            continue;
        }
        // A conflicted entry has no single blob: hash what is on disk.
        let oid = (stage == "0" && !oid.is_empty()).then_some(oid);
        tracked.push((path.to_string(), oid));
    }

    let mut entries = Vec::new();
    let mut rel_files = Vec::new();
    let mut identity = blake3::Hasher::new();
    let mut tree_newest = info.head_time;
    let files = tracked
        .into_iter()
        .filter(|(p, _)| !deleted.contains(p))
        .chain(untracked.into_iter().map(|p| (p, None)));
    let mut listed: Vec<(String, Option<String>)> = files.filter(|(p, _)| !is_hidden(p)).collect();
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    listed.dedup_by(|a, b| a.0 == b.0);

    for (rel, oid) in listed {
        let abs = root.join(&rel);
        identity.update(rel.as_bytes());
        identity.update(b"\0");
        let candidate = parse_candidate(&rel);
        let clean_oid = oid.filter(|_| !modified.contains(&rel));
        match (candidate, clean_oid) {
            (Some(ext), Some(oid)) => {
                identity.update(oid.as_bytes());
                entries.push(Entry {
                    abs,
                    key: ContentKey::Blob { oid, ext },
                    bytes: None,
                });
            }
            (None, Some(oid)) => {
                // Clean, tracked, not parseable: its blob id is its identity.
                identity.update(oid.as_bytes());
            }
            (candidate, None) => {
                // Modified or untracked: the tree's identity must move when it
                // changes, so fingerprint it by what is on disk — its content
                // for a parse candidate, else its size and mtime.
                let meta = std::fs::metadata(&abs).ok();
                if let Some(t) = meta.as_ref().and_then(|m| m.modified().ok()) {
                    tree_newest = tree_newest.max(mtime_secs(t));
                }
                let parseable_size = meta.as_ref().is_some_and(|m| m.len() <= MAX_PARSE_BYTES);
                match (candidate, parseable_size) {
                    (Some(ext), true) => match std::fs::read(&abs) {
                        Ok(bytes) => {
                            let hash = blake3::hash(&bytes).to_hex().to_string();
                            identity.update(hash.as_bytes());
                            entries.push(Entry {
                                abs,
                                key: ContentKey::Bytes { hash, ext },
                                bytes: Some(bytes),
                            });
                        }
                        Err(_) => {
                            identity.update(b"unreadable");
                        }
                    },
                    _ => {
                        let stamp = meta.map(|m| (m.len(), m.modified().ok()));
                        identity.update(format!("{stamp:?}").as_bytes());
                    }
                }
            }
        }
        identity.update(b"\n");
        rel_files.push(rel);
    }
    identity.update(info.head.as_deref().unwrap_or("").as_bytes());

    Ok(Listing {
        root,
        git: Some(info),
        entries,
        rel_files,
        identity: identity.finalize().to_hex().to_string(),
        tree_newest,
    })
}

fn list_plain_tree(root: PathBuf) -> Listing {
    let mut files = AnalyzeClient::collect_files(&root, 0);
    files.sort();
    let mut entries = Vec::new();
    let mut rel_files = Vec::new();
    let mut identity = blake3::Hasher::new();
    let mut tree_newest: Option<i64> = None;
    for abs in files {
        let Some(rel) = rel_of(&root, &abs) else {
            continue;
        };
        let meta = std::fs::metadata(&abs).ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = meta.as_ref().and_then(|m| m.modified().ok());
        if let Some(t) = mtime {
            tree_newest = tree_newest.max(mtime_secs(t));
        }
        identity.update(format!("{rel}\0{size}\0{mtime:?}\n").as_bytes());
        if parse_candidate(&rel).is_some() && size <= MAX_PARSE_BYTES {
            entries.push(Entry {
                abs: abs.clone(),
                key: ContentKey::Stat {
                    path: abs,
                    size,
                    mtime,
                },
                bytes: None,
            });
        }
        rel_files.push(rel);
    }
    Listing {
        root,
        git: None,
        entries,
        rel_files,
        identity: identity.finalize().to_hex().to_string(),
        tree_newest,
    }
}

fn parse_entry(entry: &Entry) -> Option<Arc<Parsed>> {
    let bytes = match &entry.bytes {
        Some(b) => b.clone(),
        None => {
            if std::fs::metadata(&entry.abs).ok()?.len() > MAX_PARSE_BYTES {
                return None;
            }
            std::fs::read(&entry.abs).ok()?
        }
    };
    if bytes.iter().take(8 * 1024).any(|b| *b == 0) {
        return None; // binary
    }
    let source = String::from_utf8(bytes).ok()?;
    let analysis = Parser::new().analyze_file(&entry.abs, &source)?;
    let tags = repo_map::tags_from_analysis(&analysis);
    Some(Arc::new(Parsed { analysis, tags }))
}

/// `abs` relative to `root`, `/`-separated.
pub fn rel_of(root: &Path, abs: &Path) -> Option<String> {
    let rel = abs.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

// ── Goal focus: literals, "Start here" and mentioned identifiers ───────

/// One "Start here" file and, in a few words, why it was chosen — so the
/// worker can judge the seed instead of trusting it blindly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartHere {
    pub path: String,
    pub why: String,
}

/// Code identifiers the goal names (camelCase / snake_case tokens).
fn goal_code_identifiers(goal_text: &str) -> Vec<String> {
    let mut ids: Vec<String> =
        crate::agents::platform_extensions::orchestrator::text_code_identifiers(goal_text)
            .into_iter()
            .collect();
    ids.sort();
    ids
}

/// Whether `ident` occurs in `text` as a whole word.
fn names_word(text: &str, ident: &str) -> bool {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(ident).any(|(i, _)| {
        let before = text
            .get(..i)
            .and_then(|s| s.chars().next_back())
            .is_none_or(|c| !is_ident(c));
        let after = text
            .get(i + ident.len()..)
            .and_then(|s| s.chars().next())
            .is_none_or(|c| !is_ident(c));
        before && after
    })
}

/// A planner-supplied path resolved against the tree's files: exact, else a
/// unique `/<path>` suffix. Never a file that is not in the tree.
fn resolve_listed(raw: &str, rel_files: &[String]) -> Option<String> {
    let p = raw.trim().replace('\\', "/");
    let p = p.strip_prefix("./").unwrap_or(&p).to_string();
    if p.is_empty() {
        return None;
    }
    if rel_files.contains(&p) {
        return Some(p);
    }
    let suffix = format!("/{p}");
    let mut hits = rel_files.iter().filter(|f| f.ends_with(&suffix));
    match (hits.next(), hits.next()) {
        (Some(one), None) => Some(one.clone()),
        _ => None,
    }
}

/// Repo files the goal text names by path, in order of first mention: a path
/// token (optionally with a `:line[:col]` suffix, in backticks, quotes or
/// brackets) that resolves to a file in the tree — exactly, by a unique
/// `/<path>` suffix, or, for a longer path such as an absolute one out of a
/// traceback, the longest tree path of two or more components it ends with.
fn goal_named_files(goal_text: &str, rel_files: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in goal_text.split_whitespace() {
        let mut token = raw;
        loop {
            let next = token
                .trim_matches(|c: char| {
                    !(c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':'))
                })
                .trim_end_matches(['.', ':']);
            if next == token {
                break;
            }
            token = next;
        }
        for _ in 0..2 {
            match token.rsplit_once(':') {
                Some((head, tail))
                    if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) =>
                {
                    token = head;
                }
                _ => break,
            }
        }
        if token.contains("://") {
            continue;
        }
        let Some(name) = last_path_segment(token) else {
            continue;
        };
        let has_extension = name
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty());
        if !has_extension {
            continue;
        }
        let resolved = resolve_listed(token, rel_files).or_else(|| {
            let token = token.replace('\\', "/");
            rel_files
                .iter()
                .filter(|f| f.contains('/') && token.ends_with(&format!("/{f}")))
                .max_by_key(|f| f.len())
                .cloned()
        });
        if let Some(rel) = resolved {
            if !out.contains(&rel) {
                out.push(rel);
            }
        }
    }
    out
}

fn is_media(rel: &str) -> bool {
    extension_of(rel)
        .is_some_and(|ext| MEDIA_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8 * 1024).any(|b| *b == 0)
}

/// Whether a worker would read this file: it parsed into the map (code), or
/// it is a text file (no NUL byte in its first 8 KiB) within
/// [`TEXT_FILE_MAX_BYTES`]. Images, media and other binaries never qualify.
fn worker_readable(live: &LiveMap, rel: &str) -> bool {
    use std::io::Read;
    let abs = live.root.join(rel);
    if live.tags.contains_key(&abs) {
        return true;
    }
    if is_media(rel) {
        return false;
    }
    let Ok(meta) = std::fs::metadata(&abs) else {
        return false;
    };
    if !meta.is_file() || meta.len() > TEXT_FILE_MAX_BYTES {
        return false;
    }
    let mut head = Vec::with_capacity(8 * 1024);
    match std::fs::File::open(&abs) {
        Ok(f) => {
            if f.take(8 * 1024).read_to_end(&mut head).is_err() {
                return false;
            }
        }
        Err(_) => return false,
    }
    !looks_binary(&head)
}

fn last_path_segment(path: &str) -> Option<&str> {
    path.split('/').rfind(|s| !s.is_empty())
}

/// A URL segment specific enough to search for: a slug (two or more hyphens'
/// worth of parts) or a long single word — never a directory word like "blog".
fn distinctive_segment(seg: &str) -> bool {
    seg.split('-').filter(|p| !p.is_empty()).count() >= 3 || seg.chars().count() >= 12
}

fn is_slug(token: &str) -> bool {
    let parts: Vec<&str> = token.split('-').collect();
    parts.len() >= 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Quoted spans of two or more words (`"…"`, `'…'`, curly quotes). An
/// apostrophe inside a word ("searcher's") never opens or closes one.
fn quoted_spans(text: &str) -> Vec<String> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (start, c) = chars[i];
        let close = match c {
            '"' => '"',
            '\'' => '\'',
            '\u{201C}' => '\u{201D}',
            '\u{2018}' => '\u{2019}',
            _ => {
                i += 1;
                continue;
            }
        };
        if matches!(c, '\'' | '\u{2018}') && i > 0 && chars[i - 1].1.is_alphanumeric() {
            i += 1;
            continue;
        }
        let mut found = None;
        let mut j = i + 1;
        while j < chars.len() && j - i <= 121 {
            let cj = chars[j].1;
            if cj == '\n' {
                break;
            }
            let at_word_end = chars.get(j + 1).is_none_or(|(_, n)| !n.is_alphanumeric());
            if cj == close && (!matches!(close, '\'' | '\u{2019}') || at_word_end) {
                found = Some(j);
                break;
            }
            j += 1;
        }
        match found {
            Some(j) => {
                let inner = text
                    .get(start + c.len_utf8()..chars[j].0)
                    .unwrap_or("")
                    .trim();
                if inner.contains(' ') {
                    out.push(inner.to_string());
                }
                i = j + 1;
            }
            None => i += 1,
        }
    }
    out
}

/// Concrete strings the goal names, for a content search: URL paths' last
/// segment (when it is a slug or otherwise specific), slugs (3+ hyphenated
/// parts), file paths, quoted strings of two or more words, and backticked
/// text. Deduplicated (case-insensitively), 4–120 chars, at most
/// [`LITERALS_MAX`], most specific kinds first.
pub fn goal_literals(goal_text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: &str| {
        let s = s.trim();
        let n = s.chars().count();
        if (4..=120).contains(&n) && !out.iter().any(|o| o.eq_ignore_ascii_case(s)) {
            out.push(s.to_string());
        }
    };
    for raw in goal_text.split_whitespace() {
        let t = raw
            .trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')))
            .trim_end_matches('.');
        if t.is_empty() {
            continue;
        }
        let url_path = match t.split_once("://") {
            Some((_, rest)) => Some(rest.find('/').and_then(|p| rest.get(p..)).unwrap_or("")),
            None if t.starts_with('/') => Some(t),
            None => None,
        };
        if let Some(path) = url_path {
            if let Some(seg) = last_path_segment(path).filter(|s| distinctive_segment(s)) {
                push(seg);
            }
            continue;
        }
        let is_file_path = t.contains('/')
            && last_path_segment(t).is_some_and(|name| name.contains('.') && !name.ends_with('.'));
        if is_file_path || is_slug(t) {
            push(t);
        }
    }
    for q in quoted_spans(goal_text) {
        push(&q);
    }
    for (i, part) in goal_text.split('`').enumerate() {
        if i % 2 == 1 && !part.contains('\n') {
            push(part);
        }
    }
    out.truncate(LITERALS_MAX);
    out
}

/// What kind of identifier-shaped goal token a [`GoalIdent`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdentKind {
    /// A code name: snake_case, camelCase/PascalCase or kebab-case.
    Name,
    /// A property path such as `window.location.search`.
    DotPath,
    /// The leading word several of the goal's names share (`utm` of `utm_*`).
    Prefix,
}

/// An identifier-shaped goal token, searched for in file content (in every
/// naming convention) and in symbol names. Its parts are never goal words
/// for path matching: `utm_term` must not find `terms/page.tsx`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GoalIdent {
    /// As the goal wrote it (a prefix: the shared word).
    text: String,
    /// Lowercase with `_`/`-` removed — the form snake_case, camelCase and
    /// kebab-case spellings share (`utmsource`).
    norm: String,
    /// Case-insensitive content regex covering the spellings.
    pattern: String,
    kind: IdentKind,
}

/// A whitespace token stripped of surrounding punctuation, keeping the
/// characters identifiers and property paths are made of.
fn ident_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')))
        .trim_end_matches('.')
        .trim_matches(|c: char| matches!(c, '-' | '_'))
}

/// `utm_source` / `utmSource` / `utm-source` / `UTMSource` → `["utm", "source"]`.
fn ident_words(token: &str) -> Vec<String> {
    let chars: Vec<char> = token.chars().collect();
    let mut words = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '_' | '-') {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let boundary = c.is_ascii_uppercase()
            && i > 0
            && (chars[i - 1].is_ascii_lowercase()
                || chars[i - 1].is_ascii_digit()
                || (chars[i - 1].is_ascii_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase())));
        if boundary && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Lowercase with `_` and `-` removed: the spelling-independent form.
fn norm_ident(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// `utm-source`, `answer-engine`: two or more alphanumeric parts joined by
/// hyphens, at least two of them with a letter (never a date like 2026-09-29).
fn is_kebab_ident(t: &str) -> bool {
    let parts: Vec<&str> = t.split('-').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        && parts
            .iter()
            .filter(|p| p.chars().any(|c| c.is_ascii_alphabetic()))
            .count()
            >= 2
}

fn is_file_extension(ext: &str) -> bool {
    let ext = ext.to_ascii_lowercase();
    languages::lang_for_ext(&ext).is_some() || DOC_FILE_EXTENSIONS.contains(&ext.as_str())
}

/// `window.location.search`: two or more identifier segments joined by dots,
/// eight or more characters, and not a file name (`utm.ts`, `Next.js`).
fn is_dot_path(t: &str) -> bool {
    let segs: Vec<&str> = t.split('.').collect();
    segs.len() >= 2
        && t.len() >= 8
        && segs.iter().all(|s| {
            s.len() >= 2
                && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        && !segs.last().is_some_and(|ext| is_file_extension(ext))
}

/// Whether a (trimmed) token is identifier-shaped: a property path, a kebab
/// name, or one holding a snake_case/camelCase name.
fn is_identifier_token(t: &str) -> bool {
    !t.contains('/')
        && (is_dot_path(t)
            || is_kebab_ident(t)
            || !crate::agents::platform_extensions::orchestrator::text_code_identifiers(t)
                .is_empty())
}

/// The content regex for a code name's words: every separator optional, so
/// `utm[_-]?source` (case-insensitive) finds `utm_source`, `utmSource`,
/// `UTM_SOURCE` and `utm-source`.
fn words_pattern(words: &[String]) -> String {
    words
        .iter()
        .map(|w| regex::escape(w))
        .collect::<Vec<_>>()
        .join("[_-]?")
}

/// The content regex for a shared prefix: the word at the start of a name
/// (`utm_…`, `utm-…`, `utmX…`, `UTM_…`, `Utm…`) or inside a camelCase one
/// (`captureUtmParams`) — never inside an ordinary word (`outmoded`).
fn prefix_pattern(word: &str) -> String {
    let lower = regex::escape(&word.to_ascii_lowercase());
    let upper = regex::escape(&word.to_ascii_uppercase());
    let mut title = word.to_ascii_lowercase();
    if let Some(first) = title.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    let title = regex::escape(&title);
    format!("(?-i:(?:\\A|[^A-Za-z0-9])(?:{lower}|{upper}|{title})[-_A-Z]|[a-z0-9]{title}[A-Z_])")
}

/// `map_query` (Q1f): the lowercase spellings of an identifier-shaped query
/// term across naming conventions — `utm_source` / `utmSource` →
/// `utm_source`, `utmsource`, `utm-source`; a property path as written — or
/// empty for a plain word or phrase, whose parts are matched as usual.
pub(crate) fn identifier_spellings(term: &str) -> Vec<String> {
    let t = ident_token(term.trim());
    if t.is_empty() || t.contains(char::is_whitespace) || !is_identifier_token(t) {
        return Vec::new();
    }
    if is_dot_path(t) {
        return vec![t.to_lowercase()];
    }
    if t.contains('.') {
        return Vec::new();
    }
    let words = ident_words(t);
    if words.len() < 2 {
        return Vec::new();
    }
    vec![words.join("_"), words.concat(), words.join("-")]
}

/// The goal's identifier-shaped tokens, in order of first mention: code names
/// (snake_case, camelCase/PascalCase, kebab-case) of [`IDENT_MIN_CHARS`] or
/// more, property paths, and — when two or more names share a distinctive
/// first word — that prefix. Tokens [`goal_literals`] already holds are left
/// to it. At most [`IDENT_LITERALS_MAX`] names, plus up to two prefixes.
fn goal_identifiers(goal_text: &str) -> Vec<GoalIdent> {
    let literals: Vec<String> = goal_literals(goal_text)
        .iter()
        .map(|l| l.to_lowercase())
        .collect();
    let mut out: Vec<GoalIdent> = Vec::new();
    let mut first_words: Vec<(String, usize)> = Vec::new();
    for raw in goal_text.split_whitespace() {
        let t = ident_token(raw);
        if t.is_empty() || t.contains('/') || literals.contains(&t.to_lowercase()) {
            continue;
        }
        if is_dot_path(t) {
            let norm = t.to_lowercase();
            if !out.iter().any(|o| o.norm == norm) {
                out.push(GoalIdent {
                    text: t.to_string(),
                    norm,
                    pattern: regex::escape(t),
                    kind: IdentKind::DotPath,
                });
            }
            continue;
        }
        let names: Vec<String> = if is_kebab_ident(t) {
            vec![t.to_string()]
        } else {
            let mut ids: Vec<String> =
                crate::agents::platform_extensions::orchestrator::text_code_identifiers(t)
                    .into_iter()
                    .collect();
            ids.sort();
            ids
        };
        for name in names {
            let words = ident_words(&name);
            let norm: String = words.concat();
            if words.len() < 2
                || norm.chars().count() < IDENT_MIN_CHARS
                || out.iter().any(|o| o.norm == norm)
            {
                continue;
            }
            match first_words.iter_mut().find(|(w, _)| *w == words[0]) {
                Some((_, n)) => *n += 1,
                None => first_words.push((words[0].clone(), 1)),
            }
            out.push(GoalIdent {
                text: name,
                norm,
                pattern: words_pattern(&words),
                kind: IdentKind::Name,
            });
        }
    }
    out.truncate(IDENT_LITERALS_MAX);
    let prefixes: Vec<GoalIdent> = first_words
        .into_iter()
        .filter(|(w, n)| {
            *n >= 2
                && w.chars().count() >= 3
                && w.chars().all(|c| c.is_ascii_alphanumeric())
                && !PREFIX_STOPWORDS.contains(&w.as_str())
                && !out.iter().any(|o| o.norm == *w)
        })
        .take(2)
        .map(|(w, _)| GoalIdent {
            pattern: prefix_pattern(&w),
            norm: w.clone(),
            text: w,
            kind: IdentKind::Prefix,
        })
        .collect();
    out.extend(prefixes);
    out
}

/// The goal's words for PATH matching: [`code_map::goal_terms`] of the goal
/// with every identifier-shaped token left out — its parts (`term` of
/// `utm_term`, `search` of `window.location.search`) are ordinary English
/// words that match unrelated paths. Those tokens are searched for whole
/// instead ([`goal_identifiers`]).
fn plain_goal_words(goal_text: &str) -> Vec<String> {
    let kept: Vec<&str> = goal_text
        .split_whitespace()
        .filter(|raw| !is_identifier_token(ident_token(raw)))
        .collect();
    code_map::goal_terms(&kept.join(" "))
        .into_iter()
        .filter(|t| !PATH_TERM_STOPWORDS.contains(&t.as_str()))
        .collect()
}

type LiteralHits = Arc<Vec<(String, Vec<usize>)>>;
type ScanKey = (String, Vec<(String, usize)>);
static LITERAL_SCANS: LazyLock<Mutex<HashMap<ScanKey, LiteralHits>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Text files matching each pattern (a case-insensitive regex, with the most
/// files to keep for it), as `(rel path, indices of the patterns it matches)`
/// in path order. Bounded: text files only (NUL sniff), none over
/// [`TEXT_FILE_MAX_BYTES`], at most each pattern's own file count and
/// [`LITERAL_SCAN_MAX_TOTAL_BYTES`] read in all; one pass per file (a regex
/// set). Cached by (tree identity, patterns), and the identity is the same for
/// every worktree of one commit, so a re-dispatch of the same goal does not
/// read the tree again.
fn literal_hits(live: &LiveMap, patterns: &[(String, usize)]) -> LiteralHits {
    if patterns.is_empty() {
        return Arc::new(Vec::new());
    }
    let key = (live.identity.clone(), patterns.to_vec());
    if let Some(hit) = lock(&LITERAL_SCANS).get(&key) {
        return hit.clone();
    }
    let Ok(set) = regex::bytes::RegexSetBuilder::new(patterns.iter().map(|(p, _)| p.as_str()))
        .case_insensitive(true)
        .build()
    else {
        return Arc::new(Vec::new());
    };
    let caps: Vec<usize> = patterns.iter().map(|(_, cap)| *cap).collect();
    let mut counts = vec![0usize; patterns.len()];
    let mut total: u64 = 0;
    let mut hits: Vec<(String, Vec<usize>)> = Vec::new();
    for rel in live.rel_files.iter() {
        if counts.iter().zip(&caps).all(|(c, cap)| c >= cap) {
            break;
        }
        if is_media(rel) {
            continue;
        }
        let abs = live.root.join(rel);
        let Ok(meta) = std::fs::metadata(&abs) else {
            continue;
        };
        if meta.len() > TEXT_FILE_MAX_BYTES {
            continue;
        }
        if total + meta.len() > LITERAL_SCAN_MAX_TOTAL_BYTES {
            break;
        }
        total += meta.len();
        let Ok(bytes) = std::fs::read(&abs) else {
            continue;
        };
        if looks_binary(&bytes) {
            continue;
        }
        let matched: Vec<usize> = set
            .matches(&bytes)
            .into_iter()
            .filter(|&i| counts[i] < caps[i])
            .collect();
        if matched.is_empty() {
            continue;
        }
        for &i in &matched {
            counts[i] += 1;
        }
        hits.push((rel.clone(), matched));
    }
    let hits = Arc::new(hits);
    let mut scans = lock(&LITERAL_SCANS);
    if scans.len() >= 64 {
        scans.clear();
    }
    scans.insert(key, hits.clone());
    hits
}

/// Who defines and who references each name, across the map.
struct SymbolIndex<'a> {
    ref_counts: HashMap<&'a str, usize>,
    definers: HashMap<&'a str, Vec<&'a PathBuf>>,
}

impl<'a> SymbolIndex<'a> {
    fn new(live: &'a LiveMap) -> Self {
        let mut ref_counts: HashMap<&str, usize> = HashMap::new();
        let mut definers: HashMap<&str, Vec<&PathBuf>> = HashMap::new();
        for (abs, ft) in live.tags.iter() {
            for d in &ft.defs {
                let files = definers.entry(d.name.as_str()).or_default();
                if !files.contains(&abs) {
                    files.push(abs);
                }
            }
            for (name, n) in &ft.refs {
                *ref_counts.entry(name.as_str()).or_default() += n;
            }
        }
        for files in definers.values_mut() {
            files.sort();
        }
        Self {
            ref_counts,
            definers,
        }
    }

    fn refs_to(&self, name: &str) -> usize {
        self.ref_counts.get(name).copied().unwrap_or(0)
    }

    /// A name that points somewhere: defined in at most [`MAX_DEFINERS`]
    /// files and not a generic word.
    fn distinctive(&self, name: &str) -> bool {
        self.definers.get(name).map_or(0, Vec::len) <= MAX_DEFINERS
            && !GENERIC_SYMBOL_NAMES.contains(&name.to_ascii_lowercase().as_str())
    }
}

/// The goal's "Start here" files, most relevant first, at most `cap`.
///
/// A file QUALIFIES only on a strong signal, each stated next to it: its
/// content holds a literal the goal names (a URL slug, a quoted UI string —
/// "contains '…'"); its path holds such a literal or a goal identifier; it
/// defines, then calls, an identifier the goal names (matched across naming
/// conventions: `utm_source` finds `utmSource`); its content mentions a goal
/// identifier in any spelling ("mentions `…`"), or names sharing the goal
/// identifiers' distinctive prefix — neither counted for an identifier so
/// common in this repo that its mention points nowhere
/// ([`IDENT_COMMON_SHARE`]); the goal names the file by path; or the planner
/// supplied it (its skip target, or its scan's files when the goal names the
/// identifier the scan was for). Weak signals — a path matching the goal's
/// plain words (weighted by how rare each word is among this repo's paths),
/// a distinctive symbol named like a goal word — only re-order files that
/// qualified; they never qualify one. Only files a worker would read are
/// listed — parsed code or text within [`TEXT_FILE_MAX_BYTES`]; never images
/// or other binaries — and only files present in the tree now. Nothing
/// qualifies → an empty list, never padding: a wrong seed costs more than
/// none (the 2026-09-29 run's five path-word seeds cost ~20 turns).
///
/// Order: the planner's skip target (`planner_target`: path and why) first;
/// then the planner's files and the definers of the goal's identifiers, by
/// score; then other qualified files whose score is at least
/// [`START_HERE_RELATIVE_THRESHOLD_PCT`]% of the top one's; then, in any
/// slots left, files one reference away from those ("uses `x` from …").
///
/// J4: when the goal text names files by path, those files are the list (in
/// the order named, each with its reason; the planner's target after them) —
/// a named file is the strongest seed there is.
pub fn start_here(
    live: &LiveMap,
    goal_text: &str,
    planner_files: &[String],
    planner_identifiers: &[String],
    planner_target: Option<(&str, &str)>,
    cap: usize,
) -> Vec<StartHere> {
    if cap == 0 {
        return Vec::new();
    }
    let index = SymbolIndex::new(live);
    let idents = goal_identifiers(goal_text);
    // Spelling-independent form → the goal's identifier, for the symbol match.
    let by_norm: HashMap<&str, &GoalIdent> = idents
        .iter()
        .filter(|i| i.kind == IdentKind::Name)
        .map(|i| (i.norm.as_str(), i))
        .collect();
    let words: Vec<String> = plain_goal_words(goal_text);
    let word_set: HashSet<&str> = words.iter().map(String::as_str).collect();
    let literals = goal_literals(goal_text);

    #[derive(Default)]
    struct Cand {
        score: u64,
        planner: bool,
        /// A strong signal qualified it (see the doc above).
        strong: bool,
        /// It defines an identifier the goal names.
        definer: bool,
        /// (strength, reason) — the strongest reasons are shown.
        why: Vec<(u64, String)>,
    }
    let mut cands: std::collections::BTreeMap<String, Cand> = Default::default();
    let short = |s: &str| -> String {
        if s.chars().count() > 60 {
            format!("{}…", s.chars().take(59).collect::<String>())
        } else {
            s.to_string()
        }
    };

    // Symbols first: which goal identifiers each file defines or calls, so a
    // content mention of the same identifier is not counted twice.
    let mut covered: HashMap<String, HashSet<String>> = HashMap::new();
    for (abs, ft) in live.tags.iter() {
        let Some(rel) = rel_of(&live.root, abs) else {
            continue;
        };
        let mut defined: Vec<&str> = ft
            .defs
            .iter()
            .map(|d| d.name.as_str())
            .filter(|n| by_norm.contains_key(norm_ident(n).as_str()))
            .collect();
        defined.sort_unstable();
        defined.dedup();
        let defined_norms: HashSet<String> = defined.iter().map(|n| norm_ident(n)).collect();
        let mut called: Vec<&str> = ft
            .refs
            .keys()
            .map(String::as_str)
            .filter(|n| {
                let norm = norm_ident(n);
                by_norm.contains_key(norm.as_str()) && !defined_norms.contains(&norm)
            })
            .collect();
        called.sort_unstable();
        called.dedup();
        let mut worded: Vec<&str> = ft
            .defs
            .iter()
            .map(|d| d.name.as_str())
            .filter(|n| {
                !by_norm.contains_key(norm_ident(n).as_str())
                    && word_set.contains(n.to_lowercase().as_str())
                    && index.distinctive(n)
            })
            .collect();
        worded.sort_unstable();
        worded.dedup();
        if defined.is_empty() && called.is_empty() && worded.is_empty() {
            continue;
        }
        covered.insert(
            rel.clone(),
            defined_norms
                .into_iter()
                .chain(called.iter().map(|n| norm_ident(n)))
                .collect(),
        );
        let c = cands.entry(rel).or_default();
        if let Some(first) = defined.first() {
            c.score += SCORE_DEFINES * defined.len().min(3) as u64;
            c.strong = true;
            c.definer = true;
            c.why.push((SCORE_DEFINES, format!("defines `{first}`")));
        }
        if let Some(first) = called.first() {
            c.score += 20 * called.len().min(3) as u64;
            c.strong = true;
            c.why.push((20, format!("calls `{first}`")));
        }
        if let Some(first) = worded.first() {
            c.score += 10 * worded.len().min(3) as u64;
            c.why.push((10, format!("defines `{first}`")));
        }
    }

    // One content scan for the goal's literals and identifiers.
    let mut patterns: Vec<(String, usize)> = literals
        .iter()
        .map(|l| (regex::escape(l), LITERAL_HITS_MAX))
        .collect();
    patterns.extend(idents.iter().map(|i| (i.pattern.clone(), IDENT_HITS_MAX)));
    let hits = literal_hits(live, &patterns);
    let n_files = live.rel_files.len().max(1);
    let ident_common_at = IDENT_HITS_MAX
        .min(IDENT_COMMON_FLOOR.max((n_files as f64 * IDENT_COMMON_SHARE).ceil() as usize));
    let mut ident_files = vec![0usize; idents.len()];
    for (_, matched) in hits.iter() {
        for &i in matched.iter().filter(|&&i| i >= literals.len()) {
            ident_files[i - literals.len()] += 1;
        }
    }
    for (rel, matched) in hits.iter() {
        // Goal literals in file content: the strongest signal there is.
        let lit: Vec<usize> = matched
            .iter()
            .copied()
            .filter(|&i| i < literals.len())
            .collect();
        let cov = covered.get(rel);
        let mut names: Vec<&GoalIdent> = Vec::new();
        let mut prefix: Option<&GoalIdent> = None;
        for &i in matched.iter().filter(|&&i| i >= literals.len()) {
            let k = i - literals.len();
            if ident_files[k] >= ident_common_at {
                continue;
            }
            let id = &idents[k];
            match id.kind {
                IdentKind::Prefix => {
                    if prefix.is_none() {
                        prefix = Some(id);
                    }
                }
                _ if cov.is_some_and(|s| s.contains(&id.norm)) => {}
                _ => names.push(id),
            }
        }
        if lit.is_empty() && names.is_empty() && prefix.is_none() {
            continue;
        }
        let c = cands.entry(rel.clone()).or_default();
        c.strong = true;
        if let Some(&first) = lit.first() {
            c.score += 100 + 20 * (lit.len() as u64 - 1);
            c.why
                .push((100, format!("contains '{}'", short(&literals[first]))));
        }
        if let Some(first) = names.first() {
            let more = names.len() - 1;
            c.score += SCORE_IDENT_MENTION + SCORE_IDENT_EXTRA * more.min(3) as u64;
            c.why.push((
                SCORE_IDENT_MENTION,
                if more == 0 {
                    format!("mentions `{}`", short(&first.text))
                } else {
                    format!("mentions `{}` (+{more} more)", short(&first.text))
                },
            ));
        }
        if let Some(p) = prefix {
            c.score += SCORE_PREFIX_MENTION;
            c.why.push((
                SCORE_PREFIX_MENTION,
                format!("mentions `{}…` names", p.text),
            ));
        }
    }

    let lower_paths: Vec<String> = live.rel_files.iter().map(|r| r.to_lowercase()).collect();
    for (rel, lower) in live.rel_files.iter().zip(&lower_paths) {
        let squashed = norm_ident(lower);
        let hit = literals
            .iter()
            .find(|l| !l.contains(' ') && lower.contains(&l.to_lowercase()))
            .map(|l| l.as_str())
            .or_else(|| {
                idents
                    .iter()
                    .find(|i| i.kind == IdentKind::Name && squashed.contains(&i.norm))
                    .map(|i| i.text.as_str())
            });
        if let Some(lit) = hit {
            let c = cands.entry(rel.clone()).or_default();
            c.score += 80;
            c.strong = true;
            c.why.push((80, format!("path contains '{}'", short(lit))));
        }
    }

    // The planner scanned the roadmap objective's identifiers; its files are
    // seeds for THIS goal only when they qualified already or the goal names
    // the identifier too.
    let goal_names_planner_ident = planner_identifiers
        .iter()
        .find(|id| !id.is_empty() && names_word(goal_text, id));
    for raw in planner_files {
        let Some(rel) = resolve_listed(raw, &live.rel_files) else {
            continue;
        };
        if cands.get(&rel).is_some_and(|c| c.strong) {
            let c = cands.get_mut(&rel).expect("checked above");
            c.planner = true;
            c.score += 15;
            continue;
        }
        if let Some(id) = goal_names_planner_ident {
            let c = cands.entry(rel).or_default();
            c.planner = true;
            c.strong = true;
            c.score += 15;
            c.why.push((15, format!("planner scan: references `{id}`")));
        }
    }

    // Path words, weighted by rarity among THIS repo's paths (inverse
    // document frequency): a file matching two rare words beats one matching
    // a single common word. They only re-order files that qualified on a
    // strong signal; alone they qualify nothing.
    let n = lower_paths.len().max(1);
    let common_above =
        PATH_TERM_COMMON_FLOOR.max((n as f64 * PATH_TERM_COMMON_SHARE).ceil() as usize);
    let weighted: Vec<(&String, u64, bool)> = words
        .iter()
        .filter_map(|w| {
            let df = lower_paths
                .iter()
                .filter(|p| code_map::line_matches(p, std::slice::from_ref(w)))
                .count();
            (df > 0).then(|| {
                let weight = ((n as f64 / df as f64).ln() * 10.0).round().max(1.0) as u64;
                (w, weight, df <= common_above)
            })
        })
        .collect();
    for (rel, lower) in live.rel_files.iter().zip(&lower_paths) {
        let matched: Vec<&(&String, u64, bool)> = weighted
            .iter()
            .filter(|(w, _, _)| code_map::line_matches(lower, std::slice::from_ref(*w)))
            .collect();
        if matched.is_empty() || !cands.get(rel).is_some_and(|c| c.strong) {
            continue;
        }
        let gain: u64 = matched
            .iter()
            .map(|(_, weight, rare)| if *rare { *weight } else { *weight / 2 })
            .sum();
        let (best, best_weight, _) = matched
            .iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
            .copied()
            .copied()
            .expect("matched is non-empty");
        let c = cands.entry(rel.clone()).or_default();
        c.score += gain;
        c.why
            .push((best_weight.min(9), format!("path matches '{best}'")));
    }

    let reasons = |c: Cand| -> Vec<String> {
        let mut why = c.why;
        why.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut why: Vec<String> = why.into_iter().map(|(_, w)| w).take(2).collect();
        if c.planner && !why.iter().any(|w| w.starts_with("planner")) {
            why.push("also found by the planner's scan".to_string());
        }
        why
    };

    let listable = |rel: &str| live.root.join(rel).is_file() && worker_readable(live, rel);
    // The planner's skip target: the file its skip decision rests on.
    let target: Option<(String, &str)> = planner_target.and_then(|(raw, why)| {
        resolve_listed(raw, &live.rel_files)
            .filter(|rel| listable(rel.as_str()))
            .map(|rel| (rel, why))
    });
    let target_entry = |cands: &mut std::collections::BTreeMap<String, Cand>| {
        target.as_ref().map(|(rel, why)| {
            let mut why = vec![why.to_string()];
            if let Some(c) = cands.remove(rel) {
                why.extend(
                    reasons(c)
                        .into_iter()
                        .filter(|w| !w.starts_with("also found by the planner"))
                        .take(1),
                );
            }
            StartHere {
                path: rel.clone(),
                why: why.join("; "),
            }
        })
    };

    // The files the goal names by path come first — then the planner's
    // target, and nothing else.
    let named: Vec<String> = goal_named_files(goal_text, &live.rel_files)
        .into_iter()
        .filter(|rel| listable(rel.as_str()))
        .take(cap)
        .collect();
    if !named.is_empty() {
        let mut out: Vec<StartHere> = named
            .iter()
            .map(|path| {
                let mut why = vec!["named in the goal".to_string()];
                if let Some(c) = cands.remove(path) {
                    why.extend(
                        reasons(c)
                            .into_iter()
                            .filter(|w| !w.starts_with("path contains"))
                            .take(1),
                    );
                }
                StartHere {
                    path: path.clone(),
                    why: why.join("; "),
                }
            })
            .collect();
        if out.len() < cap && target.as_ref().is_some_and(|(rel, _)| !named.contains(rel)) {
            out.extend(target_entry(&mut cands));
        }
        return out;
    }

    let mut out: Vec<StartHere> = target_entry(&mut cands).into_iter().collect();
    // Only qualified files a worker would read; the planner's files and the
    // definers of the goal's identifiers lead, then the rest by score.
    let mut ranked: Vec<(String, Cand)> = cands
        .into_iter()
        .filter(|(path, c)| c.strong && listable(path.as_str()))
        .collect();
    ranked.sort_by(|(pa, a), (pb, b)| {
        let (lead_a, lead_b) = (a.planner || a.definer, b.planner || b.definer);
        lead_b
            .cmp(&lead_a)
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| b.planner.cmp(&a.planner))
            .then_with(|| pa.cmp(pb))
    });
    let top = ranked.iter().map(|(_, c)| c.score).max().unwrap_or(0);
    for (path, c) in ranked {
        if out.len() >= cap {
            break;
        }
        let lead = c.planner || c.definer;
        if !lead
            && c.score.saturating_mul(100) < top.saturating_mul(START_HERE_RELATIVE_THRESHOLD_PCT)
        {
            continue;
        }
        out.push(StartHere {
            path,
            why: reasons(c).join("; "),
        });
    }
    // Slots left: files one reference away from the qualified ones.
    if !out.is_empty() && out.len() < cap {
        let seeds: Vec<String> = out.iter().map(|s| s.path.clone()).collect();
        for (path, why) in one_hop(live, &seeds, &index) {
            if out.len() >= cap {
                break;
            }
            if listable(path.as_str()) {
                out.push(StartHere { path, why });
            }
        }
    }
    out
}

/// Files one reference away from `seeds` (root-relative): files defining a
/// distinctive name a seed calls, and files calling a distinctive name a seed
/// defines, ranked by reference count, each with the reference that ties it
/// ("uses `x` from src/a.ts", "defines `y`, used by src/b.ts").
fn one_hop(live: &LiveMap, seeds: &[String], index: &SymbolIndex<'_>) -> Vec<(String, String)> {
    let seed_abs: Vec<PathBuf> = seeds.iter().map(|s| live.root.join(s)).collect();
    let seed_set: HashSet<&PathBuf> = seed_abs.iter().collect();
    // file → (total references, strongest single tie, its reason)
    let mut found: std::collections::BTreeMap<PathBuf, (usize, usize, String)> = Default::default();
    let mut note = |abs: &PathBuf, n: usize, why: String| {
        let e = found.entry(abs.clone()).or_insert((0, 0, String::new()));
        e.0 += n;
        if n > e.1 || (n == e.1 && why < e.2) {
            e.1 = n;
            e.2 = why;
        }
    };
    for (seed, abs) in seeds.iter().zip(&seed_abs) {
        let Some(ft) = live.tags.get(abs) else {
            continue;
        };
        let mut refs: Vec<(&String, &usize)> = ft.refs.iter().collect();
        refs.sort();
        for (name, n) in refs {
            if !index.distinctive(name) {
                continue;
            }
            for definer in index.definers.get(name.as_str()).into_iter().flatten() {
                if !seed_set.contains(definer) {
                    note(definer, *n, format!("defines `{name}`, used by {seed}"));
                }
            }
        }
        let defs: std::collections::BTreeSet<&str> = ft
            .defs
            .iter()
            .map(|d| d.name.as_str())
            .filter(|name| index.distinctive(name))
            .collect();
        if defs.is_empty() {
            continue;
        }
        for name in &defs {
            let users: Vec<(&PathBuf, usize)> = live
                .tags
                .iter()
                .filter(|(other, _)| !seed_set.contains(other))
                .filter_map(|(other, oft)| Some((other, *oft.refs.get(*name)?)))
                .collect();
            // A name used from more files than the list has slots ties no
            // single one of them to the goal.
            if users.len() > START_HERE_MAX {
                continue;
            }
            for (other, n) in users {
                note(other, n, format!("uses `{name}` from {seed}"));
            }
        }
    }
    let mut ranked: Vec<(PathBuf, usize, String)> = found
        .into_iter()
        .map(|(abs, (total, _, why))| (abs, total, why))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked
        .into_iter()
        .filter_map(|(abs, _, why)| Some((rel_of(&live.root, &abs)?, why)))
        .collect()
}

/// Identifiers to bias the ranking toward: the goal's code identifiers, plus
/// symbols named like one of the goal's words — but only distinctive ones
/// (defined in at most [`MAX_DEFINERS`] files, not a generic word such as
/// get/set/keys/page), so a goal word cannot steer the ranking toward every
/// cache accessor in the repo.
pub fn mentioned_identifiers(live: &LiveMap, goal_text: &str) -> Vec<String> {
    let mut out = goal_code_identifiers(goal_text);
    let words: HashSet<String> = code_map::goal_terms(goal_text).into_iter().collect();
    if !words.is_empty() {
        let index = SymbolIndex::new(live);
        for ft in live.tags.values() {
            for d in &ft.defs {
                if words.contains(&d.name.to_lowercase()) && index.distinctive(&d.name) {
                    out.push(d.name.clone());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out.truncate(MAX_MENTIONED);
    out
}

// ── The worker-brief block ─────────────────────────────────────────────

/// Size bounds for the brief's map block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BriefMapBounds {
    /// Token budget for the WHOLE block (instruction + list + ranked map).
    pub budget_tokens: usize,
    /// Compact worker profile: hard character bound.
    pub max_chars: Option<usize>,
    /// Compact worker profile: hard line bound.
    pub max_lines: Option<usize>,
}

impl BriefMapBounds {
    /// Characters the whole block may occupy.
    pub fn char_cap(&self) -> usize {
        let by_tokens = self.budget_tokens.saturating_mul(CHARS_PER_TOKEN);
        self.max_chars.map_or(by_tokens, |c| c.min(by_tokens))
    }
}

/// The instruction line that opens the block. General, model-neutral. It
/// names the commit, never the build time, so the same tree and goal render
/// the same bytes (a re-dispatch's brief stays cacheable).
pub fn brief_instruction(provenance: &str, path_base: &str) -> String {
    format!(
        "Codebase map, built at dispatch from your worktree ({provenance}) and \
         ranked for this goal; paths are relative to {path_base}. Orient from it instead of \
         exploring: open the \"Start here\" files together in one turn (several read calls \
         in one response) before searching; for anything not shown, call `map_query` (a \
         symbol's definition and callers, or matching paths) if you have it, else run one \
         targeted search. It is a hint, not the file: read a file before editing it.\n"
    )
}

/// The one line a brief carries when there is no map, and why.
pub fn no_map_line(reason: &str) -> String {
    format!(
        "Codebase map: none for this dispatch — {reason}. Orient with a few targeted \
         searches; `map_query`, if you have it, builds a map from your working tree."
    )
}

/// Keep whole lines of `block` within `max_chars` bytes and `max_lines` lines.
pub fn fit_lines(block: &str, max_chars: usize, max_lines: Option<usize>) -> String {
    let mut out = String::new();
    for (n, line) in block.lines().enumerate() {
        if max_lines.is_some_and(|m| n >= m) || out.len() + line.len() + 1 > max_chars {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Prioritize code names from this goal. A roadmap's planner identifiers
/// can also describe sibling goals, so only promote ones named here.
fn compact_targets(goal: &str, planner: &[String], index: &SymbolIndex<'_>) -> HashSet<String> {
    let mut names: HashSet<String> = goal_code_identifiers(goal)
        .iter()
        .map(|id| norm_ident(id))
        .collect();
    names.extend(
        planner
            .iter()
            .filter(|id| !id.is_empty() && names_word(goal, id))
            .map(|id| norm_ident(id)),
    );
    // Single-word symbols are useful too, unless ambiguous or generic.
    for word in goal.split_whitespace().map(ident_token) {
        if is_kebab_ident(word) || (index.definers.contains_key(word) && index.distinctive(word)) {
            names.insert(norm_ident(word));
        }
    }
    names
}

struct CompactFile<'a> {
    targets: &'a HashSet<String>,
    bytes: usize,
    lines: usize,
}

/// Compact seed files favor the task's symbols before reference counts.
/// Keep the ordinary profile and one-hop neighbours on their original ranking.
fn file_section(
    live: &LiveMap,
    abs: &Path,
    index: &SymbolIndex<'_>,
    compact: Option<CompactFile<'_>>,
) -> Option<String> {
    let ft = live.tags.get(abs)?;
    if ft.defs.is_empty() {
        return None;
    }
    let rel = rel_of(&live.root, abs)?;
    let limit = compact.as_ref().map_or(usize::MAX, |c| c.bytes);
    let lines = compact
        .as_ref()
        .map_or(usize::MAX, |c| c.lines.saturating_sub(1)); // path
    let mut defs: Vec<_> = ft
        .defs
        .iter()
        .map(|d| {
            let targeted = compact
                .as_ref()
                .is_some_and(|c| c.targets.contains(&norm_ident(&d.name)));
            (targeted, d)
        })
        .collect();
    defs.sort_by(|(target_a, a), (target_b, b)| {
        target_b
            .cmp(target_a)
            .then_with(|| index.refs_to(&b.name).cmp(&index.refs_to(&a.name)))
            .then(a.line.cmp(&b.line))
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut out = format!("{rel}:\n");
    let mut shown = 0;
    for &(targeted, d) in defs.iter().take(SYMBOLS_PER_FILE) {
        if shown == lines {
            break;
        }
        let mut label = repo_map::def_label(d);
        let available = limit.saturating_sub(out.len() + 3); // indent and newline
        if label.len() > available && targeted {
            // A long parameter list must not hide the target's location.
            let mut short = d.clone();
            short.signature = None;
            label = repo_map::def_label(&short);
        }
        if label.len() <= available {
            out.push_str("  ");
            out.push_str(&label);
            out.push('\n');
            shown += 1;
        }
    }
    if shown == 0 {
        return None;
    }
    if defs.len() > shown && shown < lines {
        let note = format!("  +{} more\n", defs.len() - shown);
        if out.len() + note.len() <= limit {
            out.push_str(&note);
        }
    }
    Some(out)
}

/// Files one reference away from `start`: files defining a distinctive name
/// the start files call, and files calling a distinctive name the start files
/// define, weighted by reference count; at most [`NEIGHBOURS_MAX`].
fn neighbours(live: &LiveMap, start: &[PathBuf], index: &SymbolIndex<'_>) -> Vec<PathBuf> {
    let start_set: HashSet<&PathBuf> = start.iter().collect();
    let mut weight: std::collections::BTreeMap<&PathBuf, usize> = Default::default();
    let mut start_defs: HashSet<&str> = HashSet::new();
    for s in start {
        let Some(ft) = live.tags.get(s) else {
            continue;
        };
        for (name, n) in &ft.refs {
            if !index.distinctive(name) {
                continue;
            }
            for definer in index.definers.get(name.as_str()).into_iter().flatten() {
                if !start_set.contains(definer) {
                    *weight.entry(*definer).or_default() += *n;
                }
            }
        }
        for d in &ft.defs {
            if index.distinctive(&d.name) {
                start_defs.insert(d.name.as_str());
            }
        }
    }
    for (abs, ft) in live.tags.iter() {
        if start_set.contains(&abs) {
            continue;
        }
        let n: usize = start_defs
            .iter()
            .filter_map(|name| ft.refs.get(*name))
            .sum();
        if n > 0 {
            *weight.entry(abs).or_default() += n;
        }
    }
    let mut ranked: Vec<(&PathBuf, usize)> = weight.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ranked
        .into_iter()
        .take(NEIGHBOURS_MAX)
        .map(|(p, _)| p.clone())
        .collect()
}

/// Room kept at the end of the block for the "not shown" line.
const OMITTED_NOTE_RESERVE: usize = 220;

/// Render the worker brief's map block: (i) the instruction line, (ii)
/// "Start here" — or, when nothing qualifies, the one line
/// [`START_HERE_NONE_LINE`] saying so — (iii) the goal's symbol
/// map — the "Start here" files' own symbols first, in that order, then their
/// one-hop neighbours — and (iv) one line saying what was left out and that
/// `map_query` answers the rest. J4: the globally ranked remainder of the
/// repo is shown ONLY when "Start here" is empty (nothing to anchor on).
/// Never a whole-repo tree dump. Each file lists at most
/// [`SYMBOLS_PER_FILE`] symbols. The whole block stays within `bounds`, and
/// the same tree and goal render the same bytes (no build time in it). `None`
/// when the map has no parsed files, or when the budget cannot hold even the
/// instruction line. `planner_target`: see [`start_here`].
pub fn render_brief_block(
    live: &LiveMap,
    goal_text: &str,
    planner_files: &[String],
    planner_identifiers: &[String],
    planner_target: Option<(&str, &str)>,
    bounds: &BriefMapBounds,
) -> Option<String> {
    if live.parsed_files == 0 {
        return None;
    }
    let cap = bounds.char_cap();
    // The body leaves room for the closing "not shown" line when it can.
    let body_cap = if cap >= 4 * OMITTED_NOTE_RESERVE {
        cap - OMITTED_NOTE_RESERVE
    } else {
        cap
    };
    let start_cap = if bounds.max_chars.is_some() {
        START_HERE_MAX_COMPACT
    } else {
        START_HERE_MAX
    };
    let mut block = brief_instruction(&live.provenance(), &live.path_base());

    let seeds = start_here(
        live,
        goal_text,
        planner_files,
        planner_identifiers,
        planner_target,
        start_cap,
    );
    if !seeds.is_empty() {
        let label = "Start here (most relevant first — why):\n";
        let mut section = String::from(label);
        for s in &seeds {
            let line = format!("- {} — {}\n", s.path, s.why);
            if block.len() + section.len() + line.len() > body_cap {
                break;
            }
            section.push_str(&line);
        }
        if section.len() > label.len() {
            block.push_str(&section);
        }
    } else if block.len() + START_HERE_NONE_LINE.len() <= body_cap {
        // An empty list is the right answer when nothing ties a file to the
        // goal; say so rather than leave the worker wondering.
        block.push_str(START_HERE_NONE_LINE);
    }

    const RANKED_LABEL: &str = "Symbols for this goal — the \"Start here\" files first, then \
                                files they call or are called by (file, then signature:line, \
                                most-referenced first):\n";
    const REST_LABEL: &str = "Symbols across the repo (nothing above anchors this goal; file, \
                              then signature:line, most-referenced first):\n";
    let label = if seeds.is_empty() {
        REST_LABEL
    } else if bounds.max_chars.is_some() {
        "Symbols for this goal — the \"Start here\" files first, then neighbours (signature:line):\n"
    } else {
        RANKED_LABEL
    };
    let head = block.len() + label.len();
    let mut shown: HashSet<PathBuf> = HashSet::new();
    let mut neighbours_over_budget = 0usize;
    let mut rest_shown = false;
    if body_cap.saturating_sub(head) >= MIN_RANKED_CHARS {
        let index = SymbolIndex::new(live);
        let start: Vec<PathBuf> = seeds.iter().map(|s| live.root.join(&s.path)).collect();
        let near = neighbours(live, &start, &index);
        let mut ranked = String::new();
        let targets = (bounds.max_chars.is_some() && !start.is_empty())
            .then(|| compact_targets(goal_text, planner_identifiers, &index));
        // Share the compact byte and line budgets between mapped seeds. A large file
        // first in the list must not crowd out a later target. Unused space
        // rolls forward to the next file, then to the one-hop neighbours.
        let mapped: Vec<_> = start
            .iter()
            .filter(|abs| live.tags.get(*abs).is_some_and(|ft| !ft.defs.is_empty()))
            .collect();
        for (i, abs) in mapped.iter().copied().chain(near.iter()).enumerate() {
            if shown.contains(abs) {
                continue;
            }
            let compact = targets
                .as_ref()
                .filter(|_| i < mapped.len())
                .map(|targets| {
                    let left = mapped.len() - i;
                    let used =
                        block.lines().count() + label.lines().count() + ranked.lines().count();
                    CompactFile {
                        targets,
                        bytes: body_cap.saturating_sub(head + ranked.len()) / left,
                        lines: bounds.max_lines.map_or(usize::MAX, |max| {
                            // Under extreme limits prefer the first seed over a dangling path.
                            let remaining = max.saturating_sub(used);
                            (remaining / left).max(2).min(remaining)
                        }),
                    }
                });
            let Some(section) = file_section(live, abs, &index, compact) else {
                if i < mapped.len() {
                    neighbours_over_budget += 1;
                }
                continue;
            };
            if head + ranked.len() + section.len() > body_cap {
                neighbours_over_budget += 1;
                continue;
            }
            ranked.push_str(&section);
            shown.insert(abs.clone());
        }
        let spare = body_cap.saturating_sub(head + ranked.len());
        if seeds.is_empty() && spare >= MIN_RANKED_CHARS {
            // No anchor: the globally ranked map, each file capped like the
            // sections above so no single file takes what is left.
            let rest: HashMap<PathBuf, FileTags> = live
                .tags
                .iter()
                .filter(|(abs, _)| !shown.contains(*abs))
                .map(|(abs, ft)| {
                    let mut defs = ft.defs.clone();
                    defs.sort_by(|a, b| {
                        index
                            .refs_to(&b.name)
                            .cmp(&index.refs_to(&a.name))
                            .then(a.line.cmp(&b.line))
                            .then_with(|| a.name.cmp(&b.name))
                    });
                    defs.truncate(SYMBOLS_PER_FILE);
                    (
                        abs.clone(),
                        FileTags {
                            defs,
                            refs: ft.refs.clone(),
                        },
                    )
                })
                .collect();
            let mentioned = mentioned_identifiers(live, goal_text);
            ranked.push_str(&repo_map::render_ranked_tags(
                &live.root,
                &rest,
                &[],
                &mentioned,
                spare / CHARS_PER_TOKEN,
                CHARS_PER_TOKEN,
            ));
            rest_shown = true;
        }
        if !ranked.trim().is_empty() {
            block.push_str(label);
            block.push_str(&ranked);
        }
    }
    // What was left out, and where the rest comes from.
    let not_shown = live.tags.len().saturating_sub(shown.len());
    let note = if rest_shown {
        "Not shown: the rest of the repo's symbols past this budget — call `map_query` (a \
         symbol's definition and callers, or matching paths) for anything not listed here.\n"
            .to_string()
    } else {
        format!(
            "Not shown: {not_shown} other mapped file(s){} — call `map_query` (a symbol's \
             definition and callers, or matching paths) for anything not listed here.\n",
            if neighbours_over_budget > 0 {
                format!(", {neighbours_over_budget} of them related files over the map budget")
            } else {
                String::new()
            }
        )
    };
    if block.len() + note.len() <= cap {
        block.push_str(&note);
    }
    // A budget too small to hold even the instruction line yields nothing
    // rather than a map without its instruction.
    Some(fit_lines(&block, cap, bounds.max_lines)).filter(|b| b.starts_with("Codebase map"))
}

// ── map_query over the live map: symbols ───────────────────────────────

/// `map_query` for a term that names a symbol: where it is defined (file:line
/// and signature) and which files call it, in one answer, from the def/ref
/// tags the ranked map already extracted — the thing a path grep cannot give.
/// `None` when no definition has that name. Bounded by `max_chars`, cut on a
/// line boundary.
pub fn symbol_answer(live: &LiveMap, term: &str, max_chars: usize) -> Option<String> {
    let raw = term.trim().trim_matches('`');
    let ident = raw
        .rsplit("::")
        .next()
        .unwrap_or(raw)
        .rsplit('.')
        .next()
        .unwrap_or(raw)
        .trim_end_matches("()");
    if ident.is_empty() || !ident.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let find = |exact: bool| -> Vec<(String, repo_map::Def)> {
        let mut out: Vec<(String, repo_map::Def)> = live
            .tags
            .iter()
            .flat_map(|(abs, ft)| {
                let rel = rel_of(&live.root, abs).unwrap_or_default();
                ft.defs
                    .iter()
                    .filter(move |d| {
                        if exact {
                            d.name == ident
                        } else {
                            d.name.eq_ignore_ascii_case(ident)
                        }
                    })
                    .map(move |d| (rel.clone(), d.clone()))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.line.cmp(&b.1.line)));
        out
    };
    let mut defs = find(true);
    if defs.is_empty() {
        defs = find(false);
    }
    let name = defs.first()?.1.name.clone();

    let mut callers: Vec<(String, usize)> = live
        .tags
        .iter()
        .filter_map(|(abs, ft)| {
            let n = *ft.refs.get(&name)?;
            Some((rel_of(&live.root, abs)?, n))
        })
        .collect();
    callers.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut lines = vec![format!(
        "Symbol `{name}` — defined in {} place(s):",
        defs.len()
    )];
    for (rel, d) in &defs {
        lines.push(format!("  {rel}: {}", repo_map::def_label(d)));
    }
    if callers.is_empty() {
        lines.push("No parsed file calls it (it may be used only in ways the parser does not tag, e.g. as a type or import).".to_string());
    } else {
        lines.push(format!("Called from {} file(s):", callers.len()));
        for (rel, n) in &callers {
            lines.push(format!(
                "  {rel} ({n} call{})",
                if *n == 1 { "" } else { "s" }
            ));
        }
    }
    let full = lines.join("\n");
    // Leave room for the cut notice so the answer stays within `max_chars`.
    let mut out = fit_lines(&full, max_chars.saturating_sub(64), None);
    if out.len() < full.len() + 1 {
        out.push_str("[cut at the character budget — more locations exist]\n");
    }
    Some(out)
}

/// Whether a stored map should answer instead of the live one: only when it
/// is dated no earlier than the tree's newest known change (HEAD's commit time
/// or a modified/untracked file's mtime). An undated stored map, or a tree
/// whose age is unknown, never wins over a live map.
pub fn prefer_stored(stored_created_at: Option<&str>, tree_newest: Option<i64>) -> bool {
    match (stored_created_at.and_then(parse_timestamp), tree_newest) {
        (Some(stored), Some(newest)) => stored >= newest,
        _ => false,
    }
}

/// Unix seconds from an RFC 3339 or SQLite (`YYYY-MM-DD HH:MM:SS`, UTC) stamp.
pub fn parse_timestamp(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp());
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
    ] {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return Some(t.and_utc().timestamp());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn git_init(root: &Path) -> bool {
        let ok = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        ok(&["init", "-q"])
            && ok(&["add", "-A"])
            && ok(&[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "-m",
                "init",
            ])
    }

    fn bounds(tokens: usize) -> BriefMapBounds {
        BriefMapBounds {
            budget_tokens: tokens,
            max_chars: None,
            max_lines: None,
        }
    }

    /// Freshness: a file created after the first build appears in the next
    /// one (the mid-attempt case — a worker's own new file), and a deleted
    /// file drops out. Covers both the plain and the git listing.
    #[test]
    fn live_map_sees_new_files_and_drops_deleted_ones() {
        for use_git in [false, true] {
            let dir = tempdir().unwrap();
            let root = dir.path();
            write(root, "src/alpha.rs", "fn fresh_alpha_one() {}\n");
            write(root, "src/gone.rs", "fn fresh_gone_one() {}\n");
            if use_git && !git_init(root) {
                continue; // no git binary: the plain listing still ran
            }
            let first = live_map(root).unwrap();
            assert!(first.tree_text().contains("alpha.rs"));
            assert!(first.tree_text().contains("gone.rs"));

            write(root, "src/brand_new.rs", "fn fresh_brand_new_one() {}\n");
            fs::remove_file(root.join("src/gone.rs")).unwrap();
            let second = live_map(root).unwrap();
            assert_ne!(first.identity, second.identity, "git={use_git}");
            assert!(second.tree_text().contains("brand_new.rs"), "git={use_git}");
            assert!(!second.tree_text().contains("gone.rs"), "git={use_git}");
            assert!(second.rel_files.iter().any(|f| f == "src/brand_new.rs"));
        }
    }

    /// The content-keyed cache: a second worktree holding identical files
    /// parses nothing, and a file changed in place is re-parsed.
    #[test]
    fn content_keyed_cache_is_shared_across_roots_and_misses_on_edit() {
        let a = tempdir().unwrap();
        let b = tempdir().unwrap();
        // Unique bodies so no other test's cache entries can hit these.
        let body = "fn shared_cache_probe_7f3a() { shared_cache_helper_7f3a(); }\n\
                    fn shared_cache_helper_7f3a() {}\n";
        for root in [a.path(), b.path()] {
            write(root, "lib.rs", body);
            write(root, "util.py", "def shared_cache_py_7f3a():\n    pass\n");
        }
        // Outside git the key is (path, size, mtime) by design, so the
        // cross-root share is a git-repo property; without a git binary there
        // is nothing to assert.
        if !(git_init(a.path()) && git_init(b.path())) {
            return;
        }

        let cold = live_map(a.path()).unwrap();
        assert_eq!(cold.parsed_files, 2);
        let warm = live_map(b.path()).unwrap();
        assert_eq!(warm.parsed_files, 2);
        assert_eq!(
            warm.parsed_now, 0,
            "identical content in a second root must parse nothing"
        );

        write(
            b.path(),
            "lib.rs",
            "fn shared_cache_probe_7f3a() {}\nfn edited_in_place_7f3a() {}\n",
        );
        let edited = live_map(b.path()).unwrap();
        assert_eq!(edited.parsed_now, 1, "only the edited file re-parses");
        // The tree view lists files with counts, never symbol names, so a
        // stale parse would show in the symbol lookup: the new definition is
        // found and the removed one is gone.
        assert!(
            symbol_answer(&edited, "edited_in_place_7f3a", 2_000).is_some(),
            "the edited file's new definition must be in the map"
        );
        assert!(
            symbol_answer(&edited, "shared_cache_helper_7f3a", 2_000).is_none(),
            "a definition removed by the edit must leave the map"
        );
        // The untouched first root still answers from its own content.
        let untouched = live_map(a.path()).unwrap();
        assert!(symbol_answer(&untouched, "shared_cache_helper_7f3a", 2_000).is_some());
        assert!(symbol_answer(&untouched, "edited_in_place_7f3a", 2_000).is_none());
    }

    /// Ranking is task-focused: with the goal's focus file and identifier,
    /// the focused file's symbols lead an unrelated file's.
    #[test]
    fn focused_ranking_puts_the_goal_file_first() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "billing/invoice.rs",
            "fn render_invoice_rank() { total_rank(); }\nfn total_rank() {}\n",
        );
        write(
            root,
            "ui/theme.rs",
            "fn paint_theme_rank() { shade_rank(); shade_rank(); }\nfn shade_rank() {}\n",
        );
        let live = live_map(root).unwrap();
        let ranked = repo_map::render_ranked_tags(
            &live.root,
            &live.tags,
            &[live.root.join("billing/invoice.rs")],
            &["render_invoice_rank".to_string()],
            10_000,
            CHARS_PER_TOKEN,
        );
        let invoice = ranked
            .find("billing/invoice.rs")
            .expect("focused file shown");
        let theme = ranked.find("ui/theme.rs").unwrap_or(usize::MAX);
        assert!(invoice < theme, "focused file must rank first:\n{ranked}");
    }

    /// "Start here": planner files the goal points at come with their reason,
    /// the list is capped, paths are root-relative, and a planner path that
    /// is not in the tree is never listed.
    #[test]
    fn start_here_is_reasoned_capped_relative_and_never_names_a_missing_file() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "src/shipping/quote.rs",
            "pub fn quote_shipping(w: u32) -> u32 { w }\n",
        );
        for i in 0..20 {
            write(
                root,
                &format!("src/callers/caller_{i:02}.rs"),
                &format!("fn caller_{i:02}() {{ quote_shipping(1); }}\n"),
            );
        }
        write(root, "docs/unrelated.rs", "fn nothing_here() {}\n");
        let live = live_map(root).unwrap();
        let planner = vec![
            "src/callers/caller_07.rs".to_string(),
            "src/does/not/exist.rs".to_string(),
        ];
        let seeds = start_here(
            &live,
            "Add a packaging surcharge to quote_shipping",
            &planner,
            &["quote_shipping".to_string()],
            None,
            5,
        );
        assert_eq!(seeds[0].path, "src/shipping/quote.rs", "{seeds:?}");
        assert!(seeds[0].why.contains("defines `quote_shipping`"));
        // J4: the other callers score under 40% of the defining file, and a
        // name called from more files than the list has slots is no one-hop
        // tie, so they are not listed — the symbol map shows them as its
        // neighbours instead. The planner's caller is listed after the
        // definition, with its reason.
        assert_eq!(seeds.len(), 2, "threshold applied: {seeds:?}");
        assert_eq!(seeds[1].path, "src/callers/caller_07.rs", "{seeds:?}");
        assert!(seeds[1].why.contains("planner"), "{seeds:?}");
        for s in &seeds {
            assert!(!s.path.starts_with('/'), "relative: {}", s.path);
            assert!(root.join(&s.path).is_file(), "exists: {}", s.path);
            assert!(!s.why.is_empty());
        }
        assert!(!seeds.iter().any(|s| s.path.contains("does/not/exist")));
        assert!(!seeds.iter().any(|s| s.path.contains("unrelated")));

        // Nothing qualifies → an empty list, not padding.
        let none = start_here(&live, "zzzz qqqq", &[], &[], None, 5);
        assert!(none.is_empty(), "{none:?}");
    }

    /// J4: "Start here" holds at most five entries, each within 40% of the
    /// top score; a file the goal names by path (even through an absolute
    /// traceback path) comes first — and alone.
    #[test]
    fn start_here_is_capped_thresholded_and_led_by_named_files() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        for i in 0..8 {
            write(
                root,
                &format!("src/ledger/entry_{i}.rs"),
                &format!("fn post_ledger_{i}() {{ reconcile_ledger(); }}\n"),
            );
        }
        write(root, "src/ledger/core.rs", "pub fn reconcile_ledger() {}\n");
        write(root, "src/unrelated/noise.rs", "fn noise() {}\n");
        let live = live_map(root).unwrap();

        // Eight equally strong callers: capped at the default of five.
        let seeds = start_here(
            &live,
            "post_ledger_0 post_ledger_1 post_ledger_2 \
             post_ledger_3 post_ledger_4 post_ledger_5 post_ledger_6 post_ledger_7 break",
            &[],
            &[],
            None,
            START_HERE_MAX,
        );
        assert_eq!(seeds.len(), START_HERE_MAX, "{seeds:?}");

        // One strong match and weak ones (callers at under 40% of its
        // score): only the strong one.
        let seeds = start_here(
            &live,
            "reconcile_ledger drops entries in the core",
            &[],
            &[],
            None,
            START_HERE_MAX,
        );
        let paths: Vec<&str> = seeds.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, vec!["src/ledger/core.rs"], "{seeds:?}");

        // A named file — here through an absolute traceback path with a line
        // number — is the whole list, first, with its reason.
        let goal = "reconcile_ledger drops entries:\n  File \"/srv/app/src/ledger/entry_3.rs\", \
                    line 1\nsee also `src/unrelated/noise.rs:1:1`";
        let seeds = start_here(&live, goal, &[], &[], None, START_HERE_MAX);
        let paths: Vec<&str> = seeds.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["src/ledger/entry_3.rs", "src/unrelated/noise.rs"]
        );
        assert!(seeds[0].why.starts_with("named in the goal"), "{seeds:?}");
        // A named path that is not in the tree is never listed.
        let seeds = start_here(
            &live,
            "fix src/ledger/ghost.rs",
            &[],
            &[],
            None,
            START_HERE_MAX,
        );
        assert!(!seeds.iter().any(|s| s.path.contains("ghost")), "{seeds:?}");
    }

    /// J4: with an anchor, the symbol section is the "Start here" files and
    /// their neighbours only — the rest of the repo is dropped and the block
    /// says so and names `map_query`; the default budget holds; the block is
    /// byte-identical across builds.
    #[test]
    fn brief_block_drops_the_global_remainder_and_says_what_was_left_out() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "src/billing/invoice.rs",
            "pub fn invoice_total_j4() -> i64 { round_cents_j4(1) }\n",
        );
        write(
            root,
            "src/billing/round.rs",
            "pub fn round_cents_j4(x: i64) -> i64 { x }\n",
        );
        for i in 0..40 {
            write(
                root,
                &format!("src/far/module_{i:02}.rs"),
                &format!("pub fn far_away_{i:02}(a: i64) -> i64 {{ a }}\n"),
            );
        }
        let live = live_map(root).unwrap();
        let goal = "Fix invoice_total_j4 in src/billing/invoice.rs so it rounds half up";
        let block =
            render_brief_block(&live, goal, &[], &[], None, &bounds(DEFAULT_MAP_TOKENS)).unwrap();
        assert!(
            block.contains("- src/billing/invoice.rs — named in the goal"),
            "{block}"
        );
        assert!(
            block.contains("\nsrc/billing/round.rs:\n"),
            "neighbour shown: {block}"
        );
        assert!(
            !block.contains("far_away_"),
            "global remainder dropped: {block}"
        );
        assert!(
            block.contains("Not shown: ") && block.contains("map_query"),
            "{block}"
        );
        assert!(
            repo_map::estimated_tokens(&block, CHARS_PER_TOKEN) <= DEFAULT_MAP_TOKENS,
            "{block}"
        );
        assert!(!block.contains(&live.built_at.format("%Y-%m-%dT").to_string()));
        let again = render_brief_block(
            &live_map(root).unwrap(),
            goal,
            &[],
            &[],
            None,
            &bounds(DEFAULT_MAP_TOKENS),
        );
        assert_eq!(again.as_deref(), Some(block.as_str()), "byte-identical");

        // Nothing anchors the goal: the ranked repo map is the fallback.
        let unanchored = render_brief_block(
            &live,
            "zzqq wwvv",
            &[],
            &[],
            None,
            &bounds(DEFAULT_MAP_TOKENS),
        )
        .unwrap();
        assert!(
            unanchored.contains("Symbols across the repo"),
            "{unanchored}"
        );
        assert!(unanchored.contains("map_query"));
    }

    #[test]
    fn compact_map_retains_targets_in_large_files_and_tracks_worktree_edits() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let mut big = String::new();
        for i in 0..18 {
            big.push_str(&format!(
                "fn helper_for_large_configuration_bundle_and_expensive_arguments_{i:02}(x: i32) -> i32 {{ x }}\n"
            ));
        }
        big.push_str("fn charge_target(x: i32) -> i32 { x }\n");
        write(root, "src/billing.rs", &big);
        write(root, "src/cart.rs", "fn cart_target(x: i32) -> i32 { x }\n");
        let live = live_map(root).unwrap();
        let compact = BriefMapBounds {
            budget_tokens: 1_500,
            max_chars: Some(1_600),
            max_lines: Some(40),
        };
        // The target is beyond the default per-file cutoff, and the first
        // twelve signatures alone exceed the compact symbol budget.
        let goal = "Fix chargeTarget in src/billing.rs and cart_target in src/cart.rs";
        let render =
            |live: &LiveMap| render_brief_block(live, goal, &[], &[], None, &compact).unwrap();
        let block = render(&live);
        assert_eq!(block, render(&live));
        assert!(block.len() <= 1_600 && block.lines().count() <= 40);
        assert!(
            block.contains("\nsrc/billing.rs:\n  charge_target(x: i32)->i32:19\n"),
            "{block}"
        );
        assert!(
            block.contains("\nsrc/cart.rs:\n  cart_target(x: i32)->i32:1\n"),
            "{block}"
        );
        assert!(!block.contains(&root.display().to_string()));
        write(
            root,
            "src/billing.rs",
            "fn new_location(x: i32) -> i32 { x }\n",
        );
        let updated = render(&live_map(root).unwrap());
        assert!(
            updated.contains("\nsrc/billing.rs:\n  new_location(x: i32)->i32:1\n"),
            "{updated}"
        );
        assert!(!updated.contains("charge_target("));
    }

    #[test]
    fn compact_section_fits_whole_utf8_paths_and_locations_only() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "src/款.rs",
            "fn ignored_first(x: i32) -> i32 { x }\nfn update(x: i32) -> i32 { x }\n",
        );
        let live = live_map(dir.path()).unwrap();
        let index = SymbolIndex::new(&live);
        let planner = ["update".into(), "ignored_first".into()];
        let targets = compact_targets("Fix update", &planner, &index);
        let path = live.root.join("src/款.rs");
        let section = |bytes, lines| {
            file_section(
                &live,
                &path,
                &index,
                Some(CompactFile {
                    targets: &targets,
                    bytes,
                    lines,
                }),
            )
        };
        // Only the named planner identifier is relevant. Drop its argument
        // list if necessary, never the file path or the line number.
        let expected = "src/款.rs:\n  update:2\n";
        assert_eq!(section(expected.len(), 2).as_deref(), Some(expected));
        assert_eq!(section(expected.len() - 1, 2), None);
        assert_eq!(section(500, 1), None);
        assert!(section(500, 2)
            .unwrap()
            .starts_with("src/款.rs:\n  update("));
        assert!(file_section(&live, &path, &index, None)
            .unwrap()
            .starts_with("src/款.rs:\n  ignored_first("));
    }

    /// The brief block: instruction first, then the list, then the ranked
    /// map; and never over the token budget (the module's chars/token).
    #[test]
    fn brief_block_orders_its_sections_and_respects_the_budget() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let mut big = String::new();
        for i in 0..300 {
            big.push_str(&format!(
                "fn budget_symbol_{i:03}(a: i32, b: i32) -> i32 {{ budget_helper(a, b) }}\n"
            ));
        }
        big.push_str("fn budget_helper(a: i32, b: i32) -> i32 { a + b }\n");
        write(root, "src/budget_engine.rs", &big);
        let live = live_map(root).unwrap();
        let goal = "Make budget_helper saturate on overflow in the budget engine";

        let block = render_brief_block(&live, goal, &[], &[], None, &bounds(4_096)).unwrap();
        let instr = block.find("Orient from it").unwrap();
        let start = block.find("Start here").expect("a start-here list");
        let ranked = block.find("Symbols for this goal").expect("a ranked map");
        assert!(instr < start && start < ranked, "{block}");
        assert!(block.contains("map_query"));
        assert!(block.contains("read a file before editing it"));

        // Too small for the instruction line: no block at all, never a map
        // without its instruction.
        assert!(render_brief_block(&live, goal, &[], &[], None, &bounds(16)).is_none());
        for tokens in [256usize, 512, 1_024] {
            let b = render_brief_block(&live, goal, &[], &[], None, &bounds(tokens)).unwrap();
            assert!(
                repo_map::estimated_tokens(&b, CHARS_PER_TOKEN) <= tokens,
                "{tokens}-token budget exceeded: {}",
                repo_map::estimated_tokens(&b, CHARS_PER_TOKEN)
            );
        }
        let compact = BriefMapBounds {
            budget_tokens: 4_096,
            max_chars: Some(1_600),
            max_lines: Some(40),
        };
        let b = render_brief_block(&live, goal, &[], &[], None, &compact).unwrap();
        assert!(b.len() <= 1_600 && b.lines().count() <= 40, "{b}");
        assert!(
            b.starts_with("Codebase map"),
            "instruction survives the cut"
        );
    }

    /// `map_query` for a symbol: definition with its line and signature, plus
    /// the files that call it — in one answer.
    #[test]
    fn symbol_answer_returns_definition_and_callers() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "src/core.rs",
            "fn validate_symq(x: i32) -> bool { x > 0 }\n",
        );
        write(
            root,
            "src/a.rs",
            "fn a_symq() { validate_symq(1); validate_symq(2); }\n",
        );
        write(root, "src/b.rs", "fn b_symq() { validate_symq(3); }\n");
        let live = live_map(root).unwrap();
        let out = symbol_answer(&live, "validate_symq", 2_000).unwrap();
        assert!(
            out.contains("src/core.rs: validate_symq(x: i32)->bool:1"),
            "{out}"
        );
        assert!(out.contains("src/a.rs (2 calls)"), "{out}");
        assert!(out.contains("src/b.rs (1 call)"), "{out}");
        assert!(symbol_answer(&live, "no_such_symbol_symq", 2_000).is_none());
    }

    /// Images and other binaries never seed "Start here", whatever their
    /// name matches; text content files may.
    #[test]
    fn start_here_never_lists_images_or_binaries() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        // A JPEG header (has NUL bytes) and a binary with an unlisted extension.
        let jpeg: &[u8] = &[
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00,
        ];
        let path = root.join("public/hero/hero-banner.jpg");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, jpeg).unwrap();
        fs::write(root.join("public/hero/hero-banner.dat"), [1u8, 0, 2, 0, 3]).unwrap();
        write(root, "content/hero-banner.md", "# Hero banner copy\n");
        write(root, "src/app.rs", "fn app_main_bin() {}\n");
        let live = live_map(root).unwrap();
        // The goal names the kebab-case slug, so the path holding it
        // qualifies (a plain-word path match alone would not).
        let seeds = start_here(&live, "Rewrite the hero-banner copy", &[], &[], None, 12);
        assert!(!seeds.is_empty(), "the text file qualifies");
        for s in &seeds {
            assert!(
                !s.path.ends_with(".jpg") && !s.path.ends_with(".dat"),
                "binary seeded: {seeds:?}"
            );
        }
        assert!(
            seeds.iter().any(|s| s.path == "content/hero-banner.md"),
            "{seeds:?}"
        );
    }

    /// Q1 (2026-09-29): a path word — common ("page" under pages/) or rare
    /// ("checkout") — never qualifies a file by itself; among files that
    /// qualified on a strong signal, a rare path word puts its file first.
    #[test]
    fn a_path_word_alone_never_qualifies_a_file_but_reorders_qualified_ones() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        for i in 0..10 {
            write(
                root,
                &format!("src/pages/view_{i:02}.rs"),
                &format!("fn idf_view_{i:02}() {{}}\n"),
            );
        }
        write(root, "src/checkout_flow.rs", "fn idf_flow() {}\n");
        let live = live_map(root).unwrap();
        let seeds = start_here(&live, "Fix the checkout page", &[], &[], None, 12);
        assert!(seeds.is_empty(), "{seeds:?}");

        write(
            root,
            "src/pages/view_00.rs",
            "fn idf_view_00() { let _k = \"cart_total_idf\"; }\n",
        );
        write(
            root,
            "src/checkout_flow.rs",
            "fn idf_flow() { let _k = \"cart_total_idf\"; }\n",
        );
        let live = live_map(root).unwrap();
        let seeds = start_here(
            &live,
            "Fix the checkout page: cart_total_idf is wrong",
            &[],
            &[],
            None,
            12,
        );
        let paths: Vec<&str> = seeds.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["src/checkout_flow.rs", "src/pages/view_00.rs"],
            "{seeds:?}"
        );
        assert!(
            seeds[0].why.contains("mentions `cart_total_idf`")
                && seeds[0].why.contains("path matches 'checkout'"),
            "{seeds:?}"
        );
    }

    /// Q1 (the 2026-09-29 run): identifier-shaped goal tokens (`utm_term`,
    /// `window.location.search`) are searched for whole — in every naming
    /// convention — and their parts ('term', 'search') never match paths; the
    /// planner-skip target leads with its reason; files whose only tie is a
    /// path word ('captures', 'links', 'dashboard') are never listed.
    #[test]
    fn identifier_tokens_find_the_analytics_files_not_path_word_lookalikes() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        // The five files the run's brief listed, each tied to the goal only
        // by a path word.
        write(
            root,
            "src/app/terms/page.tsx",
            "export default function TermsPage() { return null; }\n",
        );
        write(
            root,
            "src/components/landing/HomepageCapture.tsx",
            "export function HomepageCapture() { return null; }\n",
        );
        write(
            root,
            "src/components/email/MagicLinkEmail.tsx",
            "export function MagicLinkEmail() { return null; }\n",
        );
        write(
            root,
            "src/components/EventPageSearch.tsx",
            "export function EventPageSearch() { return null; }\n",
        );
        write(
            root,
            "src/app/dashboard/page.tsx",
            "export default function DashboardPage() { return null; }\n",
        );
        // The files that matter.
        write(
            root,
            "src/lib/analytics.ts",
            "export function captureUtmParams() {\n  \
             const p = new URLSearchParams(window.location.search);\n  \
             return { source: p.get(\"utm_source\"), medium: p.get(\"utm_medium\") };\n}\n",
        );
        write(
            root,
            "src/db/schema.ts",
            "export const events = table(\"events\", {\n  utmSource: text(\"src\"),\n  \
             utmMedium: text(\"med\"),\n});\n",
        );
        write(
            root,
            "src/app/api/collect/route.ts",
            "export function sessionDimension(req: Request) {\n  const utm_source = read(req);\n  \
             return { utm_tagged: utm_source !== null };\n}\n\
             function read(r: Request) { return null; }\n",
        );
        for i in 0..6 {
            write(
                root,
                &format!("src/components/widgets/Widget{i}.tsx"),
                &format!("export function Widget{i}() {{ return null; }}\n"),
            );
        }
        let live = live_map(root).unwrap();
        let goal = "Implement UTM instrumentation for session analytics: add a UTM parsing \
                    utility that captures utm_source, utm_medium, utm_campaign, utm_term, and \
                    utm_content from window.location.search on session initialization; tag \
                    outbound links in email templates; add a session_dimension utm_tagged so \
                    the dashboard can compare bounce_rate for tagged versus untagged traffic.";
        let target = (
            "src/app/api/collect/route.ts",
            "the request's named symbol is defined here",
        );
        let seeds = start_here(&live, goal, &[], &[], Some(target), START_HERE_MAX);
        let paths: Vec<&str> = seeds.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths[0], "src/app/api/collect/route.ts", "{seeds:?}");
        assert!(
            seeds[0]
                .why
                .starts_with("the request's named symbol is defined here"),
            "{seeds:?}"
        );
        for wanted in ["src/lib/analytics.ts", "src/db/schema.ts"] {
            assert!(paths.contains(&wanted), "{wanted} missing: {seeds:?}");
        }
        for junk in [
            "src/app/terms/page.tsx",
            "src/components/landing/HomepageCapture.tsx",
            "src/components/email/MagicLinkEmail.tsx",
            "src/components/EventPageSearch.tsx",
            "src/app/dashboard/page.tsx",
        ] {
            assert!(!paths.contains(&junk), "{junk} listed: {seeds:?}");
        }
        let schema = seeds.iter().find(|s| s.path == "src/db/schema.ts").unwrap();
        assert!(schema.why.contains("mentions `utm_"), "{seeds:?}");

        // Without the planner's target the files still qualify on their own.
        let seeds = start_here(&live, goal, &[], &[], None, START_HERE_MAX);
        let paths: Vec<&str> = seeds.iter().map(|s| s.path.as_str()).collect();
        for wanted in [
            "src/lib/analytics.ts",
            "src/db/schema.ts",
            "src/app/api/collect/route.ts",
        ] {
            assert!(paths.contains(&wanted), "{wanted} missing: {seeds:?}");
        }
        assert!(!paths
            .iter()
            .any(|p| p.contains("terms") || p.contains("Capture")));

        // The parts of an identifier are never path words.
        let words = plain_goal_words(goal);
        for part in ["term", "search", "source", "content", "dimension"] {
            assert!(!words.iter().any(|w| w == part), "{part}: {words:?}");
        }
        let idents = goal_identifiers(goal);
        let norms: Vec<&str> = idents.iter().map(|i| i.norm.as_str()).collect();
        assert!(
            norms.contains(&"utmsource") && norms.contains(&"utm"),
            "{norms:?}"
        );
        assert!(norms.contains(&"window.location.search"), "{norms:?}");
    }

    /// Q1: a goal with no identifier-shaped token whose words only match
    /// paths gets no "Start here" list — the block says so in one line and
    /// points at `map_query`.
    #[test]
    fn a_goal_nothing_ties_to_a_file_gets_no_start_here_list() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(root, "src/app/terms/page.rs", "fn terms_page_q1() {}\n");
        write(root, "src/search/box.rs", "fn search_box_q1() {}\n");
        write(root, "src/dashboard/view.rs", "fn dashboard_view_q1() {}\n");
        let live = live_map(root).unwrap();
        let goal = "Make the dashboard search terms easier to read";
        assert!(start_here(&live, goal, &[], &[], None, START_HERE_MAX).is_empty());
        let block =
            render_brief_block(&live, goal, &[], &[], None, &bounds(DEFAULT_MAP_TOKENS)).unwrap();
        assert!(block.contains(START_HERE_NONE_LINE), "{block}");
        assert!(
            !block.contains("Start here (most relevant first"),
            "{block}"
        );
        let again = render_brief_block(
            &live_map(root).unwrap(),
            goal,
            &[],
            &[],
            None,
            &bounds(DEFAULT_MAP_TOKENS),
        );
        assert_eq!(again.as_deref(), Some(block.as_str()), "byte-identical");
    }

    /// Q1(d): slots left after the qualified files go to files one reference
    /// away, each with the reference that ties it.
    #[test]
    fn one_hop_files_fill_the_slots_left_with_their_reason() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "src/tax/rate.rs",
            "pub fn vat_rate_hop() -> u32 { 20 }\n",
        );
        write(
            root,
            "src/checkout/total.rs",
            "fn checkout_total_hop() -> u32 { vat_rate_hop() + vat_rate_hop() }\n",
        );
        write(root, "src/other/noise.rs", "fn noise_hop() {}\n");
        let live = live_map(root).unwrap();
        let seeds = start_here(
            &live,
            "Round vat_rate_hop to whole percent",
            &[],
            &[],
            None,
            START_HERE_MAX,
        );
        let paths: Vec<&str> = seeds.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["src/tax/rate.rs", "src/checkout/total.rs"],
            "{seeds:?}"
        );
        assert!(
            seeds[1].why.contains("vat_rate_hop"),
            "the tie is stated: {seeds:?}"
        );
    }

    /// A slug the goal names, found only inside a content file, puts that file
    /// first with a "contains" reason — above path and symbol matches.
    #[test]
    fn a_goal_slug_found_in_content_puts_that_file_first() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "src/content/posts.ts",
            "export const posts = [{ slug: \"canadian-grocery-stores-ranked-by-price-2026\", \
             title: \"Ranked\" }];\n",
        );
        write(
            root,
            "src/pages/BlogPost.tsx",
            "export function BlogPost() { return null; }\n",
        );
        write(
            root,
            "src/blog/list.ts",
            "export function listBlogPosts() { return []; }\n",
        );
        let goal = "Improve the hero on /blog/canadian-grocery-stores-ranked-by-price-2026/ \
                    and add a 'View shopping tips' link (the searcher's intent).";
        let literals = goal_literals(goal);
        assert!(
            literals.contains(&"canadian-grocery-stores-ranked-by-price-2026".to_string()),
            "{literals:?}"
        );
        assert!(
            literals.contains(&"View shopping tips".to_string()),
            "{literals:?}"
        );
        assert!(
            !literals.iter().any(|l| l.contains("searcher")),
            "{literals:?}"
        );

        let live = live_map(root).unwrap();
        let seeds = start_here(&live, goal, &[], &[], None, 12);
        assert_eq!(seeds[0].path, "src/content/posts.ts", "{seeds:?}");
        assert!(
            seeds[0]
                .why
                .starts_with("contains 'canadian-grocery-stores-ranked-by-price-2026'"),
            "{seeds:?}"
        );
    }

    /// The symbol section starts with the "Start here" files' own symbols,
    /// ahead of an unrelated, widely called file; a large file is capped with
    /// "+N more"; the block is byte-identical across builds and in budget.
    #[test]
    fn symbol_section_leads_with_start_here_files_and_caps_large_files() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let mut big = String::from("fn check_total_rs(x: i64) -> i64 { round_cents_rs(x) }\n");
        big.push_str("fn round_cents_rs(x: i64) -> i64 { x }\n");
        for i in 0..38 {
            big.push_str(&format!("fn checkout_helper_{i:02}() {{}}\n"));
        }
        write(root, "src/checkout.rs", &big);
        write(
            root,
            "src/cache/redis.rs",
            "fn get(k: i64) -> i64 { k }\nfn set(k: i64) -> i64 { k }\nfn keys() {}\n",
        );
        for i in 0..6 {
            write(
                root,
                &format!("src/handlers/h{i}.rs"),
                &format!("fn handler_{i}() {{ get(1); set(2); get(3); keys(); }}\n"),
            );
        }
        write(
            root,
            "src/cart.rs",
            "fn cart_sum() -> i64 { check_total_rs(1) }\n",
        );
        let live = live_map(root).unwrap();
        let goal = "Fix check_total_rs rounding so it keys on the cents";
        let block = render_brief_block(&live, goal, &[], &[], None, &bounds(4_096)).unwrap();
        let checkout = block
            .find("\nsrc/checkout.rs:\n")
            .expect("start file shown");
        let redis = block.find("src/cache/redis.rs:").unwrap_or(usize::MAX);
        assert!(checkout < redis, "{block}");
        let cart = block
            .find("\nsrc/cart.rs:\n")
            .expect("caller shown as a neighbour");
        assert!(checkout < cart && cart < redis, "{block}");
        assert!(
            block.contains("  +28 more\n"),
            "40 symbols capped at 12: {block}"
        );
        assert!(
            block.matches("checkout_helper_").count() <= 12,
            "the capped file is not listed again further down: {block}"
        );

        let again = render_brief_block(
            &live_map(root).unwrap(),
            goal,
            &[],
            &[],
            None,
            &bounds(4_096),
        );
        assert_eq!(again.as_deref(), Some(block.as_str()), "byte-identical");
        assert!(repo_map::estimated_tokens(&block, CHARS_PER_TOKEN) <= 4_096);
    }

    #[test]
    fn stored_map_wins_only_when_not_older_than_the_tree() {
        assert!(prefer_stored(
            Some("2026-09-28 12:00:00"),
            Some(1_700_000_000)
        ));
        assert!(!prefer_stored(
            Some("2020-01-01T00:00:00Z"),
            Some(1_700_000_000)
        ));
        assert!(!prefer_stored(None, Some(1)), "undated never wins");
        assert!(!prefer_stored(Some("2026-09-28 12:00:00"), None));
        assert!(!prefer_stored(Some("not a date"), Some(1)));
    }

    #[tokio::test]
    async fn an_empty_tree_is_an_explained_error() {
        let dir = tempdir().unwrap();
        write(dir.path(), "README.md", "# nothing parseable\n");
        let err = build_live_map(dir.path().to_path_buf(), DISPATCH_BUILD_TIMEOUT)
            .await
            .err()
            .expect("no parseable source");
        assert!(err.contains("no source file"), "{err}");
    }
}
