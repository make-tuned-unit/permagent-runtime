//! AG1-AG3 (2026-09-30, b7/b5 forensics): what the issue itself observes.
//!
//! Five wrong fixes landed in the b7/b6 runs because the only "discriminating"
//! check was one the worker wrote, asserting the worker's own reading of the
//! issue (a helper called directly instead of the issue's reproducer, a
//! descriptor's return type instead of what `str(...)` prints). This module
//! extracts, from the task text, the issue's observable: the code it shows,
//! the names that code calls, and the sentences that say what is expected and
//! what happens today; decides whether a check references those names; and
//! judges a run of the issue's own reproducer with and without the change.
//!
//! Everything here is a small, language-neutral heuristic over text. Nothing
//! names a repository, a package or a task.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Most entry points kept from one issue. A long list makes "references at
/// least one" trivially true, so the list is capped at the first names met
/// (the issue's own reproducer comes first).
pub const ISSUE_OBSERVABLE_MAX_ENTRY_POINTS: usize = 12;
/// Most expected (and most actual) sentences kept.
pub const ISSUE_OBSERVABLE_MAX_PHRASES: usize = 4;
/// Longest sentence kept, in characters.
pub const ISSUE_OBSERVABLE_PHRASE_MAX_CHARS: usize = 240;
/// Most code snippets kept as candidate reproducers.
pub const ISSUE_REPRODUCER_MAX_SNIPPETS: usize = 3;
/// Largest snippet the host will run, in bytes.
pub const ISSUE_REPRODUCER_MAX_BYTES: usize = 4096;
/// Longest reproducer output quoted in a brief or record, in characters.
pub const ISSUE_REPRODUCER_OUTPUT_MAX_CHARS: usize = 400;
/// Most times the issue's reproducer is run (a baseline and a with-change run
/// each) for one goal. A second comparison can judge a changed candidate,
/// including one produced after a send-back; it does not repeat an already
/// attempted candidate identity.
pub const ISSUE_REPRODUCER_MAX_RUNS_PER_GOAL: u32 = 2;
/// Most attempts (runs that did not finish included) per goal.
pub const ISSUE_REPRODUCER_MAX_ATTEMPTS_PER_GOAL: u32 = 4;
/// The sub-reason recorded when the issue's reproducer behaves the same with
/// the change (b5 pylint-4970, b7 sympy-17318: the issue's own snippet gave the
/// same output at baseline and with the fix, and the worker switched to a
/// check of its own).
pub const ISSUE_REPRODUCER_UNCHANGED: &str = "issue_reproducer_unchanged";
/// What a check's record says when the issue shows no name a check could
/// reference (the entry-point rule then does not apply).
pub const ISSUE_NAMES_NO_ENTRY_POINT: &str = "issue names no entry point";

/// The language of a snippet the issue shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnippetLang {
    Python,
    Js,
    Shell,
}

impl SnippetLang {
    pub fn as_str(self) -> &'static str {
        match self {
            SnippetLang::Python => "python",
            SnippetLang::Js => "js",
            SnippetLang::Shell => "shell",
        }
    }
}

/// One code snippet the issue shows, in a language the host can run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueSnippet {
    pub lang: SnippetLang,
    pub code: String,
}

/// What the issue observes: the names its code calls, what it expects, what
/// it reports happening, and the snippets it shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueObservable {
    /// Functions, methods, classes and CLI commands the issue's code, inline
    /// code spans and traceback call (first met first).
    pub entry_points: Vec<String>,
    /// Sentences that state the expected behaviour.
    pub expected: Vec<String>,
    /// Sentences that state the reported (actual) behaviour.
    pub actual: Vec<String>,
    /// Snippets in a language the host can run, first met first.
    pub reproducers: Vec<IssueSnippet>,
}

impl IssueObservable {
    /// Nothing at all was extracted (plain prose).
    pub fn is_empty(&self) -> bool {
        self.entry_points.is_empty()
            && self.expected.is_empty()
            && self.actual.is_empty()
            && self.reproducers.is_empty()
    }

    /// The first expected sentence: the one line a note and a reviewer prompt
    /// quote.
    pub fn expected_line(&self) -> Option<&str> {
        self.expected.first().map(String::as_str)
    }

    /// The section a reviewer is shown after the task contract: the issue's
    /// expected behaviour, what it reports, the names it calls, and the
    /// duty to answer with `EXPECTED_BEHAVIOUR_CHECKED`. `None` when the issue
    /// states no expected behaviour (the duty then does not apply).
    pub fn reviewer_section(&self) -> Option<String> {
        let expected = self.expected_line()?;
        let mut out = format!(
            "{}): every sentence below is the issue's own.\n- expected: {}",
            crate::cost_router::review_gate::ISSUE_EXPECTED_BEHAVIOUR_MARKER,
            expected
        );
        for more in self.expected.iter().skip(1) {
            out.push_str(&format!("\n- expected: {more}"));
        }
        for actual in &self.actual {
            out.push_str(&format!("\n- reported: {actual}"));
        }
        if !self.entry_points.is_empty() {
            out.push_str(&format!(
                "\n- entry points the issue names: {}",
                self.entry_points.join(", ")
            ));
        }
        out.push_str(
            "\nAnswer with the required EXPECTED_BEHAVIOUR_CHECKED line: the expected behaviour \
             in one line, then the assertion or command IN THE DIFF that checks it, a harness \
             `CHECK <n>` that exercised it and passed, or NONE. A check that never calls the \
             entry points above does not check it.",
        );
        Some(out)
    }
}

// ── Extraction ───────────────────────────────────────────────────────────────

static CALL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap());
static DEF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:def|class|function|fn|func|struct)\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
});
static STRING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'"#).unwrap());
static PY_FRAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\s*File ".*", line \d+, in (\S+)"#).unwrap());
static JS_FRAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*at (?:async )?([A-Za-z_$][\w$.]*)\s*\(.*:\d+:\d+\)").unwrap()
});
static INLINE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`\n]+)`").unwrap());
static EXPECTED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(expected|expects?|required behaviou?r|desired|should|ensure that|make sure|must (?:return|be|not|print|output|emit|produce|raise|serialize|accept|render|yield|show|evaluate|equal|contain|work|behave|handle|keep|preserve|give))\b",
    )
    .unwrap()
});
static ACTUAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(actual(?:ly)?|instead|but (?:got|it|this|the)|currently|observed|however|raises?|throws?|crash(?:es)?|fails? (?:with|to)|wrong|incorrect)\b",
    )
    .unwrap()
});

/// Names a call-shaped token can have without naming an entry point: language
/// keywords, builtins and test-framework verbs. A snippet's own definitions
/// are removed separately.
const NOT_AN_ENTRY_POINT: &[&str] = &[
    "if",
    "for",
    "while",
    "def",
    "class",
    "return",
    "print",
    "assert",
    "import",
    "from",
    "lambda",
    "with",
    "in",
    "and",
    "or",
    "not",
    "elif",
    "else",
    "except",
    "raise",
    "try",
    "catch",
    "switch",
    "function",
    "typeof",
    "new",
    "await",
    "async",
    "yield",
    "len",
    "str",
    "int",
    "float",
    "bool",
    "list",
    "dict",
    "set",
    "tuple",
    "range",
    "type",
    "isinstance",
    "repr",
    "sorted",
    "sum",
    "min",
    "max",
    "abs",
    "open",
    "format",
    "super",
    "getattr",
    "setattr",
    "hasattr",
    "enumerate",
    "zip",
    "map",
    "filter",
    "bytes",
    "any",
    "all",
    "id",
    "iter",
    "next",
    "input",
    "exit",
    "print_function",
    "require",
    "expect",
    "describe",
    "it",
    "test",
    "echo",
    "log",
    "console",
    "self",
    "cls",
    "get",
    "main",
];

/// Programs at the front of a shell command that are not themselves the
/// command an issue is about.
const SHELL_RUNNERS: &[&str] = &[
    "sudo", "env", "time", "python", "python3", "py", "node", "npx", "uv", "poetry", "run", "exec",
    "bash", "sh", "zsh", "cd", "ls", "cat", "echo", "export", "git", "pip", "pip3", "npm", "yarn",
    "pnpm", "cargo", "make", "mkdir", "rm", "cp", "mv", "touch", "source", "pytest",
];

fn is_not_an_entry_point(name: &str) -> bool {
    name.len() < 2
        || NOT_AN_ENTRY_POINT.contains(&name)
        || name.to_ascii_lowercase().starts_with("assert")
}

/// Whether a line opens a definition whose indented body is the snippet's own
/// scaffolding (a model, a helper), not the call that shows the report.
fn opens_definition(line: &str) -> bool {
    [
        "def ",
        "class ",
        "function ",
        "fn ",
        "func ",
        "async def ",
        "async function ",
    ]
    .iter()
    .any(|keyword| line.starts_with(keyword))
}

