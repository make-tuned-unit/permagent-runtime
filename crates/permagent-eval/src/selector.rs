//! Lane N (DAG X, ruling 16): the selector that breaks ties between the
//! candidates of a best-of-N goal, as pure functions.
//!
//! The harness (`permagent::agents::platform_extensions::orchestrator::
//! acceptance_wiring::plan_landing`) and the replay ([`crate::replay`]) both
//! call [`select_among_ties`], so "what the replay says the selector would
//! have landed" and "what the harness landed" cannot drift apart, the same
//! discipline as [`crate::landing`].
//!
//! Why it exists: in `filters` mode most landings are `Unverified` (36 of 59
//! in b19), and a zero-token estimate over b18+b19 showed that a second
//! independent attempt adds +8 landed on 59 only if the landing rule can tell
//! two `Unverified` candidates apart; `landing_order` cannot in 29 of 59 tasks
//! (tier, penalty and verified facts tie at the top). The selector runs ONLY
//! over that tie, in this order:
//!
//! 1. [`SelectorRule::Agreement`]: two independent attempts that made the same
//!    change (diffs equal once index lines, whitespace-only changes, context
//!    and hunk line numbers are normalised) corroborate each other; land the
//!    earlier.
//! 2. [`SelectorRule::CrossReproducer`]: the goal's validated generated
//!    reproducer (fails at the seed) run at each tied tip; a tip that passes
//!    it outranks one that fails it.
//! 3. [`SelectorRule::PairwiseReview`]: one reviewer call over the issue and
//!    both diffs, asked twice with the order swapped; only a verdict that
//!    survives the swap counts.
//! 4. Otherwise: no selection, and the existing rule (score, then lane R3's
//!    smaller normalised diff, `selector=minimal_diff`, then standing, then the
//!    later attempt) decides.

use crate::landing::{landing_order, LandingCandidate, LandingTier};
use serde_json::{json, Value};

/// The environment knob (and `permagent-eval run --best-of N` flag) that turns
/// best-of-N attempts on. `1` (or unset) is today's single attempt.
pub const BEST_OF_ENV: &str = "PERMAGENT_BEST_OF";

/// Most independent attempts a goal dispatches. The design rules N=2: two
/// attempts is the measured headroom (+8 of 59), a third is not.
pub const BEST_OF_MAX: u32 = 2;

/// Pure: the attempt count a config text names: `1` when absent, unreadable
/// or below 1, capped at [`BEST_OF_MAX`].
pub fn parse_best_of(text: Option<&str>) -> u32 {
    text.and_then(|t| t.trim().parse::<u32>().ok())
        .unwrap_or(1)
        .clamp(1, BEST_OF_MAX)
}

/// Which rule broke a tie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectorRule {
    Agreement,
    CrossReproducer,
    PairwiseReview,
}

impl SelectorRule {
    /// The stable key printed as `selector=<key>` and logged on the card.
    pub fn key(self) -> &'static str {
        match self {
            SelectorRule::Agreement => "agreement",
            SelectorRule::CrossReproducer => "cross_reproducer",
            SelectorRule::PairwiseReview => "pairwise_review",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "agreement" => Some(SelectorRule::Agreement),
            "cross_reproducer" => Some(SelectorRule::CrossReproducer),
            "pairwise_review" => Some(SelectorRule::PairwiseReview),
            _ => None,
        }
    }
}

// ── diff normalisation ──────────────────────────────────────────────────────

/// Whether every edit block changes whitespace alone (or there are no edits).
/// This only disqualifies a whole patch from corroboration; it is never used
/// to compare two substantive patches. Keep their indentation and inline
/// whitespace intact (Astra review 2026-10-07).
pub fn diff_is_whitespace_only(diff: &str) -> bool {
    let mut removed = Vec::new();
    let mut added = Vec::new();
    for line in diff.lines() {
        if line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
            || line.starts_with("rename from")
            || line.starts_with("rename to")
            || line.starts_with("copy from")
            || line.starts_with("copy to")
            || line.starts_with("Binary files")
            || line == "GIT binary patch"
        {
            return false;
        }
        let edit = if line.starts_with("--- ") || line.starts_with("+++ ") {
            None
        } else {
            line.strip_prefix('-')
                .map(|s| (false, s))
                .or_else(|| line.strip_prefix('+').map(|s| (true, s)))
        };
        if let Some((addition, body)) = edit {
            let content: String = body.chars().filter(|c| !c.is_whitespace()).collect();
            if !content.is_empty() {
                if addition {
                    added.push(content);
                } else {
                    removed.push(content);
                }
            }
        } else if !line.starts_with("\\ No newline") {
            // Compare in order and within each block, never across files,
            // hunks or intervening context (a move is not whitespace alone).
            if removed != added {
                return false;
            }
            removed.clear();
            added.clear();
        }
    }
    removed == added
}

