//! Byte budget for the per-turn volatile suffix (CHATFIX T5).
//!
//! The suffix rides behind the provider's cache breakpoint, so every byte of it
//! is sent at full price on every model call. A measured chat turn carried
//! about 4.5 KB of it, most of it prose that never changed. The prose now lives
//! in the cached prefix; what is left is facts, rendered as one compact line
//! each, and this module keeps that remainder under a configured byte budget.
//!
//! [`fit_volatile`] is a pure function of its inputs: the same parts and budget
//! always give the same string, with no I/O and no config read, so the
//! truncation order can be tested without a prompt build around it.

/// Config key (usize) for the byte budget of the whole volatile suffix.
pub const VOLATILE_CONTEXT_MAX_BYTES_KEY: &str = "volatile_context_max_bytes";

/// Default budget: the measured protected content (model line, live state,
/// worker roster, background status, one briefing) is about 1.3 KB.
pub const DEFAULT_VOLATILE_CONTEXT_MAX_BYTES: usize = 1536;

/// The line appended when anything was cut to fit the budget.
pub const TRUNCATED_MARKER: &str = "(status truncated)";

/// Drop order when the suffix is over budget. A higher rank is cut first; rank
/// 0 is never cut.
pub mod rank {
    /// Never cut: the model line, live state, worker roster, the first briefing
    /// and every briefing that is acknowledged on render.
    pub const PROTECTED: u8 = 0;
    /// Background worker status lines, the last thing cut.
    pub const BACKGROUND: u8 = 1;
    /// Unread briefings beyond the first that stay unread until they resolve,
    /// so they come back next turn.
    pub const BRIEFINGS: u8 = 2;
    /// Recalled and recognised memories.
    pub const MEMORIES: u8 = 3;
    /// The recent-activity digest, the first thing cut.
    pub const RECENT_ACTIVITY: u8 = 4;
}

/// A slice of the volatile suffix: an optional head, a list of one-line items
/// that can be cut from the end, and an optional tail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolatilePart {
    /// Drop order, see [`rank`].
    pub rank: u8,
    pub head: String,
    pub items: Vec<String>,
    /// Items that are never cut from this part, however low its rank.
    pub keep: usize,
    pub tail: String,
}

impl VolatilePart {
    /// Text that is never cut.
    pub fn fixed(text: impl Into<String>) -> Self {
        Self {
            rank: rank::PROTECTED,
            head: text.into(),
            items: Vec::new(),
            keep: 0,
            tail: String::new(),
        }
    }

    /// A list whose items are cut from the end, `keep` of them last of all.
    pub fn list(
        rank: u8,
        head: impl Into<String>,
        items: Vec<String>,
        keep: usize,
        tail: impl Into<String>,
    ) -> Self {
        Self {
            rank,
            head: head.into(),
            items,
            keep,
            tail: tail.into(),
        }
    }

    /// A cuttable part with every item gone is omitted whole, head and tail
    /// with it, so no empty heading is left behind.
    fn is_omitted(&self) -> bool {
        self.rank != rank::PROTECTED && self.items.is_empty() && self.keep == 0
    }

    fn render(&self) -> String {
        let mut lines: Vec<&str> = Vec::new();
        if !self.head.is_empty() {
            lines.push(&self.head);
        }
        lines.extend(self.items.iter().map(String::as_str));
        if !self.tail.is_empty() {
            lines.push(&self.tail);
        }
        lines.join("\n")
    }
}

/// The parts joined one per line, omitted and empty ones skipped.
pub fn render_parts(parts: &[VolatilePart]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_omitted())
        .map(VolatilePart::render)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render `parts` within `max_bytes`.
///
/// Under budget the result is exactly [`render_parts`]. Over budget, items are
/// cut one at a time from the end of the highest-ranked part that still has a
/// cuttable item (the later part first among equals), until the text and the
/// [`TRUNCATED_MARKER`] line that closes it fit. Protected content is never
/// cut, so a suffix whose protected content alone exceeds the budget comes back
/// over it, with the marker.
pub fn fit_volatile(mut parts: Vec<VolatilePart>, max_bytes: usize) -> String {
    let full = render_parts(&parts);
    if full.len() <= max_bytes {
        return full;
    }
    let budget = max_bytes.saturating_sub(TRUNCATED_MARKER.len() + 1);
    let mut cut = false;
    while render_parts(&parts).len() > budget {
        let victim = parts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.rank != rank::PROTECTED && p.items.len() > p.keep)
            .max_by_key(|(i, p)| (p.rank, *i))
            .map(|(i, _)| i);
        match victim {
            Some(i) => {
                parts[i].items.pop();
                cut = true;
            }
            None => break,
        }
    }
    let mut out = render_parts(&parts);
    if cut {
        out.push('\n');
        out.push_str(TRUNCATED_MARKER);
    }
    out
}