/// The names `code` calls, minus keywords, builtins, anything the snippet
/// defines itself, and whatever happens inside the bodies of its definitions
/// (a reproducer's model or helper declarations are scaffolding; the calls
/// after them are what the issue is about).
fn call_names(code: &str) -> Vec<String> {
    let defined: HashSet<String> = DEF_RE
        .captures_iter(code)
        .map(|c| c[1].to_string())
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut in_definition = false;
    for raw in code.lines() {
        let indented = raw.starts_with(char::is_whitespace);
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        if !indented {
            in_definition = opens_definition(line);
            if in_definition || line == "}" {
                continue;
            }
        } else if in_definition {
            continue;
        }
        let line = STRING_RE.replace_all(line, "\"\"");
        for cap in CALL_RE.captures_iter(&line) {
            let name = &cap[1];
            if is_not_an_entry_point(name) || defined.contains(name) {
                continue;
            }
            if !out.iter().any(|n| n == name) {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// The commands a shell snippet runs, as entry points: the words that follow
/// the prompt, after runner programs and options.
fn cli_names(code: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in code.lines() {
        let line = line.trim().trim_start_matches("$ ").trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut taken = 0usize;
        let mut after_dash_m = false;
        for token in line.split_whitespace() {
            if token.starts_with('-') {
                after_dash_m = token == "-m";
                continue;
            }
            let bare = token
                .trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')));
            let stem = bare.rsplit('/').next().unwrap_or(bare);
            let stem = stem.split('.').next().unwrap_or(stem);
            let runner = SHELL_RUNNERS.contains(&stem) && !after_dash_m;
            after_dash_m = false;
            if runner || stem.len() < 3 || token.contains('=') || token.contains('"') {
                continue;
            }
            if !out.iter().any(|n| n == stem) {
                out.push(stem.to_string());
            }
            taken += 1;
            if taken >= 2 {
                break;
            }
        }
    }
    out
}

/// Whether `line` opens or continues a doctest-style prompt.
fn doctest_code(lines: &[&str]) -> Option<String> {
    let mut code: Vec<String> = Vec::new();
    for line in lines {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix(">>> ") {
            code.push(rest.to_string());
        } else if t == ">>>" {
            code.push(String::new());
        } else if let Some(rest) = t.strip_prefix("... ") {
            if !code.is_empty() {
                code.push(rest.to_string());
            }
        }
    }
    (!code.is_empty()).then(|| code.join("\n"))
}

/// Walks lines and yields the entry frame of each traceback: the first frame
/// after a `Traceback` header (or after the previous traceback ended). A
/// `<module>` frame yields the callees of the code line under it instead.
#[derive(Default)]
struct TracebackScanner {
    in_traceback: bool,
    pending_module_frame: bool,
}

impl TracebackScanner {
    fn reset(&mut self) {
        self.in_traceback = false;
        self.pending_module_frame = false;
    }

    /// `(line belongs to a traceback, entry points it yields)`.
    fn feed(&mut self, line: &str) -> (bool, Vec<String>) {
        if line
            .trim_start()
            .starts_with("Traceback (most recent call last)")
        {
            self.in_traceback = false;
            self.pending_module_frame = false;
            return (true, Vec::new());
        }
        if let Some(cap) = PY_FRAME_RE.captures(line) {
            let function = cap[1].to_string();
            let first = !self.in_traceback;
            self.in_traceback = true;
            if first {
                if function == "<module>" {
                    self.pending_module_frame = true;
                } else {
                    return (true, vec![function]);
                }
            }
            return (true, Vec::new());
        }
        if let Some(cap) = JS_FRAME_RE.captures(line) {
            let function = cap[1].to_string();
            let first = !self.in_traceback;
            self.in_traceback = true;
            if first && !function.contains("anonymous") {
                return (true, vec![function]);
            }
            return (true, Vec::new());
        }
        if self.in_traceback {
            if line.starts_with(char::is_whitespace) {
                // The code line of a frame.
                if self.pending_module_frame {
                    self.pending_module_frame = false;
                    return (true, call_names(line));
                }
                return (true, Vec::new());
            }
            // The exception line ends the traceback.
            self.reset();
            return (true, Vec::new());
        }
        (false, Vec::new())
    }
}

fn push_entry_points(target: &mut Vec<String>, names: Vec<String>) {
    for name in names {
        if target.len() >= ISSUE_OBSERVABLE_MAX_ENTRY_POINTS {
            return;
        }
        if !target.contains(&name) {
            target.push(name);
        }
    }
}

fn push_snippet(target: &mut Vec<IssueSnippet>, lang: SnippetLang, code: String) {
    let code = code.trim().to_string();
    if code.is_empty()
        || code.len() > ISSUE_REPRODUCER_MAX_BYTES
        || target.len() >= ISSUE_REPRODUCER_MAX_SNIPPETS
    {
        return;
    }
    target.push(IssueSnippet { lang, code });
}

fn looks_pythonish(body: &str) -> bool {
    body.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("import ")
            || (t.starts_with("from ") && t.contains(" import "))
            || t.starts_with("print(")
    })
}

/// A fenced block, read for entry points and a runnable snippet.
fn read_block(tag: &str, body: &[&str], observable: &mut IssueObservable) {
    let mut scanner = TracebackScanner::default();
    let mut is_traceback = false;
    for line in body {
        let (belongs, entries) = scanner.feed(line);
        is_traceback |= belongs;
        push_entry_points(&mut observable.entry_points, entries);
    }
    if is_traceback {
        return;
    }
    let joined = body.join("\n");
    let doctest = doctest_code(body);
    let tag = tag.to_ascii_lowercase();
    let lang = match tag.as_str() {
        "python" | "py" | "python3" | "py3" | "pycon" => Some(SnippetLang::Python),
        "js" | "javascript" | "node" | "mjs" | "cjs" => Some(SnippetLang::Js),
        "sh" | "bash" | "shell" | "zsh" | "console" | "shell-session" | "terminal" => {
            if doctest.is_some() {
                Some(SnippetLang::Python)
            } else {
                Some(SnippetLang::Shell)
            }
        }
        "" if doctest.is_some() || looks_pythonish(&joined) => Some(SnippetLang::Python),
        _ => None,
    };
    // Output, data and prose blocks name nothing to call.
    if matches!(
        tag.as_str(),
        "text"
            | "txt"
            | "output"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "diff"
            | "patch"
            | "csv"
            | "xml"
            | "html"
            | "log"
            | "ini"
    ) {
        return;
    }
    let code = doctest.unwrap_or(joined);
    match lang {
        Some(SnippetLang::Shell) => {
            push_entry_points(&mut observable.entry_points, cli_names(&code));
            push_snippet(&mut observable.reproducers, SnippetLang::Shell, code);
        }
        Some(lang) => {
            push_entry_points(&mut observable.entry_points, call_names(&code));
            push_snippet(&mut observable.reproducers, lang, code);
        }
        None => push_entry_points(&mut observable.entry_points, call_names(&code)),
    }
}

/// Sentences of one prose line.
fn sentences(line: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut start = 0usize;
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for (i, (pos, c)) in chars.iter().enumerate() {
        let ends = matches!(c, '.' | '!' | '?')
            && chars
                .get(i + 1)
                .is_none_or(|(_, next)| next.is_whitespace());
        if ends {
            out.push(
                line.get(start..pos + c.len_utf8())
                    .unwrap_or("")
                    .to_string(),
            );
            start = pos + c.len_utf8();
        }
    }
    if start < line.len() {
        out.push(line.get(start..).unwrap_or("").to_string());
    }
    out.into_iter()
        .map(|s| {
            s.trim()
                .trim_start_matches(|c: char| matches!(c, '-' | '*' | '+') || c.is_ascii_digit())
                .trim_start_matches(['.', ')', ' '])
                .trim()
                .to_string()
        })
        .filter(|s| s.chars().count() >= 8)
        .collect()
}

fn clip(sentence: &str) -> String {
    if sentence.chars().count() <= ISSUE_OBSERVABLE_PHRASE_MAX_CHARS {
        return sentence.to_string();
    }
    let cut: String = sentence
        .chars()
        .take(ISSUE_OBSERVABLE_PHRASE_MAX_CHARS)
        .collect();
    format!("{cut}…")
}

/// AG1: extract the issue's observable from task text. Reads, generically:
/// fenced blocks (code, shell sessions and tracebacks), `>>>` doctest lines,
/// inline code spans that call something, and sentences that say what is
/// expected or what happens instead. Plain prose yields nothing.
pub fn extract_issue_observable(text: &str) -> IssueObservable {
    let mut observable = IssueObservable::default();
    let mut prose: Vec<&str> = Vec::new();
    let mut block: Option<(String, Vec<&str>)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            if let Some((tag, body)) = block.take() {
                read_block(&tag, &body, &mut observable);
            } else {
                let tag = trimmed
                    .trim_start_matches(['`', '~'])
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_string();
                block = Some((tag, Vec::new()));
            }
        } else if let Some((_, body)) = block.as_mut() {
            body.push(line);
        } else {
            prose.push(line);
        }
    }
    if let Some((tag, body)) = block.take() {
        read_block(&tag, &body, &mut observable);
    }

    if let Some(code) = doctest_code(&prose) {
        push_entry_points(&mut observable.entry_points, call_names(&code));
        push_snippet(&mut observable.reproducers, SnippetLang::Python, code);
    }
    let mut scanner = TracebackScanner::default();
    for line in &prose {
        let (in_traceback, entries) = scanner.feed(line);
        push_entry_points(&mut observable.entry_points, entries);
        if in_traceback || line.trim_start().starts_with(">>>") {
            continue;
        }
        for cap in INLINE_RE.captures_iter(line) {
            let span = &cap[1];
            let first = span.split_whitespace().next().unwrap_or("");
            if SHELL_RUNNERS.contains(&first) || first.starts_with("./") {
                continue;
            }
            push_entry_points(&mut observable.entry_points, call_names(span));
        }
        for sentence in sentences(line) {
            let target = if EXPECTED_RE.is_match(&sentence) {
                &mut observable.expected
            } else if ACTUAL_RE.is_match(&sentence) {
                &mut observable.actual
            } else {
                continue;
            };
            let sentence = clip(&sentence);
            if target.len() < ISSUE_OBSERVABLE_MAX_PHRASES && !target.contains(&sentence) {
                target.push(sentence);
            }
        }
    }
    observable
}

// ── The entry-point rule (AG2) ───────────────────────────────────────────────

/// Whether `word` appears in `text` as a whole identifier.
fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = text.get(..at).and_then(|s| s.chars().next_back());
        let after = text.get(at + word.len()..).and_then(|s| s.chars().next());
        let id = |c: char| c.is_alphanumeric() || c == '_';
        !before.is_some_and(id) && !after.is_some_and(id)
    })
}

/// The entry points among `entry_points` that any of `texts` mentions.
pub fn referenced_entry_points(texts: &[String], entry_points: &[String]) -> Vec<String> {
    entry_points
        .iter()
        .filter(|name| texts.iter().any(|text| contains_word(text, name)))
        .cloned()
        .collect()
}

/// AG2: the sentence recorded on a check that fails on the baseline and
/// passes with the change but never calls what the issue names.
pub fn off_target_detail(observable: &IssueObservable) -> String {
    let names: Vec<String> = observable
        .entry_points
        .iter()
        .map(|n| format!("`{n}`"))
        .collect();
    format!(
        "it fails without the change and passes with it, but the worker's check does not \
         exercise {}; the issue's expected behaviour is {}",
        names.join(", "),
        observable
            .expected_line()
            .unwrap_or("not stated in a form the host can extract")
    )
}

// ── The issue's own reproducer (AG3) ─────────────────────────────────────────

const REPRODUCER_HEREDOC_TAG: &str = "PERMAGENT_ISSUE_REPRODUCER";