/// Pure: a diff reduced to what the change IS, so two attempts that made the
/// same change compare equal.
///
/// A wholly whitespace-only patch corroborates nothing and returns empty.
/// Otherwise the signature below stays strict, including whitespace-only
/// edits that accompany substantive changes.
///
/// Kept: file headers, added / removed lines with **leading** indentation and
/// in-line content preserved; only trailing whitespace on each line is trimmed
/// and CRLF is normalised to LF. Dropped: `index` lines (blob ids differ
/// between attempts), hunk header line numbers (the section text after `@@`
/// stays), context lines, blank added / removed lines, and a removed line
/// re-added unchanged in the same block (trailing-whitespace-only edit).
/// Per-file hunks are sorted by path so file order cannot fake agreement.
/// (Astra review 2026-10-07: do not collapse internal whitespace — Python
/// indentation and string literals must stay distinct.)
pub fn normalise_diff(diff: &str) -> String {
    if diff_is_whitespace_only(diff) {
        return String::new();
    }
    let diff = diff.replace("\r\n", "\n");
    let mut files: Vec<(String, Vec<String>)> = Vec::new();
    let mut current_key = String::new();
    let mut current: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut added: Vec<String> = Vec::new();

    fn trim_end_line(s: &str) -> String {
        s.trim_end_matches([' ', '\t']).to_string()
    }

    fn flush_hunk(out: &mut Vec<String>, removed: &mut Vec<String>, added: &mut Vec<String>) {
        let mut kept_added: Vec<String> = Vec::new();
        for line in added.drain(..) {
            if let Some(pos) = removed.iter().position(|r| *r == line) {
                removed.remove(pos);
            } else {
                kept_added.push(line);
            }
        }
        out.extend(removed.drain(..).map(|l| format!("-{l}")));
        out.extend(kept_added.into_iter().map(|l| format!("+{l}")));
    }

    fn file_sort_key(line: &str) -> String {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            rest.split_whitespace().nth(1).unwrap_or(rest).to_string()
        } else {
            line.to_string()
        }
    }

    fn push_file(files: &mut Vec<(String, Vec<String>)>, key: String, body: Vec<String>) {
        if body.is_empty() {
            return;
        }
        files.push((key, body));
    }

    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            flush_hunk(&mut current, &mut removed, &mut added);
            if !current.is_empty() || !current_key.is_empty() {
                push_file(&mut files, current_key.clone(), current);
                current = Vec::new();
            }
            current_key = file_sort_key(line);
            current.push(trim_end_line(line));
        } else if line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
            || line.starts_with("rename from")
            || line.starts_with("rename to")
            || line.starts_with("Binary files")
        {
            flush_hunk(&mut current, &mut removed, &mut added);
            current.push(trim_end_line(line));
        } else if line.starts_with("index ")
            || line.starts_with("similarity index")
            || line.starts_with("dissimilarity index")
            || line.starts_with("\\ No newline")
        {
            continue;
        } else if let Some(rest) = line.strip_prefix("@@") {
            flush_hunk(&mut current, &mut removed, &mut added);
            let section = rest.split_once("@@").map(|(_, tail)| tail).unwrap_or("");
            current.push(format!("@@{}", trim_end_line(section)));
        } else if let Some(body) = line.strip_prefix('-') {
            let body = trim_end_line(body);
            if !body.is_empty() {
                removed.push(body);
            }
        } else if let Some(body) = line.strip_prefix('+') {
            let body = trim_end_line(body);
            if !body.is_empty() {
                added.push(body);
            }
        } else {
            flush_hunk(&mut current, &mut removed, &mut added);
        }
    }
    flush_hunk(&mut current, &mut removed, &mut added);
    if !current.is_empty() || !current_key.is_empty() {
        push_file(&mut files, current_key, current);
    }

    files.sort_by(|(a, _), (b, _)| a.cmp(b));
    let mut out: Vec<String> = Vec::new();
    for (_, body) in files {
        out.extend(body);
    }
    if !out
        .iter()
        .any(|l| l.starts_with('-') && !l.starts_with("--- "))
        && !out
            .iter()
            .any(|l| l.starts_with('+') && !l.starts_with("+++ "))
    {
        return String::new();
    }
    out.join("\n")
}

/// Pure: how many lines a diff changes once normalised (added plus removed,
/// file headers excluded). `None` for a diff that changes nothing. Lane R3's
/// minimal-diff tie-break compares this between candidates
/// ([`crate::landing::landing_order`]).
pub fn diff_changed_lines(diff: &str) -> Option<u32> {
    let normal = normalise_diff(diff);
    if normal.is_empty() {
        return None;
    }
    Some(
        normal
            .lines()
            .filter(|l| {
                (l.starts_with('+') && !l.starts_with("+++ "))
                    || (l.starts_with('-') && !l.starts_with("--- "))
            })
            .count() as u32,
    )
}

/// Pure: whether two diffs make the same change (see [`normalise_diff`]).
/// Two empty changes do not agree: nothing corroborates nothing.
pub fn diffs_agree(a: &str, b: &str) -> bool {
    let a = normalise_diff(a);
    !a.is_empty() && a == normalise_diff(b)
}