/// Tagged blocks inside the `<ambient_context>` extra that may be cut, with the
/// number of header lines each keeps before its items.
const AMBIENT_BLOCKS: [(&str, &str, u8, usize); 3] = [
    (
        "<recent_activity>",
        "</recent_activity>",
        rank::RECENT_ACTIVITY,
        0,
    ),
    (
        "<recognized_memories>",
        "</recognized_memories>",
        rank::MEMORIES,
        1,
    ),
    (
        "<relevant_memories>",
        "</relevant_memories>",
        rank::MEMORIES,
        1,
    ),
];

/// Split the `<ambient_context>` extra into protected text (the activity flag
/// line and `<live_state>`) and the blocks that may be cut: the recent-activity
/// digest first, then the memories. Blank lines are dropped. Text that does not
/// parse as a known block stays protected, so nothing is cut by accident.
pub fn ambient_parts(text: &str) -> Vec<VolatilePart> {
    fn flush_plain(plain: &mut Vec<&str>, parts: &mut Vec<VolatilePart>) {
        if !plain.is_empty() {
            parts.push(VolatilePart::fixed(plain.join("\n")));
            plain.clear();
        }
    }

    let mut parts = Vec::new();
    let mut plain: Vec<&str> = Vec::new();
    let mut open: Option<(usize, usize, VolatilePart)> = None;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        if let Some((block, header_left, mut part)) = open.take() {
            if line == AMBIENT_BLOCKS[block].1 {
                part.tail = line.to_string();
                parts.push(part);
            } else if header_left > 0 {
                part.head.push('\n');
                part.head.push_str(line);
                open = Some((block, header_left - 1, part));
            } else {
                push_item(&mut part.items, line);
                open = Some((block, 0, part));
            }
            continue;
        }
        match AMBIENT_BLOCKS.iter().position(|(tag, ..)| *tag == line) {
            Some(block) => {
                flush_plain(&mut plain, &mut parts);
                let (_, _, block_rank, header_lines) = AMBIENT_BLOCKS[block];
                open = Some((
                    block,
                    header_lines,
                    VolatilePart::list(block_rank, line, Vec::new(), 0, ""),
                ));
            }
            None => plain.push(line),
        }
    }
    // An unterminated block is not trusted to be cuttable.
    if let Some((_, _, part)) = open {
        let mut lines = vec![part.head];
        lines.extend(part.items);
        parts.push(VolatilePart::fixed(lines.join("\n")));
    }
    flush_plain(&mut plain, &mut parts);
    parts
}

/// The longest recalled-memory item, in characters.
pub const MAX_MEMORY_ITEM_CHARS: usize = 160;

/// Add `line` to `items`: a line starting `- ` opens a new item, any other line
/// continues the previous one (joined with a space), so an item is always one
/// whole line and a cut never lands inside it.
fn push_item(items: &mut Vec<String>, line: &str) {
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if !line.starts_with("- ") {
        if let Some(last) = items.last_mut() {
            last.push(' ');
            last.push_str(&line);
            return;
        }
    }
    items.push(line);
}