static SHELL_REFUSED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:rm|sudo|curl|wget|dd|mkfs|chmod|chown|kill|mv|shutdown|reboot)\b|\bgit\s+(?:push|reset|clean|checkout|commit|stash|restore)\b|\b(?:pip3?|npm|yarn|pnpm|brew|apt(?:-get)?|cargo)\s+(?:install|uninstall|add|remove)\b|>\s*/",
    )
    .unwrap()
});

/// The shell command that runs `snippet` from the worktree, or why the host
/// will not run it.
pub fn reproducer_command(snippet: &IssueSnippet) -> Result<String, String> {
    if snippet.code.contains(REPRODUCER_HEREDOC_TAG) {
        return Err("the snippet contains the host's own delimiter".to_string());
    }
    match snippet.lang {
        SnippetLang::Python => Ok(format!(
            "python3 - <<'{REPRODUCER_HEREDOC_TAG}'\n{}\n{REPRODUCER_HEREDOC_TAG}",
            snippet.code
        )),
        SnippetLang::Js => Ok(format!(
            "node - <<'{REPRODUCER_HEREDOC_TAG}'\n{}\n{REPRODUCER_HEREDOC_TAG}",
            snippet.code
        )),
        SnippetLang::Shell => {
            let commands: Vec<&str> = snippet
                .code
                .lines()
                .filter_map(|l| l.trim().strip_prefix("$ "))
                .collect();
            if commands.is_empty() {
                return Err(
                    "the shell block has no `$` prompts, so commands cannot be told from output"
                        .to_string(),
                );
            }
            let joined = commands.join("\n");
            if let Some(found) = SHELL_REFUSED_RE.find(&joined) {
                return Err(format!(
                    "the shell snippet contains `{}`, which the host does not run",
                    found.as_str().trim()
                ));
            }
            Ok(joined)
        }
    }
}

/// How the reproducer compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueReproducerStatus {
    /// The same output (and exit class) at baseline and with the change.
    Unchanged,
    /// Different output at baseline and with the change.
    Differs,
    /// Not run, or no usable result; `why` says why.
    NotRun,
}

/// The issue's reproducer run at baseline and with the change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueReproducerRecord {
    pub status: IssueReproducerStatus,
    pub lang: Option<SnippetLang>,
    pub baseline_output: String,
    pub current_output: String,
    /// Why the reproducer was not run, or was not a usable comparison
    /// (`defines tests only: ...`, `no observable: ...`).
    pub why: Option<String>,
    /// The test runner the snippet was run through (a snippet that only
    /// defines tests is never run directly); `None` for a direct run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// X2b: where the reproducer came from (the issue's own snippet, or one a
    /// model wrote and the host validated by execution).
    #[serde(default, skip_serializing_if = "ReproducerSource::is_snippet")]
    pub source: ReproducerSource,
    /// X2b: the scratch file a generated reproducer lives in, relative to the
    /// worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// X2b: the shell command that runs a generated reproducer from the
    /// worktree root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// X2b: the generated file's text (the replay re-creates it at each tree).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// X2b: the model that wrote a generated reproducer, `provider/model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// X2b: model calls spent on a generated reproducer.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub attempts: u32,
    /// X2b: the tokens those calls used (input, output). Their dollar cost is
    /// in the ledger, under the `reproducer-step` session.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub input_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub output_tokens: u64,
    /// X2b: a generated reproducer failed on the seed tree for the issue's
    /// reason (so it is worth running at a candidate tip). `status` stays
    /// `NotRun` until a tip has been run.
    #[serde(default, skip_serializing_if = "is_false")]
    pub seed_validated: bool,
    /// Content observed by the current-side run. Historical records without
    /// this identity are useful diagnostics, not current landing evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_content_hash: Option<String>,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Where an [`IssueReproducerRecord`]'s reproducer came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReproducerSource {
    /// A snippet the issue text shows.
    #[default]
    Snippet,
    /// A test or script a model wrote from the issue text (X2b).
    Generated,
}

impl ReproducerSource {
    fn is_snippet(&self) -> bool {
        *self == ReproducerSource::Snippet
    }
}

impl IssueReproducerRecord {
    pub fn not_run(why: impl Into<String>) -> Self {
        Self {
            status: IssueReproducerStatus::NotRun,
            lang: None,
            baseline_output: String::new(),
            current_output: String::new(),
            why: Some(why.into()),
            runner: None,
            source: ReproducerSource::Snippet,
            file: None,
            command: None,
            code: None,
            model: None,
            attempts: 0,
            input_tokens: 0,
            output_tokens: 0,
            seed_validated: false,
            candidate_content_hash: None,
        }
    }

    /// X2b: a record for a generated reproducer, not yet run anywhere.
    pub fn generated(why: impl Into<String>) -> Self {
        Self {
            source: ReproducerSource::Generated,
            ..Self::not_run(why)
        }
    }
}

/// Reuse the native verification identity, but refuse untracked inputs: they
/// are absent from that identity and from the committed candidate being judged.
pub fn reproducer_candidate_hash(dir: &std::path::Path) -> Option<String> {
    let untracked = std::process::Command::new("git")
        .args([
            "--no-optional-locks",
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(dir)
        .output()
        .ok()?;
    if !untracked.status.success() || !untracked.stdout.is_empty() {
        return None;
    }
    // `diff HEAD` can report a clean tree while these index flags hide
    // changed executable inputs. With -v, assume-unchanged entries have a
    // lowercase tag and skip-worktree entries have S. Only ordinary cached
    // entries (H) are eligible; do not alter the worker's index to inspect it.
    let tracked = std::process::Command::new("git")
        .args(["--no-optional-locks", "ls-files", "-v", "-z"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !tracked.status.success()
        || tracked
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .any(|entry| entry.first() != Some(&b'H'))
    {
        return None;
    }
    crate::after_turn::tree_content_hash(dir)
}

impl IssueReproducerRecord {
    /// A check that changed its inputs cannot certify the resulting tree.
    pub fn bind_candidate_run(&mut self, before: Option<String>, after: Option<String>) {
        self.candidate_content_hash = None;
        if let (Some(before), Some(after)) = (before, after) {
            if before == after {
                self.candidate_content_hash = Some(after);
            } else {
                self.status = IssueReproducerStatus::NotRun;
                self.current_output.clear();
                self.why = Some("the candidate changed while the reproducer ran".into());
            }
        }
    }
}

/// What running a snippet directly would observe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetShape {
    /// It has top-level code that runs (a call, a print, a statement).
    Observable,
    /// It only defines test functions or classes; run directly it does
    /// nothing, so it needs a test runner.
    DefinesTests,
    /// It only defines functions or classes that are not tests.
    DefinitionsOnly,
}

/// Pure: whether `snippet` run as a script would execute anything. Python: a
/// column-0 line that is not a `def`, `class`, decorator, import or comment is
/// top-level code. JS: a top-level `test(`, `it(` or `describe(` call needs a
/// runner. Shell is always observable.
pub fn snippet_shape(snippet: &IssueSnippet) -> SnippetShape {
    match snippet.lang {
        SnippetLang::Shell => SnippetShape::Observable,
        SnippetLang::Js => {
            let needs_runner = snippet.code.lines().any(|l| {
                ["test(", "it(", "describe(", "test.each", "it.each"]
                    .iter()
                    .any(|p| l.starts_with(p))
            });
            if needs_runner {
                SnippetShape::DefinesTests
            } else {
                SnippetShape::Observable
            }
        }
        SnippetLang::Python => {
            let mut runs = false;
            let mut tests = false;
            for line in snippet.code.lines() {
                let t = line.trim_start();
                if t.starts_with("def test")
                    || t.starts_with("async def test")
                    || t.starts_with("class Test")
                {
                    tests = true;
                }
                if line.trim().is_empty() || line.starts_with(char::is_whitespace) {
                    continue;
                }
                let inert = ["#", "def ", "async def ", "class ", "@", "import ", "from "]
                    .iter()
                    .any(|p| line.starts_with(p))
                    || line.starts_with([')', ']', '}'])
                    || line.starts_with("\"\"\"")
                    || line.starts_with("'''");
                if !inert {
                    runs = true;
                }
            }
            match (runs, tests) {
                (true, _) => SnippetShape::Observable,
                (false, true) => SnippetShape::DefinesTests,
                (false, false) => SnippetShape::DefinitionsOnly,
            }
        }
    }
}

/// The scratch test file a runner-run reproducer is written to (in the
/// worktree, removed after the run).
pub const REPRODUCER_TEST_FILE: &str = "test_permagent_issue_reproducer.py";

/// How the host runs the issue's snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReproducerPlan {
    /// Run the snippet as a script (it has an observable).
    Direct,
    /// Write the snippet to `file` and run `program args` (the project's test
    /// runner); `label` names the runner in the record.
    Runner {
        file: &'static str,
        program: String,
        args: Vec<String>,
        label: String,
    },
    /// Do not run it; the string is the reason recorded.
    NotRun(String),
}

/// Pure: decide how `snippet` is run. A snippet with no top-level code is never
/// run directly (it prints nothing and exits 0 whatever the code does): one
/// that defines tests goes through the project's runner when
/// `pytest_available`, and is otherwise not run.
pub fn plan_reproducer_run(snippet: &IssueSnippet, pytest_available: bool) -> ReproducerPlan {
    match snippet_shape(snippet) {
        SnippetShape::Observable => ReproducerPlan::Direct,
        SnippetShape::DefinesTests if snippet.lang == SnippetLang::Python && pytest_available => {
            ReproducerPlan::Runner {
                file: REPRODUCER_TEST_FILE,
                program: "python3".to_string(),
                args: ["-m", "pytest", "-q", "-x", "-p", "no:cacheprovider"]
                    .iter()
                    .map(|a| a.to_string())
                    .chain(std::iter::once(REPRODUCER_TEST_FILE.to_string()))
                    .collect(),
                label: "pytest".to_string(),
            }
        }
        SnippetShape::DefinesTests => ReproducerPlan::NotRun(
            "defines tests only: the issue's snippet defines test functions and calls none, and \
             the project has no test runner the host knows"
                .to_string(),
        ),
        SnippetShape::DefinitionsOnly => ReproducerPlan::NotRun(
            "no observable: the issue's snippet only defines functions or classes and calls none"
                .to_string(),
        ),
    }
}

/// Pure: compare a snippet run THROUGH a test runner at baseline and with the
/// change by pass/fail (the runner's output carries timings and paths, so
/// only its verdict is compared). A runner that collected nothing, or a
/// snippet that fails the same way on both sides for lack of imports, is not a
/// comparison.
pub fn judge_runner_reproducer_runs(
    lang: SnippetLang,
    runner: &str,
    baseline: ReproducerSide,
    current: ReproducerSide,
) -> IssueReproducerRecord {
    let mut record = judge_reproducer_runs(lang, baseline.clone(), current.clone());
    record.runner = Some(runner.to_string());
    let (
        ReproducerSide::Completed {
            ok: baseline_ok,
            output: baseline_output,
        },
        ReproducerSide::Completed { ok: current_ok, .. },
    ) = (baseline, current)
    else {
        return record;
    };
    let lower = baseline_output.to_lowercase();
    if lower.contains("no tests ran") || lower.contains("collected 0 items") {
        record.status = IssueReproducerStatus::NotRun;
        record.why = Some(format!(
            "no observable: {runner} collected no tests from the issue's snippet"
        ));
    } else if record.status == IssueReproducerStatus::NotRun {
        // Not self-contained on both sides: the inner judge's reason stands.
    } else if !baseline_ok && current_ok {
        record.status = IssueReproducerStatus::Differs;
        record.why = None;
    } else if baseline_ok && !current_ok {
        // A failing tip is never `Differs`: the snippet passed the runner at the
        // seed and fails it with the change.
        record.status = IssueReproducerStatus::Unchanged;
        record.why = Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY.to_string());
    } else if baseline_ok {
        // Lane R1: it passed on the seed too, so it never reproduced the issue.
        record.status = IssueReproducerStatus::NotRun;
        record.why = Some(
            "no failure signal: the snippet passes at the seed, so it does not reproduce the issue"
                .to_string(),
        );
    } else {
        record.status = IssueReproducerStatus::Unchanged;
        record.why = None;
    }
    record
}

/// One side of a reproducer comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReproducerSide {
    /// The snippet ran to its end (`ok`: exit 0).
    Completed { ok: bool, output: String },
    /// It did not finish, or could not start.
    Unusable(String),
}