/// Pure: a short stable signature of a diff's normalised form (FNV-1a 64 as
/// 16 hex digits; stable across builds, unlike `DefaultHasher`). `None` for a
/// diff that changes nothing. The harness logs it on the candidate-log entry
/// so the replay can compare candidates without a workspace.
pub fn diff_signature(diff: &str) -> Option<String> {
    let normal = normalise_diff(diff);
    if normal.is_empty() {
        return None;
    }
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in normal.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    Some(format!("{hash:016x}"))
}

// ── the pairwise reviewer verdict ───────────────────────────────────────────

/// Which of the two diffs a reviewer call preferred, as the call was shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    A,
    B,
    Tie,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::A => "A",
            Side::B => "B",
            Side::Tie => "tie",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "A" | "a" => Some(Side::A),
            "B" | "b" => Some(Side::B),
            "tie" | "Tie" | "TIE" => Some(Side::Tie),
            _ => None,
        }
    }
}

/// One reviewer reply: `{winner: "A"|"B"|"tie", confidence: 0..1, reason}`.
#[derive(Debug, Clone, PartialEq)]
pub struct PairwiseReply {
    pub winner: Side,
    pub confidence: f64,
    pub reason: String,
}

/// Pure: the reply in a model's text. The text is strict JSON, but a model may
/// wrap it in a fence or prose, so the first `{ ... }` object is taken.
/// `None` when it is not a reply (no object, no readable winner): an unreadable
/// reply is no verdict, never a tie.
pub fn parse_pairwise_reply(text: &str) -> Option<PairwiseReply> {
    // The verdict is the LAST JSON object carrying a "winner" (reasoning,
    // possibly with braces from code, may come before it).
    let end = text.rfind('}')?;
    let prefix = text.get(..=end)?;
    let value: Value = prefix
        .char_indices()
        .filter(|&(_, c)| c == '{')
        .map(|(i, _)| i)
        .rev()
        .find_map(|start| {
            text.get(start..=end)
                .and_then(|slice| serde_json::from_str::<Value>(slice).ok())
                .filter(|v| v.get("winner").is_some())
        })?;
    let winner = Side::parse(value.get("winner")?.as_str()?)?;
    let confidence = value
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some(PairwiseReply {
        winner,
        confidence,
        reason,
    })
}

/// The pairwise reviewer's verdict on two candidates, from its two calls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PairwiseRecord {
    /// Candidate indices: `a` was shown first as "A" in the first call, `b`
    /// as "B"; the second call showed them swapped.
    pub a: usize,
    pub b: usize,
    /// The first call's answer (`None`: no usable reply).
    pub first: Option<Side>,
    /// The swapped call's answer.
    pub swapped: Option<Side>,
}

impl PairwiseRecord {
    /// The consistent winner: the candidate both calls preferred once the
    /// swap is undone. A tie, a missing reply or any disagreement is no
    /// winner (the position bias a swap exists to catch).
    pub fn winner(&self) -> Option<usize> {
        let first = match self.first? {
            Side::A => self.a,
            Side::B => self.b,
            Side::Tie => return None,
        };
        // In the swapped call "A" was candidate `b`.
        let swapped = match self.swapped? {
            Side::A => self.b,
            Side::B => self.a,
            Side::Tie => return None,
        };
        (first == swapped).then_some(first)
    }
}

/// What the harness logs on the first-shown candidate's log entry for a
/// pairwise review, and the replay reads back: `with` is the other
/// candidate's tip.
#[derive(Debug, Clone, PartialEq)]
pub struct PairwiseLog {
    pub with: String,
    pub first: Option<Side>,
    pub swapped: Option<Side>,
    pub confidence: Vec<f64>,
    pub reasons: Vec<String>,
}

