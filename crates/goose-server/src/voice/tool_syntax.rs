//! Keep tool-call syntax and XML tags out of the speaker.
//!
//! A model with thinking off can occasionally write a tool call into its visible
//! text instead of a real tool-use block, or leak an internal tag. The text
//! normaliser downstream strips markdown, URLs and ids, but not these, so the
//! voice would read `<invoke name=...>` aloud. This filter sits on the stream of
//! text deltas that goes to TTS (the on-screen reply is unchanged) and drops:
//!
//! * tool and reasoning blocks: `<function_calls>`, `<invoke>`, `<thinking>`,
//!   `<tool_use>`, `<...>` and friends, from the opening tag through the
//!   matching close (or the end of the reply when there is none);
//! * any other tag-looking token (`<foo>`, `</foo>`), tag only, text kept;
//! * a JSON object with a `"name"` key and an `"input"`, `"arguments"` or
//!   `"parameters"` key.
//!
//! It is a small state machine over a stream, so a tag or object split across
//! deltas is still caught. Drops are counted and logged by the caller without the
//! dropped text.

/// Opening tags whose whole block is dropped. Matched on the tag name with any
/// `prefix:` namespace removed, case-insensitively.
const BLOCK_TAGS: [&str; 10] = [
    "function_calls",
    "function_call",
    "invoke",
    "thinking",
    "antml",
    "tool_use",
    "tool_call",
    "tool_calls",
    "tool_result",
    "function_results",
];

/// A tag candidate longer than this is plain text, not a tag.
const MAX_TAG_CHARS: usize = 300;
/// A JSON candidate longer than this is plain text.
const MAX_JSON_CHARS: usize = 8_000;

#[derive(Debug, Default)]
pub struct ToolSyntaxFilter {
    pending: String,
    mode: Mode,
    /// Name of the block being skipped, and the nesting depth of its tag.
    block: Option<(String, usize)>,
    dropped: u32,
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
enum Mode {
    #[default]
    Text,
    Tag,
    Json,
}

fn tag_name(tag: &str) -> (bool, String) {
    let inner = tag.trim_start_matches('<').trim_end_matches('>').trim();
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, inner),
    };
    let raw: String = inner
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-'))
        .collect();
    let lower = raw.to_ascii_lowercase();
    (closing, lower)
}

fn is_block_name(name: &str) -> bool {
    let base = name.split(':').next().unwrap_or(name);
    BLOCK_TAGS.contains(&base) || BLOCK_TAGS.contains(&name)
}

/// Is `candidate` (starting at `<`) the start of a tag: `<` then a letter, `/` or `!`?
fn starts_like_tag(rest: &str) -> bool {
    matches!(
        rest.chars().nth(1),
        Some(c) if c.is_ascii_alphabetic() || c == '/' || c == '!'
    )
}

fn looks_like_tool_json(object: &str) -> bool {
    let has = |key: &str| object.contains(&format!("\"{key}\""));
    has("name") && (has("input") || has("arguments") || has("parameters"))
}

/// End index (exclusive) of a balanced `{...}` starting at 0, string-aware.
fn balanced_object_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