static HEX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0x[0-9a-fA-F]+").unwrap());
static TIMING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d+(?:\.\d+)?\s?m?s\b").unwrap());
static NOT_SELF_CONTAINED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)SyntaxError|IndentationError|NameError|ModuleNotFoundError|No module named|Cannot find module|ReferenceError|command not found|not recognized as",
    )
    .unwrap()
});

/// X2d (b18 pytest-dev__pytest-5809): an environment error at the end of the
/// output (a file, permission or network resource the issue author had and
/// this sandbox does not). A snippet that fails this way on both sides was
/// never a runnable reproducer. Only the last few lines are read, where a
/// Python traceback or a Node error object ends, so a test's own message that
/// merely mentions a path is not mistaken for one.
static ENVIRONMENT_ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)FileNotFoundError|No such file or directory|PermissionError|ConnectionRefusedError|ConnectionError|URLError|gaierror|OSError: \[Errno|\bENOENT\b|\bECONNREFUSED\b|Cannot find module",
    )
    .unwrap()
});

/// The environment-error line of `output`, when one ends it.
fn environment_error_line(output: &str) -> Option<String> {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .iter()
        .rev()
        .take(4)
        .find(|l| ENVIRONMENT_ERROR_RE.is_match(l))
        .map(|l| l.chars().take(160).collect())
}

static WARNING_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:[A-Za-z]*Warning)\b\s*:").unwrap());
static FAILURE_SIGNAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"Traceback \(most recent call last\)|\b[A-Z][A-Za-z]*(?:Error|Exception)\b|\bAssertionError\b|\bFAILED\b|(?i:\bexpected\b.*\b(?:got|actual|but)\b)",
    )
    .unwrap()
});

/// Lane R1 (ruling 18; mirrors `permagent_eval::replay_facts::strip_warnings`):
/// `output` without interpreter warnings. A warning line and the indented
/// source line Python echoes under it are dropped, so a warning-only
/// difference is no difference and a warning-only output is no output (b19
/// sympy-13031's "unchanged" output was a SyntaxWarning).
pub fn strip_warnings(output: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut skip_echo = false;
    for line in output.lines() {
        if WARNING_LINE_RE.is_match(line) {
            skip_echo = true;
            continue;
        }
        if skip_echo && line.starts_with(char::is_whitespace) && !line.trim().is_empty() {
            skip_echo = false;
            continue;
        }
        skip_echo = false;
        kept.push(line);
    }
    kept.join("\n")
}

/// Lane R1: a failure signal (traceback, exception, assertion) in the
/// warning-free output.
pub fn output_has_failure_signal(output: &str) -> bool {
    FAILURE_SIGNAL_RE.is_match(&strip_warnings(output))
}

fn normalized_output(output: &str) -> String {
    let output = HEX_RE.replace_all(output, "0x?");
    let output = TIMING_RE.replace_all(&output, "<time>");
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_output(output: &str) -> String {
    let output = output.trim();
    if output.chars().count() <= ISSUE_REPRODUCER_OUTPUT_MAX_CHARS {
        return output.to_string();
    }
    let cut: String = output
        .chars()
        .take(ISSUE_REPRODUCER_OUTPUT_MAX_CHARS)
        .collect();
    format!("{cut}…")
}

/// Pure: compare the reproducer at baseline and with the change. The same
/// output on both sides is [`IssueReproducerStatus::Unchanged`] unless it says
/// the snippet was never a runnable reproducer (a syntax error, a name or
/// module it does not define) or shows nothing. A difference is
/// [`IssueReproducerStatus::Differs`] only when the tip run completes. A failing
/// tip is never `Differs`: when the seed failed too it is judged by the
/// both-fail rules (`Unchanged`, with [`STILL_FAILS_DIFFERENTLY_WHY`] when the
/// failure text changed, or `NotRun` for a snippet that was never runnable);
/// when the seed completed it is `NotRun` on an environment error ending the
/// tip output, else `Unchanged` with [`STILL_FAILS_DIFFERENTLY_WHY`] (failure
/// signal in the seed output) or [`COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY`].
pub fn judge_reproducer_runs(
    lang: SnippetLang,
    baseline: ReproducerSide,
    current: ReproducerSide,
) -> IssueReproducerRecord {
    let (
        ReproducerSide::Completed {
            ok: baseline_ok,
            output: baseline_output,
        },
        ReproducerSide::Completed {
            ok: current_ok,
            output: current_output,
        },
    ) = (baseline, current)
    else {
        return IssueReproducerRecord::not_run(
            "the issue's reproducer did not finish on both sides (timed out, terminated, or could not start)",
        );
    };
    let record = |status, why: Option<String>| IssueReproducerRecord {
        status,
        lang: Some(lang),
        baseline_output: clip_output(&baseline_output),
        current_output: clip_output(&current_output),
        why,
        ..IssueReproducerRecord::not_run("")
    };
    // Lane R1: warnings are not output; compare and judge without them.
    let (baseline_clean, current_clean) = (
        strip_warnings(&baseline_output),
        strip_warnings(&current_output),
    );
    let same = baseline_ok == current_ok
        && normalized_output(&baseline_clean) == normalized_output(&current_clean);
    // A tip run that fails is never `Differs`, so a failing candidate is never
    // credited with a validated reproducer pass. The seed completed and the tip
    // fails:
    if baseline_ok && !current_ok {
        // (d1) An environment error ends the tip's output: the change could not
        // be judged.
        if let Some(line) = environment_error_line(&current_output) {
            return record(
                IssueReproducerStatus::NotRun,
                Some(format!(
                    "the issue's snippet could not run with the change (environment error at \
                     the tip: {line})"
                )),
            );
        }
        // (d2) The seed's output already carried a failure signal: it still
        // fails. (d3) Otherwise a cleanly completing snippet now fails. A name,
        // import or syntax error seen only at the tip is (d3) too (d4): the seed
        // run showed the snippet is self-contained in this sandbox, so the
        // change broke the names the issue uses. Only an error on both sides
        // says the snippet was never runnable.
        let why = if output_has_failure_signal(&baseline_output) {
            STILL_FAILS_DIFFERENTLY_WHY
        } else {
            COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY
        };
        return record(IssueReproducerStatus::Unchanged, Some(why.to_string()));
    }
    // Failing on both sides is still failing, whatever the failure text: only a
    // difference with a completing tip is `Differs`.
    if !same && current_ok {
        return record(IssueReproducerStatus::Differs, None);
    }
    // X2d: an environment error (missing file, permission, network) on both
    // sides is not a validated reproducer either.
    if !baseline_ok {
        if let Some(line) = environment_error_line(&baseline_output) {
            return record(
                IssueReproducerStatus::NotRun,
                Some(format!(
                    "the issue's snippet is not self-contained (it fails on both sides with an \
                     environment error: {line})"
                )),
            );
        }
    }
    if !baseline_ok && NOT_SELF_CONTAINED_RE.is_match(&baseline_output) {
        return record(
            IssueReproducerStatus::NotRun,
            Some(
                "the issue's snippet is not self-contained (it fails the same way on both sides \
                 with a syntax, name or import error)"
                    .to_string(),
            ),
        );
    }
    if baseline_ok && normalized_output(&baseline_clean).is_empty() {
        return record(
            IssueReproducerStatus::NotRun,
            Some(
                "no observable: the issue's snippet prints nothing and exits 0 on both sides"
                    .to_string(),
            ),
        );
    }
    // Lane R1 (ruling 18, sympy-19346): "output unchanged" is not a failure
    // signal. A snippet is validated only when it FAILS at the seed (non-zero
    // exit, traceback, assertion); otherwise it is no validated reproducer and
    // the candidate is Unverified on this filter, never Fail.
    if baseline_ok && !output_has_failure_signal(&baseline_output) {
        return record(
            IssueReproducerStatus::NotRun,
            Some(
                "no failure signal: the output is the same at the seed and the tip, and the seed \
                 neither failed nor raised"
                    .to_string(),
            ),
        );
    }
    // 2026-11-06 (astropy-14096): an issue about a misleading error message is
    // fixed by a change that still raises the same exception with the right
    // message. Same exception type on both sides with a different message
    // cannot be judged from the outputs, so it is no validated reproducer
    // (Unverified on this filter, never Fail). A different exception type, the
    // same message, or an assertion that still fails (its message only shows
    // the new wrong value) is still `Unchanged` below.
    if !baseline_ok && !current_ok && !same {
        if let (Some((seed_type, seed_msg)), Some((tip_type, tip_msg))) = (
            final_exception(&baseline_clean),
            final_exception(&current_clean),
        ) {
            let assertion = seed_type.rsplit('.').next() == Some("AssertionError");
            if seed_type == tip_type && seed_msg != tip_msg && !assertion {
                return record(
                    IssueReproducerStatus::NotRun,
                    Some(SAME_EXCEPTION_NEW_MESSAGE_WHY.to_string()),
                );
            }
        }
    }
    // Failing on both sides with different failure text (the both-fail checks
    // above did not decide): still failing.
    let why = (!same).then(|| STILL_FAILS_DIFFERENTLY_WHY.to_string());
    record(IssueReproducerStatus::Unchanged, why)
}

/// Why a snippet that raises the same exception type on both sides, with a
/// different message, is not judged.
pub const SAME_EXCEPTION_NEW_MESSAGE_WHY: &str =
    "the issue's snippet raises the same exception type \
     with and without the change, with a different message; whether the new message is the fix \
     cannot be judged from the outputs";

/// The last Python exception line of `output`: `(type, message)`, e.g.
/// `("AttributeError", "'C' object has no attribute 'x'")`. A dotted type keeps
/// its module path. `None` when no line looks like one.
static FINAL_EXCEPTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^((?:[A-Za-z_][A-Za-z0-9_]*\.)*[A-Za-z_][A-Za-z0-9_]*(?:Error|Exception|Exit|Interrupt|Warning|Failure|Iteration))(?::\s?(.*))?$",
    )
    .unwrap()
});