impl PairwiseLog {
    pub fn to_value(&self) -> Value {
        json!({
            "with": self.with,
            "first": self.first.map(Side::label),
            "swapped": self.swapped.map(Side::label),
            "confidence": self.confidence,
            "reasons": self.reasons,
        })
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        let side = |key: &str| value.get(key).and_then(Value::as_str).and_then(Side::parse);
        Some(Self {
            with: value.get("with")?.as_str()?.to_string(),
            first: side("first"),
            swapped: side("swapped"),
            confidence: value
                .get("confidence")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default(),
            reasons: value
                .get("reasons")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

// ── the selection ───────────────────────────────────────────────────────────

/// The facts the selector reads about one candidate. Every fact is optional:
/// `None` is "not obtained", never a pass or a fail.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SelectorFacts {
    /// [`diff_signature`] of the candidate's diff.
    pub diff_signature: Option<String>,
    /// The goal's validated generated reproducer, run at this candidate's tip:
    /// `Some(true)` passes (the change fixes what the file shows),
    /// `Some(false)` fails.
    pub reproducer_passes: Option<bool>,
}

/// A selection: land `candidates[index]`, because of `rule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub index: usize,
    pub rule: SelectorRule,
}

/// The sort key the tie is defined over: tier, un-penalised, verified facts.
fn tie_key(c: &LandingCandidate) -> (LandingTier, bool, u8) {
    (c.tier, !c.penalised, c.verified_facts)
}

/// Pure: the indices of the non-`Fail` candidates that tie for the top on
/// tier, penalty and verified facts, in log order. Fewer than two means there
/// is nothing to select between.
pub fn tied_at_top(candidates: &[LandingCandidate]) -> Vec<usize> {
    let best = candidates
        .iter()
        .filter(|c| c.tier != LandingTier::Fail)
        .map(tie_key)
        .max();
    let Some(best) = best else {
        return Vec::new();
    };
    candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.tier != LandingTier::Fail && tie_key(c) == best)
        .map(|(i, _)| i)
        .collect()
}

/// Pure: break the tie at the top of `candidates`. `facts[i]` belongs to
/// `candidates[i]` (a shorter slice reads as no facts); `pairs` are the
/// pairwise reviewer records, by candidate index. `None` when the candidates
/// do not tie, or no rule can tell them apart.
pub fn select_among_ties(
    candidates: &[LandingCandidate],
    facts: &[SelectorFacts],
    pairs: &[PairwiseRecord],
) -> Option<Selection> {
    let tied = tied_at_top(candidates);
    if tied.len() < 2 {
        return None;
    }
    let fact = |i: usize| facts.get(i).cloned().unwrap_or_default();

    // (a) Agreement: the largest group of tied candidates with one signature,
    // counting distinct attempts only (two log copies of one fix corroborate
    // nothing). Two equally large groups corroborate nothing.
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for &i in &tied {
        let Some(signature) = fact(i).diff_signature else {
            continue;
        };
        match groups.iter_mut().find(|(s, _)| *s == signature) {
            Some((_, members)) => members.push(i),
            None => groups.push((signature, vec![i])),
        }
    }
    let strength = |members: &[usize]| -> usize {
        let mut attempts = std::collections::HashSet::new();
        for &i in members {
            attempts.insert(candidates[i].attempt);
        }
        attempts.len()
    };
    let largest = groups.iter().map(|(_, m)| strength(m)).max().unwrap_or(0);
    if largest >= 2
        && groups
            .iter()
            .filter(|(_, m)| strength(m) == largest)
            .count()
            == 1
    {
        let (_, members) = groups
            .iter()
            .find(|(_, m)| strength(m) == largest)
            .expect("a largest group exists");
        // "Land either (choose the earlier)": the earlier attempt, then the
        // earlier log position.
        let index = *members
            .iter()
            .min_by_key(|&&i| (candidates[i].attempt, i))
            .expect("a group has members");
        return Some(Selection {
            index,
            rule: SelectorRule::Agreement,
        });
    }

    // (b) Cross-reproducer: some tied tip passes the reproducer and some
    // fails it; the best of the passing ones.
    let passes: Vec<usize> = tied
        .iter()
        .copied()
        .filter(|&i| fact(i).reproducer_passes == Some(true))
        .collect();
    let fails = tied
        .iter()
        .any(|&i| fact(i).reproducer_passes == Some(false));
    if fails && !passes.is_empty() {
        let index = passes
            .iter()
            .copied()
            .max_by(|&a, &b| landing_order(&candidates[a], &candidates[b]).then(a.cmp(&b)))
            .expect("passes is not empty");
        return Some(Selection {
            index,
            rule: SelectorRule::CrossReproducer,
        });
    }

    // (c) Pairwise review: the first record over two tied candidates that has
    // a consistent winner.
    for pair in pairs {
        if tied.contains(&pair.a) && tied.contains(&pair.b) {
            if let Some(index) = pair.winner() {
                return Some(Selection {
                    index,
                    rule: SelectorRule::PairwiseReview,
                });
            }
        }
    }
    None
}

/// Pure: one index per normalised diff signature among `indices` (first wins).
pub fn dedupe_indices_by_signature(indices: &[usize], facts: &[SelectorFacts]) -> Vec<usize> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for &i in indices {
        let Some(signature) = facts.get(i).and_then(|f| f.diff_signature.clone()) else {
            continue;
        };
        if seen.insert(signature) {
            out.push(i);
        }
    }
    out
}

/// Pure: plurality vote over normalised signatures; `weights[i]` is how many
/// pool members share candidate `i`'s patch. Ties break toward the smaller
/// index. (Astra review 2026-10-07 offline selector gate.)
pub fn majority_vote_index(weights: &[(usize, u32)]) -> Option<usize> {
    if weights.is_empty() {
        return None;
    }
    let best = weights
        .iter()
        .max_by_key(|(i, w)| (*w, std::cmp::Reverse(*i)))
        .map(|(i, _)| *i);
    best
}

/// Pure: the candidate whose normalised diff changes the fewest lines; ties
/// toward the smaller index.
pub fn smallest_diff_index(diffs: &[&str]) -> Option<usize> {
    let mut best: Option<(usize, u32)> = None;
    for (i, diff) in diffs.iter().enumerate() {
        let lines = diff_changed_lines(diff).unwrap_or(u32::MAX);
        match best {
            None => best = Some((i, lines)),
            Some((bi, bl)) if lines < bl || (lines == bl && i < bi) => best = Some((i, lines)),
            _ => {}
        }
    }
    best.map(|(i, _)| i)
}