impl ToolSyntaxFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many spans were dropped so far (for the caller's warning).
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Feed one text delta; get back what is safe to speak.
    pub fn push(&mut self, delta: &str) -> String {
        let mut out = String::new();
        for c in delta.chars() {
            self.step(c, &mut out);
        }
        out
    }

    /// The reply ended: resolve whatever is still buffered.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        let pending = std::mem::take(&mut self.pending);
        match self.mode {
            Mode::Text => {}
            Mode::Tag => {
                // An unterminated tag-looking tail is never spoken.
                if !pending.is_empty() {
                    self.dropped += 1;
                }
            }
            Mode::Json => {
                if looks_like_tool_json(&pending) {
                    self.dropped += 1;
                } else {
                    out.push_str(&pending);
                }
            }
        }
        if self.block.take().is_some() {
            self.dropped += 1;
        }
        self.mode = Mode::Text;
        out
    }

    fn step(&mut self, c: char, out: &mut String) {
        if self.block.is_some() {
            self.step_in_block(c);
            return;
        }
        match self.mode {
            Mode::Text => match c {
                '<' | '{' => {
                    self.pending.push(c);
                    self.mode = if c == '<' { Mode::Tag } else { Mode::Json };
                }
                _ => out.push(c),
            },
            Mode::Tag => {
                self.pending.push(c);
                if self.pending.chars().count() == 2 && !starts_like_tag(&self.pending) {
                    // `a < b`: not a tag.
                    out.push_str(&std::mem::take(&mut self.pending));
                    self.mode = Mode::Text;
                } else if c == '>' {
                    let tag = std::mem::take(&mut self.pending);
                    self.mode = Mode::Text;
                    let (closing, name) = tag_name(&tag);
                    if !closing && is_block_name(&name) && !tag.ends_with("/>") {
                        self.block = Some((name, 1));
                    }
                    self.dropped += 1;
                } else if self.pending.len() > MAX_TAG_CHARS {
                    out.push_str(&std::mem::take(&mut self.pending));
                    self.mode = Mode::Text;
                }
            }
            Mode::Json => {
                self.pending.push(c);
                if let Some(end) = balanced_object_end(&self.pending) {
                    let object = std::mem::take(&mut self.pending);
                    self.mode = Mode::Text;
                    if looks_like_tool_json(&object[..end]) {
                        self.dropped += 1;
                    } else {
                        out.push_str(&object);
                    }
                } else if self.pending.len() > MAX_JSON_CHARS {
                    out.push_str(&std::mem::take(&mut self.pending));
                    self.mode = Mode::Text;
                }
            }
        }
    }

    /// Inside a dropped block: track tags only, to find the matching close.
    fn step_in_block(&mut self, c: char) {
        if self.mode != Mode::Tag {
            if c == '<' {
                self.pending.clear();
                self.pending.push('<');
                self.mode = Mode::Tag;
            }
            return;
        }
        self.pending.push(c);
        if c == '>' {
            let tag = std::mem::take(&mut self.pending);
            self.mode = Mode::Text;
            let (closing, name) = tag_name(&tag);
            if let Some((block_name, depth)) = self.block.as_mut() {
                let same = name == *block_name;
                if same && closing {
                    *depth -= 1;
                    if *depth == 0 {
                        self.block = None;
                    }
                } else if same && !tag.ends_with("/>") {
                    *depth += 1;
                }
            }
        } else if self.pending.len() > MAX_TAG_CHARS {
            self.pending.clear();
            self.mode = Mode::Text;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(parts: &[&str]) -> (String, u32) {
        let mut filter = ToolSyntaxFilter::new();
        let mut out = String::new();
        for part in parts {
            out.push_str(&filter.push(part));
        }
        out.push_str(&filter.finish());
        (out, filter.dropped())
    }

    #[test]
    fn plain_speech_passes_untouched() {
        let (out, dropped) = run(&["It's 3 < 5, and {a set} of things."]);
        assert_eq!(out, "It's 3 < 5, and {a set} of things.");
        assert_eq!(dropped, 0);
    }

    #[test]
    fn a_function_call_block_is_dropped_whole() {
        let (out, dropped) = run(&[
            "Let me check. <function_calls><invoke name=\"x\"><parameter name=\"q\">a</parameter></invoke></function_calls> Done.",
        ]);
        assert_eq!(
            out.split_whitespace().collect::<Vec<_>>().join(" "),
            "Let me check. Done."
        );
        assert!(dropped >= 1);
        assert!(!out.contains("invoke") && !out.contains('<'));
    }

    #[test]
    fn a_block_split_across_deltas_is_still_dropped() {
        let (out, _) = run(&[
            "Okay. <func",
            "tion_calls><inv",
            "oke name=\"a\">",
            "</invoke></function_",
            "calls>Next.",
        ]);
        assert_eq!(out, "Okay. Next.");
    }

    #[test]
    fn thinking_and_namespaced_tags_are_dropped_with_their_content() {
        let (out, _) = run(&["Hi. <thinking>private plan</thinking>There."]);
        assert_eq!(out, "Hi. There.");
        let (out, _) = run(&["Hi. <invoke name=\"x\">secret</invoke> Bye."]);
        assert!(!out.contains("secret") && !out.contains("antml"), "{out}");
    }

    #[test]
    fn an_unclosed_block_drops_the_rest_of_the_reply() {
        let (out, dropped) = run(&["Sure. <invoke name=\"x\"> never closed"]);
        assert_eq!(out, "Sure. ");
        assert!(dropped >= 1);
    }

    #[test]
    fn other_tags_lose_the_tag_but_keep_the_words() {
        let (out, dropped) = run(&["a <b>bold</b> word"]);
        assert_eq!(out, "a bold word");
        assert_eq!(dropped, 2);
    }

    #[test]
    fn a_tool_call_json_object_is_dropped_and_other_json_is_kept() {
        let (out, dropped) =
            run(&["Checking. {\"name\": \"web_search\", \"input\": {\"q\": \"x {y}\"}} Okay."]);
        assert_eq!(
            out.split_whitespace().collect::<Vec<_>>().join(" "),
            "Checking. Okay."
        );
        assert_eq!(dropped, 1);
        let (kept, dropped) = run(&["It has {\"name\": \"Ada\", \"age\": 3} in it."]);
        assert_eq!(kept, "It has {\"name\": \"Ada\", \"age\": 3} in it.");
        assert_eq!(dropped, 0);
        let (args, _) = run(&["{\"name\":\"t\",\"arguments\":{}}"]);
        assert_eq!(args, "");
    }

    #[test]
    fn a_tool_json_object_split_across_deltas_is_dropped() {
        let (out, _) = run(&["Go. {\"na", "me\":\"t\",\"inp", "ut\":{}} Ok."]);
        assert_eq!(out.trim(), "Go.  Ok.".trim());
        assert!(!out.contains("name"));
    }
}