fn clamp_item(item: &str, max: usize) -> String {
    if item.chars().count() <= max {
        return item.to_string();
    }
    let cut: String = item.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// Split a recall extra (a header line, then one memory per item) so its
/// memories can be cut from the end. Each item is flattened to one line and
/// clamped to [`MAX_MEMORY_ITEM_CHARS`], so the real recall producer's long
/// excerpts cannot blow the budget. The top-ranked memory (the first item) is
/// kept whatever the budget: recall is what the turn's query is answered from,
/// and the budget is there to trim extras, not to blind it. A header with no
/// items stays protected.
pub fn memory_parts(text: &str) -> Vec<VolatilePart> {
    let mut head = String::new();
    let mut items: Vec<String> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        if line.trim_start().starts_with("- ") || !items.is_empty() {
            push_item(&mut items, line.trim_start());
        } else {
            if !head.is_empty() {
                head.push(' ');
            }
            head.push_str(line.trim());
        }
    }
    if items.is_empty() {
        return if head.is_empty() {
            Vec::new()
        } else {
            vec![VolatilePart::fixed(head)]
        };
    }
    let items = items
        .iter()
        .map(|i| clamp_item(i, MAX_MEMORY_ITEM_CHARS))
        .collect();
    vec![VolatilePart::list(rank::MEMORIES, head, items, 1, "")]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(prefix: &str, n: usize) -> Vec<String> {
        (0..n)
            .map(|i| format!("- {prefix} {i:02} {}", "x".repeat(40)))
            .collect()
    }

    fn fixture() -> Vec<VolatilePart> {
        vec![
            VolatilePart::fixed("Model: anthropic/claude-haiku-4-5"),
            VolatilePart::list(rank::BRIEFINGS, "", lines("briefing", 3), 0, ""),
            VolatilePart::list(rank::MEMORIES, "Memories:", lines("memory", 3), 0, ""),
            VolatilePart::list(
                rank::RECENT_ACTIVITY,
                "<recent_activity>",
                lines("event", 6),
                0,
                "</recent_activity>",
            ),
        ]
    }

    #[test]
    fn fit_volatile_cuts_activity_then_memories_then_briefings_20261020() {
        let full = render_parts(&fixture());
        // Under budget: untouched, no marker.
        assert_eq!(fit_volatile(fixture(), full.len()), full);
        assert!(!full.contains(TRUNCATED_MARKER));

        // Just over: only the oldest recent-activity line goes.
        let out = fit_volatile(fixture(), full.len() - 1);
        assert!(out.len() <= full.len() - 1, "{} bytes", out.len());
        assert!(out.ends_with(TRUNCATED_MARKER));
        assert!(!out.contains("event 05"), "oldest activity cut first");
        assert!(out.contains("event 00") && out.contains("memory 02"));
        assert!(out.contains("briefing 02"));

        // Tight: activity is gone whole (no empty tag pair), then memories, then
        // briefings, in that order, and the model line always survives.
        let activity_free = render_parts(&fixture()).len() - fixture()[3].render().len() - 1;
        let out = fit_volatile(fixture(), activity_free);
        assert!(!out.contains("recent_activity") && !out.contains("event 0"));
        assert!(out.contains("memory 00") && out.contains("briefing 00"));
        assert!(out.len() <= activity_free);

        let out = fit_volatile(fixture(), 150);
        assert!(out.starts_with("Model: anthropic/claude-haiku-4-5"));
        assert!(!out.contains("recent_activity"));
        assert!(
            !out.contains("Memories:"),
            "an emptied list leaves no heading"
        );
        assert!(out.ends_with(TRUNCATED_MARKER));
        assert!(out.len() <= 150, "{} bytes", out.len());

        // Sweep every budget: always within it unless protected content alone
        // is over, and the marker is present exactly when something was cut.
        let protected = "Model: anthropic/claude-haiku-4-5".len() + 1 + TRUNCATED_MARKER.len();
        for budget in 0..=full.len() {
            let out = fit_volatile(fixture(), budget);
            assert!(
                out.len() <= budget.max(protected),
                "budget {budget}: {} bytes",
                out.len()
            );
            assert_eq!(out.contains(TRUNCATED_MARKER), budget < full.len());
        }
    }

    #[test]
    fn protected_and_kept_lines_are_never_cut_even_when_over_budget_20261020() {
        let parts = vec![
            VolatilePart::fixed("Model: a/b"),
            VolatilePart::list(rank::BRIEFINGS, "Briefings:", lines("b", 3), 1, ""),
            VolatilePart::list(rank::PROTECTED, "Workers:", lines("w", 2), 0, ""),
        ];
        let out = fit_volatile(parts, 1);
        assert!(out.contains("Model: a/b"));
        assert!(out.contains("b 00"), "the kept first briefing survives");
        assert!(!out.contains("b 01") && !out.contains("b 02"));
        assert!(out.contains("w 00") && out.contains("w 01"));
        assert!(out.ends_with(TRUNCATED_MARKER));
    }

    const AMBIENT: &str = "<ambient_context>\n\
ACTIVITY: current=true terminal=true browser=false\n\n\
<live_state>\nPROJECT: demo\nEVENTS_LAST_5MIN: 3\n</live_state>\n\n\
<recent_activity>\n- 10:03 Ran 'a'\n- 10:02 Ran 'b'\n- 10:01 Ran 'c'\n</recent_activity>\n\n\
<relevant_memories>\nRecalled memories relevant to this query:\n- [full] \"m1\" (score: 0.90)\n- [full] \"m2\" (score: 0.80)\n</relevant_memories>\n\
</ambient_context>";

    #[test]
    fn the_ambient_block_splits_into_protected_text_and_cuttable_blocks_20261020() {
        let parts = ambient_parts(AMBIENT);
        let ranks: Vec<u8> = parts.iter().map(|p| p.rank).collect();
        assert_eq!(
            ranks,
            vec![
                rank::PROTECTED,
                rank::RECENT_ACTIVITY,
                rank::MEMORIES,
                rank::PROTECTED
            ]
        );
        // Uncut it is the same text minus the blank lines.
        let rendered = render_parts(&parts);
        assert!(rendered.starts_with("<ambient_context>\nACTIVITY: current=true"));
        assert!(
            rendered.contains("<live_state>\nPROJECT: demo\nEVENTS_LAST_5MIN: 3\n</live_state>")
        );
        assert!(rendered.ends_with("</relevant_memories>\n</ambient_context>"));
        // The memories block keeps its header line and cuts only its items.
        assert_eq!(parts[2].head.lines().count(), 2);
        assert_eq!(parts[2].items.len(), 2);

        // Cutting takes the activity digest first, then memories; the live
        // state and both envelope tags survive.
        let tight = fit_volatile(parts, rendered.len() - 20);
        assert!(!tight.contains("Ran 'c'"));
        assert!(tight.contains("[full] \"m2\""));
        let tighter = fit_volatile(ambient_parts(AMBIENT), 190);
        assert!(!tighter.contains("recent_activity") && !tighter.contains("relevant_memories"));
        assert!(tighter.contains("PROJECT: demo"));
        assert!(tighter.contains("</ambient_context>"));
    }

    #[test]
    fn an_unterminated_block_and_a_lone_recall_line_are_never_cut_20261020() {
        let parts = ambient_parts("<ambient_context>\n<recent_activity>\n- a\n- b");
        assert!(parts.iter().all(|p| p.rank == rank::PROTECTED));
        assert!(render_parts(&parts).contains("- b"));

        let lone = memory_parts("VOLATILE::memory_recall");
        assert_eq!(render_parts(&lone), "VOLATILE::memory_recall");
        assert_eq!(lone[0].rank, rank::PROTECTED);
        let several = memory_parts("Relevant memories from past context:\n- one\n- two\n");
        assert_eq!(several[0].rank, rank::MEMORIES);
        assert_eq!(several[0].items, vec!["- one", "- two"]);
        // Cut to the bone, the top memory stays and the rest go.
        let out = fit_volatile(several, 1);
        assert!(out.contains("Relevant memories from past context:\n- one"));
        assert!(!out.contains("- two"));
    }

    #[test]
    fn recall_items_are_whole_single_lines_clamped_to_160_chars_20261020() {
        let long = "z".repeat(480);
        let text = format!(
            "Relevant memories from past context:\n- [full] [source: k1] {long}\n- [full] second\n  continued here\n- [full] third"
        );
        let parts = memory_parts(&text);
        let items = &parts[0].items;
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].chars().count(), MAX_MEMORY_ITEM_CHARS);
        assert!(
            items[0].starts_with("- [full] [source: k1] z"),
            "provenance survives"
        );
        assert!(items[0].ends_with('…'));
        // A continuation line joins its item instead of becoming its own.
        assert_eq!(items[1], "- [full] second continued here");

        // Cut to the bone: the kept top item is whole, and no fragment of the
        // cut ones is left behind.
        let out = fit_volatile(parts, 1);
        assert!(out.contains("[source: k1]"));
        assert!(!out.contains("second") && !out.contains("continued") && !out.contains("third"));
    }
}