/// Pure: paths touched by a unified diff (`diff --git` / `---` / `+++` lines).
pub fn diff_file_paths(diff: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(p) = rest.split_whitespace().nth(1) {
                paths.push(p.trim_start_matches("b/").to_string());
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            if rest != "/dev/null" {
                paths.push(rest.trim_start_matches("b/").to_string());
            }
        }
    }
    paths
}

/// Pure: whether any path the diff touches appears in the issue text.
pub fn touches_issue_files(diff: &str, issue: &str) -> bool {
    diff_file_paths(diff)
        .iter()
        .any(|p| issue.contains(p.as_str()) || issue.contains(p.trim_start_matches("a/")))
}

/// Pure: expected number of correct picks when one candidate is chosen uniformly
/// at random from a pool with `correct` resolved members out of `total`.
pub fn random_expected_correct(correct: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        correct as f64 / total as f64
    }
}

/// Pure: apply a selection to the landing set by taking the tied candidates it
/// did not choose out of the running (their tier becomes `Fail` in this copy
/// only), so the unchanged landing rule then lands the chosen one with its
/// ordinary basis (a reviewed score, an escalation, a best effort).
pub fn exclude_unselected(landing: &mut [LandingCandidate], selection: Selection) {
    for index in tied_at_top(landing) {
        if index != selection.index {
            landing[index].tier = LandingTier::Fail;
        }
    }
}

/// Pure: the reviewer score an `agreement` winner takes from an identical
/// patch. `facts[i]` belongs to `candidates[i]`. Among the other non-`Fail`
/// candidates carrying the winner's diff signature (a reviewer scored the very
/// same patch), the highest score and the index it came from (the lower index
/// on equal scores); `None` when no such sibling has a score, or the winner
/// already holds one at least as high. A winner without a signature has no
/// sibling to agree with.
pub fn agreement_score(
    candidates: &[LandingCandidate],
    facts: &[SelectorFacts],
    winner: usize,
) -> Option<(usize, f64)> {
    let signature = facts.get(winner)?.diff_signature.as_ref()?;
    let own = candidates.get(winner)?.score;
    let (index, score) = candidates
        .iter()
        .enumerate()
        .filter(|(i, c)| {
            *i != winner
                && c.tier != LandingTier::Fail
                && facts.get(*i).and_then(|f| f.diff_signature.as_ref()) == Some(signature)
        })
        .filter_map(|(i, c)| c.score.filter(|s| s.is_finite()).map(|s| (i, s)))
        .max_by(|(ia, a), (ib, b)| a.total_cmp(b).then(ib.cmp(ia)))?;
    own.is_none_or(|own| score > own).then_some((index, score))
}

#[cfg(test)]
mod tests {

    #[test]
    fn pairwise_reply_after_reasoning_with_braces_is_parsed() {
        let text = "The issue wants `{x}` handled. Candidate A edits `fn f() { a }`.\n\
                    {\"winner\": \"B\", \"confidence\": 0.7, \"reason\": \"B fixes it\"}";
        let reply = parse_pairwise_reply(text).expect("parsed");
        assert_eq!(reply.winner, Side::B);
        assert!((reply.confidence - 0.7).abs() < 1e-9);
        assert!(parse_pairwise_reply("no verdict {x: 1}").is_none());
    }
    use super::*;

    fn cand(attempt: u32, tier: LandingTier) -> LandingCandidate {
        LandingCandidate {
            tier,
            score: None,
            standing_rank: 0,
            attempt,
            penalised: false,
            verified_facts: 0,
            diff_lines: None,
        }
    }

    const DIFF_A: &str = "diff --git a/src/a.py b/src/a.py\n\
index 1111111..2222222 100644\n\
--- a/src/a.py\n\
+++ b/src/a.py\n\
@@ -10,7 +10,7 @@ def size(self):\n\
     x = 1\n\
-    return 0\n\
+    return 1\n\
     y = 2\n";

    /// The same change from another attempt: other blob ids, other line
    /// numbers, other context, a whitespace-only difference on the new line.
    const DIFF_B: &str = "diff --git a/src/a.py b/src/a.py\n\
index 3333333..4444444 100644\n\
--- a/src/a.py\n\
+++ b/src/a.py\n\
@@ -42,9 +42,9 @@ def size(self):\n\
     z = 0\n\
-    return 0\n\
+    return 1   \n\
     w = 5\n";

    const DIFF_OTHER: &str = "diff --git a/src/a.py b/src/a.py\n\
index 1111111..5555555 100644\n\
--- a/src/a.py\n\
+++ b/src/a.py\n\
@@ -10,7 +10,7 @@ def size(self):\n\
-    return 0\n\
+    return len(self.items) or 1\n";

    fn scored(attempt: u32, tier: LandingTier, score: Option<f64>) -> LandingCandidate {
        LandingCandidate {
            score,
            ..cand(attempt, tier)
        }
    }