fn final_exception(output: &str) -> Option<(String, String)> {
    output.lines().rev().map(str::trim_end).find_map(|line| {
        FINAL_EXCEPTION_RE.captures(line).map(|c| {
            (
                c[1].to_string(),
                c.get(2)
                    .map(|m| m.as_str().trim().to_string())
                    .unwrap_or_default(),
            )
        })
    })
}

// The reasons a failing tip is still `Unchanged`: one text each, shared with
// the offline replay's `judge_reproducer`.
pub use permagent_eval::replay_facts::{
    COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY, STILL_FAILS_DIFFERENTLY_WHY,
};

impl IssueReproducerRecord {
    /// The recorded reason when this record says the issue's snippet fails with
    /// the change: `Some` only for an `Unchanged` record whose `why` is
    /// [`STILL_FAILS_DIFFERENTLY_WHY`] or
    /// [`COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY`]. Any other `why` is never
    /// reinterpreted.
    pub fn fails_with_change_reason(&self) -> Option<&str> {
        let why = self.why.as_deref()?;
        let shared =
            why == STILL_FAILS_DIFFERENTLY_WHY || why == COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY;
        (self.status == IssueReproducerStatus::Unchanged && shared).then_some(why)
    }

    /// The output the send-back brief quotes: the tip's. For an `Unchanged`
    /// record it equals the seed's unless [`Self::fails_with_change_reason`] is
    /// `Some`.
    pub fn quoted_output(&self) -> String {
        let out = self.current_output.trim();
        if out.is_empty() {
            "(no output)".to_string()
        } else {
            out.to_string()
        }
    }
}

#[derive(Default)]
struct GoalReproducerState {
    attempts: u32,
    executed: u32,
    record: Option<IssueReproducerRecord>,
    last_attempt_candidate: Option<String>,
}

static REPRODUCER_RUNS: LazyLock<Mutex<HashMap<String, GoalReproducerState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether the reproducer may be run now for `goal_id`, and if so, count the
/// attempt. Bounded per goal: see [`ISSUE_REPRODUCER_MAX_RUNS_PER_GOAL`].
pub fn claim_issue_reproducer_run(goal_id: &str) -> bool {
    claim_issue_reproducer_run_at_candidate(goal_id, None)
}

/// A new candidate may use a remaining run even after an earlier success.
/// An unchanged candidate never repeats an already attempted check.
pub fn claim_issue_reproducer_run_at_candidate(goal_id: &str, candidate: Option<&str>) -> bool {
    let Ok(mut runs) = REPRODUCER_RUNS.lock() else {
        return false;
    };
    let state = runs.entry(goal_id.to_string()).or_default();
    if candidate.is_some() && state.last_attempt_candidate.as_deref() == candidate {
        return false;
    }
    let again = state.executed == 0
        || (state.record.as_ref().is_some_and(|r| {
            r.status == IssueReproducerStatus::Unchanged
                || (candidate.is_some() && r.candidate_content_hash.as_deref() != candidate)
        }) && state.executed < ISSUE_REPRODUCER_MAX_RUNS_PER_GOAL);
    if state.attempts >= ISSUE_REPRODUCER_MAX_ATTEMPTS_PER_GOAL || !again {
        return false;
    }
    state.attempts += 1;
    state.last_attempt_candidate = candidate.map(str::to_owned);
    true
}

/// Remember what the reproducer did for `goal_id`. A run that did not
/// produce a comparison never replaces one that did. That older comparison
/// remains diagnostic history; acceptance must still check candidate identity.
pub fn note_issue_reproducer_result(goal_id: &str, record: IssueReproducerRecord) {
    let Ok(mut runs) = REPRODUCER_RUNS.lock() else {
        return;
    };
    let state = runs.entry(goal_id.to_string()).or_default();
    if record.status == IssueReproducerStatus::NotRun {
        if state.record.is_none() {
            state.record = Some(record);
        }
        return;
    }
    state.executed += 1;
    state.record = Some(record);
}

/// What the issue's own snippet last did for `goal_id`, if it was considered.
fn snippet_reproducer_for(goal_id: &str) -> Option<IssueReproducerRecord> {
    REPRODUCER_RUNS
        .lock()
        .ok()
        .and_then(|runs| runs.get(goal_id).and_then(|s| s.record.clone()))
}

/// X2b: the generated reproducer of each goal (the record the step's
/// validation and each tip run keep current).
static GENERATED_REPRODUCERS: LazyLock<Mutex<HashMap<String, IssueReproducerRecord>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// X2b: remember the generated reproducer's record for `goal_id`, replacing
/// the one before it.
pub fn note_generated_reproducer(goal_id: &str, record: IssueReproducerRecord) {
    if let Ok(mut map) = GENERATED_REPRODUCERS.lock() {
        map.insert(goal_id.to_string(), record);
    }
}

/// X2b: the generated reproducer's record for `goal_id`, if the step ran.
pub fn generated_reproducer_for(goal_id: &str) -> Option<IssueReproducerRecord> {
    GENERATED_REPRODUCERS
        .lock()
        .ok()
        .and_then(|map| map.get(goal_id).cloned())
}

/// What the reproducer last did for `goal_id`, if it was considered. The
/// issue's own snippet answers when it gave a comparison; otherwise the
/// goal's generated reproducer (X2b) does, so the acceptance filter reads one
/// record whichever kind exists.
pub fn issue_reproducer_for(goal_id: &str) -> Option<IssueReproducerRecord> {
    let snippet = snippet_reproducer_for(goal_id);
    if snippet
        .as_ref()
        .is_some_and(|r| r.status != IssueReproducerStatus::NotRun)
    {
        return snippet;
    }
    generated_reproducer_for(goal_id).or(snippet)
}

/// Prefer a current snippet, then a current generated check. A stale snippet
/// must not conceal fresh generated evidence. The legacy fallback is diagnostic
/// only: the acceptance adapter still rejects a mismatched identity.
pub fn issue_reproducer_for_candidate(
    goal_id: &str,
    candidate: Option<&str>,
) -> Option<IssueReproducerRecord> {
    if let Some(candidate) = candidate {
        for record in [
            snippet_reproducer_for(goal_id),
            generated_reproducer_for(goal_id),
        ]
        .into_iter()
        .flatten()
        {
            if record.candidate_content_hash.as_deref() == Some(candidate)
                && record.status != IssueReproducerStatus::NotRun
            {
                return Some(record);
            }
        }
    }
    issue_reproducer_for(goal_id)
}

#[cfg(test)]
mod tests {
    #[test]
    fn candidate_bound_reproducer_claims_new_tips_without_resetting_run_limits() {
        let goal = format!("candidate-claim-{}", uuid::Uuid::new_v4());
        for candidate in ["first", "second"] {
            assert!(super::claim_issue_reproducer_run_at_candidate(
                &goal,
                Some(candidate)
            ));
            let mut record = super::IssueReproducerRecord::not_run("");
            record.status = super::IssueReproducerStatus::Differs;
            record.candidate_content_hash = Some(candidate.into());
            super::note_issue_reproducer_result(&goal, record);
            assert!(!super::claim_issue_reproducer_run_at_candidate(
                &goal,
                Some(candidate)
            ));
        }
        assert!(!super::claim_issue_reproducer_run_at_candidate(
            &goal,
            Some("third")
        ));
        let unavailable = format!("candidate-unavailable-{}", uuid::Uuid::new_v4());
        for n in 0..super::ISSUE_REPRODUCER_MAX_ATTEMPTS_PER_GOAL {
            let identity = n.to_string();
            assert!(super::claim_issue_reproducer_run_at_candidate(
                &unavailable,
                Some(&identity)
            ));
            super::note_issue_reproducer_result(
                &unavailable,
                super::IssueReproducerRecord::not_run("timeout"),
            );
            assert!(!super::claim_issue_reproducer_run_at_candidate(
                &unavailable,
                Some(&identity)
            ));
        }
        assert!(!super::claim_issue_reproducer_run_at_candidate(
            &unavailable,
            Some("extra")
        ));
    }