    fn signed(diff: &str) -> SelectorFacts {
        SelectorFacts {
            diff_signature: diff_signature(diff),
            ..SelectorFacts::default()
        }
    }

    /// The winner of an agreement takes the best score a reviewer gave the same
    /// patch: not a different patch's score, not a failed candidate's, and not
    /// when the winner already holds one at least as high.
    #[test]
    fn n2_agreement_takes_the_best_score_a_reviewer_gave_an_identical_patch() {
        let candidates = [
            scored(1, LandingTier::Unverified, None),
            scored(2, LandingTier::Unverified, Some(0.5)),
            scored(3, LandingTier::Unverified, Some(0.75)),
            scored(4, LandingTier::Unverified, Some(1.0)),
            scored(5, LandingTier::Fail, Some(1.0)),
        ];
        let facts = [
            signed(DIFF_A),
            signed(DIFF_B),
            signed(DIFF_A),
            signed(DIFF_OTHER),
            signed(DIFF_A),
        ];
        // Index 2 (0.75) beats index 1 (0.5); index 3 is another patch and
        // index 4 failed its filters, so neither counts.
        assert_eq!(agreement_score(&candidates, &facts, 0), Some((2, 0.75)));

        let mut held = candidates;
        held[0].score = Some(0.5);
        assert_eq!(agreement_score(&held, &facts, 0), Some((2, 0.75)));
        held[0].score = Some(0.75);
        assert_eq!(agreement_score(&held, &facts, 0), None, "equal is no gain");
        held[0].score = Some(1.0);
        assert_eq!(agreement_score(&held, &facts, 0), None);
    }

    #[test]
    fn n2_agreement_has_nothing_to_take_without_a_scored_identical_sibling() {
        let facts = [signed(DIFF_A), signed(DIFF_B), signed(DIFF_OTHER)];
        // The identical sibling was never scored; the scored one is another patch.
        let candidates = [
            scored(1, LandingTier::Unverified, None),
            scored(2, LandingTier::Unverified, None),
            scored(3, LandingTier::Unverified, Some(1.0)),
        ];
        assert_eq!(agreement_score(&candidates, &facts, 0), None);
        // A winner with no signature agrees with nothing.
        let unsigned = [
            SelectorFacts::default(),
            signed(DIFF_B),
            SelectorFacts::default(),
        ];
        let scored_sibling = [
            scored(1, LandingTier::Unverified, None),
            scored(2, LandingTier::Unverified, Some(1.0)),
            scored(3, LandingTier::Unverified, None),
        ];
        assert_eq!(agreement_score(&scored_sibling, &unsigned, 0), None);
        // Equal sibling scores: the earlier index is named as the source.
        let tied = [
            scored(1, LandingTier::Unverified, None),
            scored(2, LandingTier::Unverified, Some(0.5)),
            scored(3, LandingTier::Unverified, Some(0.5)),
        ];
        let same = [signed(DIFF_A), signed(DIFF_B), signed(DIFF_A)];
        assert_eq!(agreement_score(&tied, &same, 0), Some((1, 0.5)));
        assert_eq!(agreement_score(&tied, &same, 5), None);
    }

    #[test]
    fn n2_the_same_change_agrees_despite_index_lines_context_and_whitespace() {
        assert!(diffs_agree(DIFF_A, DIFF_B));
        assert_eq!(diff_signature(DIFF_A), diff_signature(DIFF_B));
        assert!(!diffs_agree(DIFF_A, DIFF_OTHER));
        assert_ne!(diff_signature(DIFF_A), diff_signature(DIFF_OTHER));
    }

    #[test]
    fn n2_a_whitespace_only_edit_and_an_empty_diff_corroborate_nothing() {
        let whitespace_only = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n\
@@ -1,2 +1,2 @@\n-a  b\n+a b\n";
        assert_eq!(normalise_diff(whitespace_only), "");
        assert!(diff_is_whitespace_only(whitespace_only));
        assert!(!diffs_agree(whitespace_only, whitespace_only));
        assert!(diff_signature(whitespace_only).is_none());
        assert!(diff_signature("").is_none());
    }

    #[test]
    fn n2_agreement_picks_the_earlier_attempt() {
        let candidates = [
            cand(2, LandingTier::Unverified),
            cand(1, LandingTier::Unverified),
        ];
        let facts = [
            SelectorFacts {
                diff_signature: diff_signature(DIFF_A),
                ..Default::default()
            },
            SelectorFacts {
                diff_signature: diff_signature(DIFF_B),
                ..Default::default()
            },
        ];
        assert_eq!(
            select_among_ties(&candidates, &facts, &[]),
            Some(Selection {
                index: 1,
                rule: SelectorRule::Agreement
            })
        );
    }

    #[test]
    fn n2_no_tie_no_selection() {
        // Different verified facts: the existing rule already decides.
        let mut better = cand(1, LandingTier::Unverified);
        better.verified_facts = 2;
        let candidates = [better, cand(2, LandingTier::Unverified)];
        let same = SelectorFacts {
            diff_signature: diff_signature(DIFF_A),
            ..Default::default()
        };
        assert_eq!(tied_at_top(&candidates), vec![0]);
        assert_eq!(
            select_among_ties(&candidates, &[same.clone(), same], &[]),
            None
        );
        // A Fail is not a candidate.
        let candidates = [cand(1, LandingTier::Fail), cand(2, LandingTier::Unverified)];
        assert_eq!(select_among_ties(&candidates, &[], &[]), None);
    }

    #[test]
    fn n2_cross_reproducer_prefers_the_tip_that_passes_it() {
        let candidates = [
            cand(1, LandingTier::Unverified),
            cand(2, LandingTier::Unverified),
        ];
        let facts = [
            SelectorFacts {
                diff_signature: diff_signature(DIFF_A),
                reproducer_passes: Some(false),
            },
            SelectorFacts {
                diff_signature: diff_signature(DIFF_OTHER),
                reproducer_passes: Some(true),
            },
        ];
        assert_eq!(
            select_among_ties(&candidates, &facts, &[]),
            Some(Selection {
                index: 1,
                rule: SelectorRule::CrossReproducer
            })
        );
        // Passing against "not run" is no outranking.
        let facts = [
            SelectorFacts {
                reproducer_passes: None,
                ..Default::default()
            },
            SelectorFacts {
                reproducer_passes: Some(true),
                ..Default::default()
            },
        ];
        assert_eq!(select_among_ties(&candidates, &facts, &[]), None);
    }

    #[test]
    fn n2_pairwise_needs_the_same_winner_after_the_swap() {
        let candidates = [
            cand(1, LandingTier::Unverified),
            cand(2, LandingTier::Unverified),
        ];
        // Call 1 (a=0 shown as A) says A; call 2 (0 shown as B) says B: 0 both times.
        let consistent = PairwiseRecord {
            a: 0,
            b: 1,
            first: Some(Side::A),
            swapped: Some(Side::B),
        };
        assert_eq!(consistent.winner(), Some(0));
        assert_eq!(
            select_among_ties(&candidates, &[], &[consistent]),
            Some(Selection {
                index: 0,
                rule: SelectorRule::PairwiseReview
            })
        );
        // Position bias: "A" both times is candidate 0 then candidate 1.
        let biased = PairwiseRecord {
            a: 0,
            b: 1,
            first: Some(Side::A),
            swapped: Some(Side::A),
        };
        assert_eq!(biased.winner(), None);
        let tie = PairwiseRecord {
            a: 0,
            b: 1,
            first: Some(Side::Tie),
            swapped: Some(Side::B),
        };
        assert_eq!(tie.winner(), None);
        let missing = PairwiseRecord {
            a: 0,
            b: 1,
            first: Some(Side::B),
            swapped: None,
        };
        assert_eq!(missing.winner(), None);
        assert_eq!(select_among_ties(&candidates, &[], &[biased]), None);
    }

    #[test]
    fn n2_the_rules_run_in_order() {
        // Agreement beats a reproducer split and a pairwise verdict.
        let candidates = [
            cand(1, LandingTier::Unverified),
            cand(2, LandingTier::Unverified),
            cand(3, LandingTier::Unverified),
        ];
        let sig = diff_signature(DIFF_A);
        let facts = [
            SelectorFacts {
                diff_signature: sig.clone(),
                reproducer_passes: Some(false),
            },
            SelectorFacts {
                diff_signature: diff_signature(DIFF_OTHER),
                reproducer_passes: Some(true),
            },
            SelectorFacts {
                diff_signature: sig,
                reproducer_passes: Some(false),
            },
        ];
        let pair = PairwiseRecord {
            a: 1,
            b: 2,
            first: Some(Side::A),
            swapped: Some(Side::B),
        };
        assert_eq!(
            select_among_ties(&candidates, &facts, &[pair]),
            Some(Selection {
                index: 0,
                rule: SelectorRule::Agreement
            })
        );
    }

    #[test]
    fn n2_excluding_the_unselected_leaves_the_chosen_one_to_the_landing_rule() {
        let mut landing = [
            cand(1, LandingTier::Unverified),
            cand(2, LandingTier::Unverified),
        ];
        landing[0].score = Some(1.0);
        // The old rule would land index 0 (higher score).
        exclude_unselected(
            &mut landing,
            Selection {
                index: 1,
                rule: SelectorRule::PairwiseReview,
            },
        );
        assert_eq!(landing[0].tier, LandingTier::Fail);
        assert_eq!(landing[1].tier, LandingTier::Unverified);
        assert_eq!(
            crate::landing::acceptance_landing_decision(&landing, false),
            // Unscored, so withheld (user ruling 2026-10-19); the chosen index is
            // still the selected one.
            crate::landing::LandingDecision::Withhold {
                index: 1,
                reason: crate::landing::WithholdReason::NotReviewed
            }
        );
    }