    #[test]
    fn candidate_bound_reproducer_stale_snippet_does_not_hide_current_generated_check() {
        let goal = format!("candidate-precedence-{}", uuid::Uuid::new_v4());
        let mut snippet = super::IssueReproducerRecord::not_run("");
        snippet.status = super::IssueReproducerStatus::Differs;
        snippet.candidate_content_hash = Some("old".into());
        super::note_issue_reproducer_result(&goal, snippet.clone());
        let mut generated = super::IssueReproducerRecord::generated("");
        generated.status = super::IssueReproducerStatus::Differs;
        generated.candidate_content_hash = Some("new".into());
        super::note_generated_reproducer(&goal, generated);
        assert_eq!(
            super::issue_reproducer_for_candidate(&goal, Some("new"))
                .unwrap()
                .source,
            super::ReproducerSource::Generated
        );
        snippet.candidate_content_hash = Some("new".into());
        super::note_issue_reproducer_result(&goal, snippet);
        assert_eq!(
            super::issue_reproducer_for_candidate(&goal, Some("new"))
                .unwrap()
                .source,
            super::ReproducerSource::Snippet
        );
    }
    #[test]
    fn candidate_bound_reproducer_identity_tracks_bytes_and_refuses_untracked_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        git(&["init", "-q"]);
        std::fs::write(dir.path().join("code.py"), "value = 0\n").unwrap();
        git(&["add", "code.py"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "seed",
        ]);
        let clean = super::reproducer_candidate_hash(dir.path()).unwrap();
        std::fs::write(dir.path().join("code.py"), "value = 1\n").unwrap();
        let first = super::reproducer_candidate_hash(dir.path()).unwrap();
        let status = git(&["status", "--porcelain"]);
        std::fs::write(dir.path().join("code.py"), "value = 2\n").unwrap();
        assert_eq!(status, git(&["status", "--porcelain"]));
        assert_ne!(first, super::reproducer_candidate_hash(dir.path()).unwrap());
        assert_ne!(clean, first);
        std::fs::write(dir.path().join("helper.py"), "value = 3\n").unwrap();
        assert!(super::reproducer_candidate_hash(dir.path()).is_none());
    }

    #[test]
    fn candidate_bound_reproducer_drops_identity_and_output_after_mutation() {
        let mut record = super::IssueReproducerRecord::generated("");
        record.status = super::IssueReproducerStatus::Differs;
        record.current_output = "old pass".into();
        record.bind_candidate_run(Some("a".into()), Some("a".into()));
        assert_eq!(record.candidate_content_hash.as_deref(), Some("a"));
        record.bind_candidate_run(Some("a".into()), Some("b".into()));
        assert_eq!(record.status, super::IssueReproducerStatus::NotRun);
        assert!(record.current_output.is_empty());
        assert!(record.candidate_content_hash.is_none());
        let mut old = serde_json::to_value(&record).unwrap();
        old.as_object_mut()
            .unwrap()
            .remove("candidate_content_hash");
        let restored: super::IssueReproducerRecord = serde_json::from_value(old).unwrap();
        assert!(restored.candidate_content_hash.is_none());
    }

    #[test]
    fn candidate_bound_reproducer_refuses_index_hidden_edits() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        git(&["init", "-q"]);
        let file = dir.path().join("code.py");
        std::fs::write(&file, "value = 0\n").unwrap();
        git(&["add", "code.py"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "seed",
        ]);
        let clean = super::reproducer_candidate_hash(dir.path()).unwrap();
        for (hide, reveal) in [
            ("--assume-unchanged", "--no-assume-unchanged"),
            ("--skip-worktree", "--no-skip-worktree"),
        ] {
            git(&["update-index", hide, "code.py"]);
            std::fs::write(&file, "value = 1\n").unwrap();
            assert!(git(&["diff", "HEAD", "--binary"]).is_empty());
            assert!(
                super::reproducer_candidate_hash(dir.path()).is_none(),
                "{hide}"
            );
            // Inspection must not clear the worker's index flag itself.
            assert!(git(&["diff", "HEAD", "--binary"]).is_empty());
            git(&["update-index", reveal, "code.py"]);
            assert_ne!(super::reproducer_candidate_hash(dir.path()).unwrap(), clean);
            std::fs::write(&file, "value = 0\n").unwrap();
            assert_eq!(super::reproducer_candidate_hash(dir.path()).unwrap(), clean);
        }
    }
    use super::*;

    /// X2d (b18 pytest-dev__pytest-5809): a snippet that references a file
    /// the issue author had fails with the same FileNotFoundError on both
    /// sides; that is no validated reproducer, so it must not hard-fail the
    /// correct fix. A genuine assertion failure still reads as Unchanged.
    #[test]
    fn x2d_an_environment_error_on_both_sides_is_not_a_validated_reproducer() {
        let side = |out: &str| ReproducerSide::Completed {
            ok: false,
            output: out.to_string(),
        };
        let trace = "Traceback (most recent call last):\n  File \"r.py\", line 3, in <module>\n    open('data.txt')\nFileNotFoundError: [Errno 2] No such file or directory: 'data.txt'\n";
        let record = judge_reproducer_runs(SnippetLang::Python, side(trace), side(trace));
        assert_eq!(record.status, IssueReproducerStatus::NotRun);
        let why = record.why.unwrap();
        assert!(why.contains("environment error"), "{why}");
        assert!(why.contains("FileNotFoundError"), "{why}");
        let node = "Error: ENOENT: no such file or directory, open 'a.json'\n    at x\n{ errno: -2, code: 'ENOENT' }";
        assert_eq!(
            judge_reproducer_runs(SnippetLang::Python, side(node), side(node)).status,
            IssueReproducerStatus::NotRun
        );
        let assertion = "Traceback (most recent call last):\n  File \"r.py\", line 2, in <module>\nAssertionError: 1 != 2\n";
        assert_eq!(
            judge_reproducer_runs(SnippetLang::Python, side(assertion), side(assertion)).status,
            IssueReproducerStatus::Unchanged
        );
    }

    /// A python-fenced reproducer, an expected sentence and a reported one.
    const FENCED: &str = "Fix the bug in the renderer.\n\nReproduce:\n```python\nfrom shapes import render_circle\nprint(render_circle(radius=2))\n```\nThis prints `<circle r=\"0\">` but it should print `<circle r=\"2\">`.\n";
    /// The planner-written shape: an inline call, an unlabelled traceback, a
    /// "Required behavior" paragraph.
    const TRACEBACK: &str = "Fix the issue where `denest` raises IndexError instead of returning the expression unchanged.\n\nReproduce: `denest((3 - root(2))/2)` raises:\n```\n  File \"pkg/denest.py\", line 132, in denest\n    z = _denest0(expr)\n  File \"pkg/denest.py\", line 242, in _denest0\n    return expr.func(*args)\nIndexError: tuple index out of range\n```\n\nRequired behavior: when an expression cannot be denested it must be returned unchanged, no exception.\n";
    /// A doctest-style report.
    const DOCTEST: &str = "Rounding is off.\n>>> from money import to_cents\n>>> to_cents(1.005)\n100\nExpected output is 101 for that input.\n";

    fn ak_snippet(code: &str) -> IssueSnippet {
        IssueSnippet {
            lang: SnippetLang::Python,
            code: code.to_string(),
        }
    }

    fn ak_side(ok: bool, output: &str) -> ReproducerSide {
        ReproducerSide::Completed {
            ok,
            output: output.to_string(),
        }
    }

    #[test]
    fn ak_test_definitions_run_through_the_runner_and_compare_pass_fail() {
        let snippet =
            ak_snippet("import pytest\n\n@pytest.mark.skip\ndef test_x():\n    assert 0\n");
        assert_eq!(snippet_shape(&snippet), SnippetShape::DefinesTests);
        let ReproducerPlan::Runner {
            file,
            program,
            args,
            label,
        } = plan_reproducer_run(&snippet, true)
        else {
            panic!("expected a runner plan");
        };
        assert_eq!(label, "pytest");
        assert_eq!(program, "python3");
        assert_eq!(
            args.join(" "),
            "-m pytest -q -x -p no:cacheprovider test_permagent_issue_reproducer.py"
        );
        assert_eq!(file, REPRODUCER_TEST_FILE);
        let differs = judge_runner_reproducer_runs(
            SnippetLang::Python,
            &label,
            ak_side(false, "1 failed in 0.02s"),
            ak_side(true, "1 passed in 0.01s"),
        );
        assert_eq!(differs.status, IssueReproducerStatus::Differs);
        assert_eq!(differs.runner.as_deref(), Some("pytest"));
        let same = judge_runner_reproducer_runs(
            SnippetLang::Python,
            &label,
            ak_side(false, "1 failed in 0.02s"),
            ak_side(false, "1 failed in 0.01s"),
        );
        assert_eq!(same.status, IssueReproducerStatus::Unchanged);
        // Lane R1: it passed on the seed too, so it is no validated reproducer.
        let passes = judge_runner_reproducer_runs(
            SnippetLang::Python,
            &label,
            ak_side(true, "1 passed in 0.02s"),
            ak_side(true, "1 passed in 0.01s"),
        );
        assert_eq!(passes.status, IssueReproducerStatus::NotRun);
        let none = judge_runner_reproducer_runs(
            SnippetLang::Python,
            &label,
            ak_side(true, "no tests ran in 0.01s"),
            ak_side(true, "no tests ran in 0.01s"),
        );
        assert_eq!(none.status, IssueReproducerStatus::NotRun);
        assert!(none.why.unwrap().starts_with("no observable"));
    }

    #[test]
    fn ak_definitions_only_without_a_runner_is_not_run() {
        let snippet = ak_snippet("def test_x():\n    assert 1 == 1\n");
        assert_eq!(
            plan_reproducer_run(&snippet, false),
            ReproducerPlan::NotRun(
                "defines tests only: the issue's snippet defines test functions and calls none, \
                 and the project has no test runner the host knows"
                    .to_string()
            )
        );
        let helpers = ak_snippet("class A:\n    pass\n\ndef helper():\n    return 1\n");
        assert!(matches!(
            plan_reproducer_run(&helpers, true),
            ReproducerPlan::NotRun(why) if why.starts_with("no observable")
        ));
        let printing = ak_snippet("def f():\n    return 1\nprint(f())\n");
        assert_eq!(plan_reproducer_run(&printing, true), ReproducerPlan::Direct);
    }

    #[test]
    fn ak_prints_nothing_and_exits_zero_on_both_sides_is_no_observable() {
        let record = judge_reproducer_runs(
            SnippetLang::Python,
            ak_side(true, ""),
            ak_side(true, "  \n"),
        );
        assert_eq!(record.status, IssueReproducerStatus::NotRun);
        assert!(record.why.unwrap().starts_with("no observable"));
        let differs = judge_reproducer_runs(
            SnippetLang::Python,
            ak_side(true, "<circle r=\"0\">"),
            ak_side(true, "<circle r=\"2\">"),
        );
        assert_eq!(differs.status, IssueReproducerStatus::Differs);
        assert_eq!(differs.runner, None);
    }

    #[test]
    fn ag1_extracts_a_fenced_reproducer_its_calls_and_expected_actual() {
        let o = extract_issue_observable(FENCED);
        assert_eq!(o.entry_points, vec!["render_circle".to_string()]);
        assert_eq!(o.reproducers.len(), 1);
        assert_eq!(o.reproducers[0].lang, SnippetLang::Python);
        assert!(o.reproducers[0].code.contains("render_circle(radius=2)"));
        assert!(
            o.expected.iter().any(|s| s.contains("should print")),
            "{o:?}"
        );
        assert!(o.actual.iter().any(|s| s.contains("but it should")) || !o.expected.is_empty());
    }

    #[test]
    fn ag1_extracts_a_traceback_entry_frame_and_inline_call() {
        let o = extract_issue_observable(TRACEBACK);
        assert!(o.entry_points.contains(&"denest".to_string()), "{o:?}");
        assert!(
            !o.entry_points.contains(&"_denest0".to_string()),
            "only the entry frame of a traceback names an entry point: {o:?}"
        );
        assert!(
            o.expected.iter().any(|s| s.contains("returned unchanged")),
            "{o:?}"
        );
        assert!(
            o.actual.iter().any(|s| s.contains("raises IndexError")),
            "{o:?}"
        );
        assert!(
            o.reproducers.is_empty(),
            "a traceback is not a runnable snippet"
        );
    }

    #[test]
    fn ag1_extracts_doctest_lines_as_a_python_snippet() {
        let o = extract_issue_observable(DOCTEST);
        assert_eq!(o.entry_points, vec!["to_cents".to_string()]);
        assert_eq!(o.reproducers.len(), 1);
        assert_eq!(o.reproducers[0].lang, SnippetLang::Python);
        assert_eq!(
            o.reproducers[0].code,
            "from money import to_cents\nto_cents(1.005)"
        );
        assert!(o
            .expected
            .iter()
            .any(|s| s.contains("Expected output is 101")));
    }

    #[test]
    fn ag1_extracts_nothing_from_plain_prose() {
        let o = extract_issue_observable(
            "Tidy up the module layout and rename a few helpers for clarity. Then update the \
             changelog with a short note about the reorganisation.",
        );
        assert!(o.is_empty(), "{o:?}");
        assert!(o.reviewer_section().is_none());
    }

    #[test]
    fn ag1_shell_blocks_name_the_command_and_builtins_are_not_entry_points() {
        let o = extract_issue_observable(
            "Run:\n```bash\n$ mytool --dry-run report\n```\nand `print(len(x))`.",
        );
        assert!(o.entry_points.contains(&"mytool".to_string()), "{o:?}");
        assert!(!o.entry_points.contains(&"print".to_string()));
        assert!(!o.entry_points.contains(&"len".to_string()));
    }

    #[test]
    fn ag1_a_name_the_snippet_defines_is_not_an_entry_point() {
        let o = extract_issue_observable(
            "```python\ndef helper(x):\n    return x\nresult = library_call(helper(1))\n```\n",
        );
        assert_eq!(o.entry_points, vec!["library_call".to_string()]);
    }

    #[test]
    fn ag1_calls_inside_a_definition_body_are_scaffolding() {
        let o = extract_issue_observable(
            "```python\nclass Item(Base):\n    uid = AutoField(primary_key=True)\n\nitem = Item.objects.create(f=True)\nitem.reset()\n```\n",
        );
        assert_eq!(
            o.entry_points,
            vec!["create".to_string(), "reset".to_string()]
        );
    }

    #[test]
    fn ag1_reviewer_section_states_the_duty_only_when_an_expectation_exists() {
        let o = extract_issue_observable(FENCED);
        let section = o.reviewer_section().expect("an expectation was extracted");
        assert!(section.contains(crate::cost_router::review_gate::ISSUE_EXPECTED_BEHAVIOUR_MARKER));
        assert!(section.contains("EXPECTED_BEHAVIOUR_CHECKED"));
        assert!(section.contains("render_circle"));
    }

    #[test]
    fn ag2_referenced_entry_points_match_whole_identifiers_only() {
        let texts = vec!["result = latex_printer(x)\nassert render_circle(2)".to_string()];
        let names = vec!["latex".to_string(), "render_circle".to_string()];
        assert_eq!(
            referenced_entry_points(&texts, &names),
            vec!["render_circle".to_string()]
        );
    }

    #[test]
    fn ag2_off_target_detail_names_the_entry_points_and_the_expectation() {
        let o = extract_issue_observable(FENCED);
        let detail = off_target_detail(&o);
        assert!(
            detail.contains("does not exercise `render_circle`"),
            "{detail}"
        );
        assert!(detail.contains("expected behaviour is"), "{detail}");
    }

    /// Lane R1 (ruling 18): the validated-reproducer rule, mirrored by the
    /// replay's `judge_reproducer`.
    #[test]
    fn r1_a_reproducer_is_validated_only_by_a_failure_signal_at_the_seed() {
        let side = |ok: bool, out: &str| ReproducerSide::Completed {
            ok,
            output: out.to_string(),
        };
        let judge = |b, c| judge_reproducer_runs(SnippetLang::Python, b, c).status;
        // sympy-19346: identical output, exit 0 -> NotRun (Unverified).
        assert_eq!(
            judge(side(true, "[Symbol('x')]"), side(true, "[Symbol('x')]")),
            IssueReproducerStatus::NotRun
        );
        // sympy-13031: a SyntaxWarning is the only difference / only output.
        let warn = "d.py:3188: SyntaxWarning: \"is\" with a literal\n  if x is 1:\nok";
        assert_eq!(
            judge(side(true, warn), side(true, "ok")),
            IssueReproducerStatus::NotRun
        );
        assert_eq!(
            judge(side(true, warn), side(true, warn)),
            IssueReproducerStatus::NotRun
        );
        // Traceback at the seed, clean at the tip: validated pass.
        let trace = "Traceback (most recent call last):\n  File \"r.py\", line 1\nIndexError: x\n";
        assert_eq!(
            judge(side(false, trace), side(true, "fine")),
            IssueReproducerStatus::Differs
        );
        // Traceback at both: validated and still failing (hard, as before).
        assert_eq!(
            judge(side(false, trace), side(false, trace)),
            IssueReproducerStatus::Unchanged
        );
    }

    #[test]
    fn ag3_the_same_output_on_both_sides_is_unchanged() {
        let side = |out: &str| ReproducerSide::Completed {
            ok: true,
            output: out.to_string(),
        };
        // Lane R1: identical output with exit 0 and no traceback is NOT a
        // validated still-failing reproducer.
        let unchanged = judge_reproducer_runs(SnippetLang::Python, side("I\n"), side("I\n"));
        assert_eq!(unchanged.status, IssueReproducerStatus::NotRun);
        assert!(unchanged.why.unwrap().contains("no failure signal"));
        let failing = |out: &str| ReproducerSide::Completed {
            ok: false,
            output: out.to_string(),
        };
        let still = judge_reproducer_runs(SnippetLang::Python, failing("I\n"), failing("I\n"));
        assert_eq!(still.status, IssueReproducerStatus::Unchanged);
        assert_eq!(still.quoted_output(), "I");
        let differs = judge_reproducer_runs(SnippetLang::Python, side("I\n"), side("3/2\n"));
        assert_eq!(differs.status, IssueReproducerStatus::Differs);
    }

    /// (b) A snippet that fails at the seed and still fails with the change
    /// stays `Unchanged` even when its failure text changed, and records why;
    /// (b'), (a) and (c) keep their status. Both outputs are retained.
    /// astropy-14096: an error-message issue's fix still raises the same
    /// exception, with the right message. That is not judged (never Fail); a
    /// still-failing assertion with a new value, or a different exception
    /// type, stays `Unchanged`.
    #[test]
    fn same_exception_with_a_new_message_is_not_judged() {
        let side = |ok: bool, out: &str| ReproducerSide::Completed {
            ok,
            output: out.to_string(),
        };
        let judge = |b, c| judge_reproducer_runs(SnippetLang::Python, b, c);
        let tb = |last: &str| {
            format!("Traceback (most recent call last):\n  File \"r.py\", line 9, in <module>\n{last}\n")
        };
        let renamed = judge(
            side(
                false,
                &tb("AttributeError: 'custom_coord' object has no attribute 'prop'"),
            ),
            side(
                false,
                &tb("AttributeError: 'custom_coord' object has no attribute 'random_attr'"),
            ),
        );
        assert_eq!(renamed.status, IssueReproducerStatus::NotRun);
        assert_eq!(renamed.why.as_deref(), Some(SAME_EXCEPTION_NEW_MESSAGE_WHY));
        assert_eq!(renamed.fails_with_change_reason(), None);

        let assertion = judge(
            side(false, &tb("AssertionError: got 2")),
            side(false, &tb("AssertionError: got 3")),
        );
        assert_eq!(assertion.status, IssueReproducerStatus::Unchanged);

        let other_type = judge(
            side(false, &tb("AttributeError: no attribute 'prop'")),
            side(false, &tb("TypeError: unsupported operand")),
        );
        assert_eq!(other_type.status, IssueReproducerStatus::Unchanged);
        assert_eq!(other_type.why.as_deref(), Some(STILL_FAILS_DIFFERENTLY_WHY));

        assert_eq!(
            final_exception(&tb("django.core.exceptions.ValidationError: ['bad']")),
            Some((
                "django.core.exceptions.ValidationError".into(),
                "['bad']".into()
            ))
        );
    }

    #[test]
    fn failing_on_both_sides_with_different_text_stays_unchanged() {
        let side = |ok: bool, out: &str| ReproducerSide::Completed {
            ok,
            output: out.to_string(),
        };
        let judge = |b, c| judge_reproducer_runs(SnippetLang::Python, b, c);
        let assertion = "Traceback (most recent call last):\n  File \"<stdin>\", line 2, in <module>\nAssertionError\n";
        let other_error = "Traceback (most recent call last):\n  File \"m.py\", line 4, in f\nValueError: unsupported input\n";
        let both = judge(side(false, assertion), side(false, other_error));
        assert_eq!(both.status, IssueReproducerStatus::Unchanged);
        assert_eq!(both.why.as_deref(), Some(STILL_FAILS_DIFFERENTLY_WHY));
        assert_eq!(
            both.fails_with_change_reason(),
            Some(STILL_FAILS_DIFFERENTLY_WHY)
        );
        assert!(both.baseline_output.contains("AssertionError"), "{both:?}");
        assert!(both.current_output.contains("ValueError"), "{both:?}");
        let same = judge(side(false, assertion), side(false, assertion));
        assert_eq!(same.status, IssueReproducerStatus::Unchanged);
        assert_eq!(same.why, None);
        assert_eq!(same.fails_with_change_reason(), None);
        assert_eq!(
            judge(side(false, assertion), side(true, "ok\n")).status,
            IssueReproducerStatus::Differs
        );
        assert_eq!(
            judge(
                side(true, "<circle r=\"0\">"),
                side(true, "<circle r=\"2\">")
            )
            .status,
            IssueReproducerStatus::Differs
        );
        assert_eq!(
            judge(
                side(false, "NameError: name 'x' is not defined"),
                side(false, "TypeError: bad")
            )
            .status,
            IssueReproducerStatus::NotRun
        );
    }

    /// An arbitrary `why` on an `Unchanged` record is never read as a
    /// fails-with-change reason; only the two shared reasons are.
    #[test]
    fn only_the_shared_reasons_count_as_a_fails_with_change_reason() {
        let mut record = IssueReproducerRecord::not_run("defines tests only");
        record.status = IssueReproducerStatus::Unchanged;
        assert_eq!(record.fails_with_change_reason(), None);
        record.why = Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY.to_string());
        assert_eq!(
            record.fails_with_change_reason(),
            Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY)
        );
        record.status = IssueReproducerStatus::NotRun;
        assert_eq!(record.fails_with_change_reason(), None);
    }

    /// The runner path: a snippet that passed the runner at the seed and fails
    /// it with the change is `Unchanged` with the shared reason, never
    /// `Differs`; failing at the seed and passing with the change is `Differs`.
    #[test]
    fn the_runner_path_never_credits_a_runner_failure_at_the_tip() {
        let breaks = judge_runner_reproducer_runs(
            SnippetLang::Python,
            "pytest",
            ak_side(true, "1 passed in 0.01s"),
            ak_side(false, "1 failed in 0.02s"),
        );
        assert_eq!(breaks.status, IssueReproducerStatus::Unchanged);
        assert_eq!(
            breaks.fails_with_change_reason(),
            Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY)
        );
        assert_eq!(breaks.runner.as_deref(), Some("pytest"));
        let fixes = judge_runner_reproducer_runs(
            SnippetLang::Python,
            "pytest",
            ak_side(false, "1 failed in 0.02s"),
            ak_side(true, "1 passed in 0.01s"),
        );
        assert_eq!(fixes.status, IssueReproducerStatus::Differs);
        assert_eq!(fixes.why, None);
    }

    /// One table, both judges: for every completed-run shape the harness's
    /// `judge_reproducer_runs` and the offline replay's `judge_reproducer` give
    /// the same status and reason and keep both outputs, and the replay reads
    /// every `unchanged` shape here as a validated reproducer.
    #[test]
    fn harness_and_replay_judges_agree_on_every_completed_run_shape() {
        use permagent_eval::replay_facts::{judge_reproducer, Side};
        let assertion = "Traceback (most recent call last):\n  File \"<stdin>\", line 2, in <module>\nAssertionError";
        let value_error = "Traceback (most recent call last):\n  File \"<stdin>\", line 2, in <module>\n  File \"textkit/slug.py\", line 4, in slugify\n    raise ValueError(\"punctuation is not supported\")\nValueError: punctuation is not supported";
        let not_found = "Traceback (most recent call last):\n  File \"<stdin>\", line 1, in <module>\nFileNotFoundError: [Errno 2] No such file or directory: 'data.txt'";
        let name_error = "Traceback (most recent call last):\n  File \"<stdin>\", line 1, in <module>\nNameError: name 'slugify' is not defined";
        // Exits 0, but the output carries a traceback: the seed shows the failure.
        let signal_seed = "Traceback (most recent call last):\n  File \"<stdin>\", line 3, in <module>\nIndexError: list index out of range";
        let env_why =
            "the issue's snippet could not run with the change (environment error at the \
                       tip: FileNotFoundError: [Errno 2] No such file or directory: 'data.txt')";
        let still = Some(STILL_FAILS_DIFFERENTLY_WHY);
        let completes = Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY);
        // (shape, seed ok, seed output, tip ok, tip output, status, why)
        #[allow(clippy::type_complexity)]
        let table: [(&str, bool, &str, bool, &str, &str, Option<&str>); 8] = [
            ("a", false, assertion, true, "slugify ok", "differs", None),
            (
                "b",
                false,
                assertion,
                false,
                value_error,
                "unchanged",
                still,
            ),
            ("b'", false, assertion, false, assertion, "unchanged", None),
            (
                "c",
                true,
                "hello,-world!",
                true,
                "hello-world",
                "differs",
                None,
            ),
            (
                "d1",
                true,
                "hello,-world!",
                false,
                not_found,
                "not_run",
                Some(env_why),
            ),
            (
                "d2",
                true,
                signal_seed,
                false,
                value_error,
                "unchanged",
                still,
            ),
            (
                "d3",
                true,
                "hello,-world!",
                false,
                value_error,
                "unchanged",
                completes,
            ),
            (
                "d4",
                true,
                "hello,-world!",
                false,
                name_error,
                "unchanged",
                completes,
            ),
        ];
        let status_name = |status: IssueReproducerStatus| match status {
            IssueReproducerStatus::Differs => "differs",
            IssueReproducerStatus::Unchanged => "unchanged",
            IssueReproducerStatus::NotRun => "not_run",
        };
        for (shape, seed_ok, seed_out, tip_ok, tip_out, status, why) in table {
            let harness = judge_reproducer_runs(
                SnippetLang::Python,
                ReproducerSide::Completed {
                    ok: seed_ok,
                    output: format!("{seed_out}\n"),
                },
                ReproducerSide::Completed {
                    ok: tip_ok,
                    output: format!("{tip_out}\n"),
                },
            );
            let replay = judge_reproducer(
                Side::Completed {
                    ok: seed_ok,
                    output: format!("{seed_out}\n"),
                },
                Side::Completed {
                    ok: tip_ok,
                    output: format!("{tip_out}\n"),
                },
            );
            assert_eq!(status_name(harness.status), status, "{shape}: {harness:?}");
            assert_eq!(replay.status, status, "{shape}: {replay:?}");
            assert_eq!(harness.why.as_deref(), why, "{shape}: {harness:?}");
            assert_eq!(replay.why.as_deref(), why, "{shape}: {replay:?}");
            assert_eq!(harness.baseline_output, seed_out, "{shape}");
            assert_eq!(harness.current_output, tip_out, "{shape}");
            assert_eq!(replay.baseline_output, seed_out, "{shape}");
            assert_eq!(replay.current_output, tip_out, "{shape}");
            if status == "unchanged" {
                assert!(replay.unchanged_is_validated(), "{shape}: {replay:?}");
                assert_eq!(harness.fails_with_change_reason(), why, "{shape}");
            }
        }
    }

    #[test]
    fn ag3_an_unrunnable_or_empty_reproducer_is_recorded_not_judged() {
        let failed = |out: &str| ReproducerSide::Completed {
            ok: false,
            output: out.to_string(),
        };
        let nameless = judge_reproducer_runs(
            SnippetLang::Python,
            failed("NameError: name 'x' is not defined"),
            failed("NameError: name 'x' is not defined"),
        );
        assert_eq!(nameless.status, IssueReproducerStatus::NotRun);
        assert!(nameless
            .why
            .as_deref()
            .unwrap()
            .contains("not self-contained"));
        let silent = ReproducerSide::Completed {
            ok: true,
            output: String::new(),
        };
        let empty = judge_reproducer_runs(SnippetLang::Python, silent.clone(), silent);
        assert_eq!(empty.status, IssueReproducerStatus::NotRun);
        let timed_out = judge_reproducer_runs(
            SnippetLang::Python,
            ReproducerSide::Unusable("timed out".to_string()),
            failed("x"),
        );
        assert_eq!(timed_out.status, IssueReproducerStatus::NotRun);
    }

    #[test]
    fn ag3_commands_are_built_for_python_and_refused_for_dangerous_shell() {
        let python = IssueSnippet {
            lang: SnippetLang::Python,
            code: "print(1)".to_string(),
        };
        assert!(reproducer_command(&python)
            .unwrap()
            .starts_with("python3 - <<"));
        let shell = |code: &str| IssueSnippet {
            lang: SnippetLang::Shell,
            code: code.to_string(),
        };
        assert_eq!(
            reproducer_command(&shell("$ mytool run\noutput")).unwrap(),
            "mytool run"
        );
        assert!(reproducer_command(&shell("$ rm -rf build")).is_err());
        assert!(reproducer_command(&shell("just output")).is_err());
    }

    #[test]
    fn ag3_the_reproducer_is_run_once_per_goal_and_again_only_after_an_unchanged_result() {
        let goal = "ag3-goal-registry-a";
        assert!(claim_issue_reproducer_run(goal));
        note_issue_reproducer_result(
            goal,
            judge_reproducer_runs(
                SnippetLang::Python,
                ReproducerSide::Completed {
                    ok: true,
                    output: "a".into(),
                },
                ReproducerSide::Completed {
                    ok: true,
                    output: "b".into(),
                },
            ),
        );
        assert!(
            !claim_issue_reproducer_run(goal),
            "a differing reproducer is not run again"
        );
        assert_eq!(
            issue_reproducer_for(goal).unwrap().status,
            IssueReproducerStatus::Differs
        );

        let unchanged_goal = "ag3-goal-registry-b";
        // Lane R1: an unchanged record needs a failure signal at the seed.
        let same = || {
            judge_reproducer_runs(
                SnippetLang::Python,
                ReproducerSide::Completed {
                    ok: false,
                    output: "a".into(),
                },
                ReproducerSide::Completed {
                    ok: false,
                    output: "a".into(),
                },
            )
        };
        assert!(claim_issue_reproducer_run(unchanged_goal));
        note_issue_reproducer_result(unchanged_goal, same());
        assert!(
            claim_issue_reproducer_run(unchanged_goal),
            "one re-run after the send-back"
        );
        note_issue_reproducer_result(unchanged_goal, same());
        assert!(
            !claim_issue_reproducer_run(unchanged_goal),
            "never a third time"
        );

        let unrunnable = "ag3-goal-registry-c";
        assert!(claim_issue_reproducer_run(unrunnable));
        note_issue_reproducer_result(unrunnable, IssueReproducerRecord::not_run("no interpreter"));
        assert!(
            claim_issue_reproducer_run(unrunnable),
            "an unrunnable attempt may be retried"
        );
        assert_eq!(
            issue_reproducer_for(unrunnable).unwrap().why.as_deref(),
            Some("no interpreter")
        );
    }
}