    #[test]
    fn n2_pairwise_replies_parse_strictly_and_logs_round_trip() {
        let reply = parse_pairwise_reply(
            "```json\n{\"winner\": \"B\", \"confidence\": 0.8, \"reason\": \"handles None\"}\n```",
        )
        .unwrap();
        assert_eq!(reply.winner, Side::B);
        assert!((reply.confidence - 0.8).abs() < 1e-9);
        assert_eq!(reply.reason, "handles None");
        assert!(parse_pairwise_reply("I prefer the second.").is_none());
        assert!(parse_pairwise_reply("{\"winner\": \"C\"}").is_none());
        let log = PairwiseLog {
            with: "abc123".into(),
            first: Some(Side::A),
            swapped: Some(Side::B),
            confidence: vec![0.8, 0.7],
            reasons: vec!["r1".into(), "r2".into()],
        };
        assert_eq!(PairwiseLog::from_value(&log.to_value()), Some(log));
    }

    #[test]
    fn n1_best_of_parses_to_one_or_two() {
        assert_eq!(parse_best_of(None), 1);
        assert_eq!(parse_best_of(Some("")), 1);
        assert_eq!(parse_best_of(Some("0")), 1);
        assert_eq!(parse_best_of(Some("2")), 2);
        assert_eq!(parse_best_of(Some(" 2 ")), 2);
        assert_eq!(parse_best_of(Some("5")), BEST_OF_MAX);
        assert_eq!(parse_best_of(Some("many")), 1);
    }

    /// Lane R3: the changed-line count ignores headers, index lines, context
    /// and whitespace-only edits.
    #[test]
    fn r3_diff_changed_lines_counts_the_normalised_change() {
        assert_eq!(diff_changed_lines(DIFF_A), Some(2));
        assert_eq!(diff_changed_lines(DIFF_B), Some(2));
        assert_eq!(diff_changed_lines("diff --git a/x b/x\n"), None);
        assert_eq!(diff_changed_lines(""), None);
    }

    /// Astra review 2026-10-07: indentation is behaviour in Python patches.
    #[test]
    fn s4_python_indentation_does_not_agree() {
        // Both patches make a substantive edit; an indentation-only patch
        // is independently ineligible to corroborate anything.
        let shallow = "diff --git a/x.py b/x.py\n--- a/x.py\n+++ b/x.py\n@@ -1,2 +1,2 @@\n-if x:\n-    y = 1\n+if x:\n+    y = 2\n";
        let deep = "diff --git a/x.py b/x.py\n--- a/x.py\n+++ b/x.py\n@@ -1,2 +1,2 @@\n-if x:\n-    y = 1\n+if x:\n+        y = 2\n";
        assert!(!diffs_agree(shallow, deep));
        assert_ne!(diff_signature(shallow), diff_signature(deep));
    }

    #[test]
    fn s4_whitespace_only_gate_does_not_collapse_substantive_signatures() {
        let one = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+the fix\n";
        let two = one.replace("+the fix", "+the  fix");
        assert!(!diff_is_whitespace_only(one));
        assert!(!diff_is_whitespace_only(&two));
        assert!(!diffs_agree(one, &two));
        assert_ne!(diff_signature(one), diff_signature(&two));

        // A whitespace-only block must remain in a substantive signature.
        let extra = "@@ -3 +3 @@\n-a  b\n+a b\n";
        assert!(!diffs_agree(one, &format!("{one}{extra}")));
        // Nor may non-whitespace edits cancel across hunks or in a reorder.
        assert!(!diff_is_whitespace_only(
            "@@ -1 +1 @@\n-x\n@@ -3 +3 @@\n+x\n"
        ));
        assert!(!diff_is_whitespace_only(
            "@@ -1,2 +1,2 @@\n-a\n-b\n+b\n+a\n"
        ));
    }

    #[test]
    fn s4_agreement_needs_two_distinct_attempts_not_two_log_copies() {
        let candidates = [
            cand(1, LandingTier::Unverified),
            cand(1, LandingTier::Unverified),
        ];
        let sig = diff_signature(DIFF_A);
        let facts = [
            SelectorFacts {
                diff_signature: sig.clone(),
                ..Default::default()
            },
            SelectorFacts {
                diff_signature: sig,
                ..Default::default()
            },
        ];
        assert_eq!(select_among_ties(&candidates, &facts, &[]), None);
    }

    #[test]
    fn s4_majority_vote_and_smallest_diff_helpers() {
        let weights = [(2, 3), (0, 2), (1, 3)];
        assert_eq!(majority_vote_index(&weights), Some(1));
        let diffs = [DIFF_A, DIFF_OTHER];
        assert_eq!(smallest_diff_index(&diffs), Some(0));
        assert!((random_expected_correct(2, 4) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn s4_dedupe_by_signature_keeps_the_first_representative() {
        let facts = [
            SelectorFacts {
                diff_signature: diff_signature(DIFF_A),
                ..Default::default()
            },
            SelectorFacts {
                diff_signature: diff_signature(DIFF_B),
                ..Default::default()
            },
        ];
        assert_eq!(dedupe_indices_by_signature(&[0, 1], &facts), vec![0]);
    }
}
