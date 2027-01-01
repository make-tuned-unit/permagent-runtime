//! Shared privacy redaction — the single source of truth for scrubbing
//! known-sensitive substrings out of any text before it is exported to the user
//! or (ever) transmitted off this machine.
//!
//! Reused by:
//! - the telemetry sanitizer (`crate::posthog::sanitize_string`), and
//! - the local, user-triggered redacted crash-report export
//!   (`crate::session::crash_capture::export_redacted_bundle`, #327).
//!
//! Two more functions hide credentials alone, as `[hidden]`: [`redact_credentials`] in
//! what the owner reads to approve it, and [`mask_recorded_credentials`], which hides
//! more, in recorded activity and coding sessions.
//!
//! This module is deliberately **not** feature-gated: the crash-report export
//! must redact even in builds without the `telemetry` feature. Redaction is
//! mitigation, not physics — a regex allowlist reduces leakage of known shapes
//! (home paths, key/token prefixes, bearer creds, emails, creds-in-URL, UUIDs)
//! but cannot prove a backtrace is free of user content. `replace_all` runs over
//! the whole string, so multi-line backtraces are covered.

use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::LazyLock;

/// Ordered list of sensitive substring patterns replaced with `[REDACTED]`.
static PROVIDER_SENSITIVE_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        // Home directories (leak the OS username).
        Regex::new(r"/Users/[^/\s]+").unwrap(),
        Regex::new(r"/home/[^/\s]+").unwrap(),
        Regex::new(r"(?i)C:\\Users\\[^\\\s]+").unwrap(),
        // API keys / tokens.
        Regex::new(r"sk-[a-zA-Z0-9]{20,}").unwrap(),
        Regex::new(r"pk-[a-zA-Z0-9]{20,}").unwrap(),
        Regex::new(r"(?i)key[_-]?[a-zA-Z0-9]{16,}").unwrap(),
        Regex::new(r"(?i)token[_-]?[a-zA-Z0-9]{16,}").unwrap(),
        Regex::new(r"(?i)bearer\s+[a-zA-Z0-9._-]+").unwrap(),
        Regex::new(r#"(?i)(?:api[_-]?key|token|password)\s*[:=]\s*["']?[^\s"',;}\\]+"#).unwrap(),
        // Emails.
        Regex::new(r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}").unwrap(),
        // Credentials embedded in a URL (`https://user:pass@host`).
        Regex::new(r"https?://[^:]+:[^@]+@").unwrap(),
    ]
});

static LOCAL_EXPORT_EXTRA_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
            .unwrap(),
    ]
});

fn apply_patterns(s: &str, patterns: &[Regex]) -> String {
    let mut result = s.to_string();
    for pattern in patterns {
        result = pattern.replace_all(&result, "[REDACTED]").to_string();
    }
    result
}

/// Replace only credentials, leaving paths and addresses readable: for text the
/// owner must be able to check before approving it.
pub fn redact_credentials(s: &str) -> String {
    static CREDENTIALS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        vec![
            Regex::new(r"(?:sk|pk)-[a-zA-Z0-9_-]{20,}").unwrap(),
            Regex::new(r"(?i)bearer\s+[a-zA-Z0-9._~+/=-]+").unwrap(),
            Regex::new(r#"(?i)(?:api[_-]?key|token|password|secret)\s*[:=]\s*["']?[^\s"',;}\\]+"#)
                .unwrap(),
            Regex::new(r"https?://[^/\s:]+:[^/\s@]+@").unwrap(),
        ]
    });
    CREDENTIALS.iter().fold(s.to_string(), |text, pattern| {
        pattern.replace_all(&text, "[hidden]").to_string()
    })
}

/// What [`mask_recorded_credentials`] leaves in place of a credential. Code that reads
/// recorded text looks for it to know that there was one.
pub const CREDENTIAL_MASK: &str = "[hidden]";

/// Tokens of GitHub, Slack and Google, known by their shape. Without a condition for
/// what stands around them, which each pattern adds itself; `steward::secret_scan`
/// uses this and [`AWS_KEY_ID`] too.
pub(crate) const TOKEN_SHAPES: &str = r"(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z\-_]{30,})";

/// The id of an AWS access key. It has a fixed length, so it must end there.
pub(crate) const AWS_KEY_ID: &str = r"(?:AKIA|ASIA)[0-9A-Z]{16}\b";

/// A name that announces a credential, and its sign: `PASSWORD=`, `api_key: `.
const ANNOUNCED: &str = r"(?i:(?:api[_-]?key|token|password|secret)\s*[:=]\s*)";

/// Masks the credentials in text that is recorded or summarized: activity
/// (`crate::events::activity::emit_activity`) and coding sessions.
///
/// It is not [`redact_credentials`], because this text is stored and reaches a model, so
/// it must rather lose too much, while `crate::security::owner_gate` offers the owner no
/// action of which anything is hidden, a harmless word included. A new caller takes this
/// one, unless a person has to read the text to approve it.
pub fn mask_recorded_credentials(s: &str) -> String {
    // What a pattern's groups hold stays: the first before the mask, the second
    // after it.
    static CREDENTIALS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        vec![
            // An address keeps its scheme and host for those who read it. It comes
            // first: in `https://x-access-token:…@host` the pattern for `token:`
            // would take the host too.
            Regex::new(r"(https?://)[^/\s:]+:[^/\s@]+(@)").unwrap(),
            // Before the shapes, which would leave the end of `Bearer ghp_….more`. With
            // the name in `Bearer token: …`, which it would otherwise take for the value.
            Regex::new(&format!(
                r#"(?i)bearer\s+(?:{ANNOUNCED}["']?)?[a-zA-Z0-9._~+/=-]+"#
            ))
            .unwrap(),
            // A key begins a word, or `flask-react-postgres-starter` would hold one. It
            // can also stand directly after a `_`, or after a letter that is not its
            // own: that of `curl -u`, of an escaped character in an address (`%3D`), or
            // of an escaped character in serialized JSON (a line break, `\u003d`).
            Regex::new(&format!(
                r"(\b|_|-[A-Za-z]|%[0-9A-Fa-f]{{2}}|\\[nrt]|\\u[0-9A-Fa-f]{{4}})(?:(?:sk|pk)-[a-zA-Z0-9_-]{{20,}}|{TOKEN_SHAPES}|{AWS_KEY_ID})"
            ))
            .unwrap(),
            // What `mask_quoted_values` left: a value without quotes, or a quote that
            // it could not pair. A quoted value goes to its closing quote. A quote
            // with a delimiter after it opens none: it ends the text, as in
            // `"Password:","next"`.
            Regex::new(&format!(
                r#"{ANNOUNCED}(?:"[^\s"',;}}\\](?:[^"\\\n]|\\.)*"|'[^\s"',;}}\\][^'\n]*'|["']?[^\s"',;}}\\]+)"#
            ))
            .unwrap(),
            // The value of an option can also stand after a space. One that begins
            // with `-` is the next option.
            Regex::new(
                r#"(?i)(--)(?:(?:access[_-]?|auth[_-]?)?token|api[_-]?key|(?:client[_-]?)?secret|password|(?:oauth2-)?bearer)[ \t]+(?:"[^"\n]+"|'[^'\n]+'|[^\s"'\\;&|-][^\s"'\\;&|]*)"#,
            )
            .unwrap(),
        ]
    });
    let shown = format!("${{1}}{CREDENTIAL_MASK}${{2}}");
    CREDENTIALS
        .iter()
        .fold(mask_quoted_values(s), |text, pattern| {
            pattern.replace_all(&text, shown.as_str()).to_string()
        })
}

/// Longest line, in bytes, in which [`mask_quoted_values`] looks for quotes.
const MAX_PAIRED_LINE: usize = 4 * 1024;

/// Masks an announced value in quotes, whatever it begins with: `PASSWORD=' a b'`.
///
/// The quote after the name must open the value. In `"Password:" then "next"` it ends
/// a text instead. To tell the two apart, a quoted text is matched as a whole, so that
/// a name in it cannot reach beyond its end. What stands in it is then looked at on
/// its own, for `sh -c "PASSWORD=' a b' make"`.
///
/// Quotes are paired within a line. An apostrophe in a word (`don't`) and the `\"` in a
/// quoted text are none. After any other quote without a partner the pairs are wrong,
/// and the value can stay.
///
/// A line longer than [`MAX_PAIRED_LINE`] skips this step and gets only the patterns of
/// [`mask_recorded_credentials`]. The work grows with the square of a line's length, and
/// recorded text has no limit.
fn mask_quoted_values(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            if line.len() > MAX_PAIRED_LINE {
                Cow::Borrowed(line)
            } else {
                mask_quoted_values_in_line(line)
            }
        })
        .collect()
}

fn mask_quoted_values_in_line(line: &str) -> Cow<'_, str> {
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"{ANNOUNCED}(?:"(?:[^"\\\n]|\\.)+"|'[^'\n]+')|"((?:[^"\\\n]|\\.)*)"|\B'([^'\n]*)'"#
        ))
        .unwrap()
    });
    QUOTED.replace_all(line, |found: &Captures<'_>| {
        match found.get(1).or(found.get(2)) {
            // Comes to an end, because what stands inside is shorter.
            Some(inner) => {
                let inner = inner.as_str();
                found[0].replacen(inner, &mask_quoted_values_in_line(inner), 1)
            }
            None => CREDENTIAL_MASK.to_string(),
        }
    })
}

/// Scrub content before it is shared with a configured model provider while
/// retaining opaque project/memory IDs needed for structured actions.
pub fn redact_for_provider(s: &str) -> String {
    apply_patterns(s, &PROVIDER_SENSITIVE_PATTERNS)
}

/// Redact known-sensitive substrings from `s`, replacing each with `[REDACTED]`.
/// Idempotent and multi-line safe. This is the one place the patterns live.
pub fn redact(s: &str) -> String {
    apply_patterns(&redact_for_provider(s), &LOCAL_EXPORT_EXTRA_PATTERNS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_home_paths_keys_and_tokens_in_a_multiline_backtrace() {
        let backtrace = "thread 'main' panicked at src/foo.rs:1:1\n\
             0: at /Users/jesse/dev/permagent/crate.rs\n\
             1: token sk-abcdefghijklmnopqrstuvwxyz012345\n\
             2: contact jesse@example.com";
        let out = redact(backtrace);
        assert!(out.contains("[REDACTED]"), "must redact");
        assert!(!out.contains("/Users/jesse"), "home path must not leak");
        assert!(!out.contains("jesse@example.com"), "email must not leak");
        assert!(
            !out.contains("sk-abcdefghijklmnopqrstuvwxyz012345"),
            "api key must not leak"
        );
        // Non-sensitive structure survives so the report is still useful.
        assert!(out.contains("src/foo.rs:1:1"));
        assert!(out.contains("panicked"));
    }

    #[test]
    fn redacts_linux_home_windows_home_bearer_and_uuid() {
        let s = "/home/alice /C:\\Users\\Bob bearer abc.def-123 \
             550e8400-e29b-41d4-a716-446655440000";
        let out = redact(s);
        assert!(!out.contains("/home/alice"));
        assert!(!out.to_lowercase().contains("users\\bob"));
        assert!(!out.contains("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!out.to_lowercase().contains("bearer abc.def-123"));
    }

    #[test]
    fn leaves_clean_text_untouched() {
        let s = "a normal panic message with no secrets";
        assert_eq!(redact(s), s);
    }

    #[test]
    fn provider_redaction_preserves_routing_ids_but_removes_credentials() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let out = redact_for_provider(&format!(
            "project {id} at /Users/alice/repo token=secret-value-long"
        ));
        assert!(out.contains(id));
        assert!(!out.contains("/Users/alice"));
        assert!(!out.contains("secret-value-long"));
    }

    /// What `redact_credentials` hides: a text, the credential in it, and what is shown.
    const HIDDEN_FROM_THE_OWNER: &[(&str, &str, &str)] = &[
        (
            "curl -usk-abcdefghijklmnopqrstuvwx: https://example.invalid",
            "sk-abcdefghijklmnopqrstuvwx",
            "curl -u[hidden]: https://example.invalid",
        ),
        (
            "open https://example.invalid/?k%3Dsk-abcdefghijklmnopqrstuvwx",
            "sk-abcdefghijklmnopqrstuvwx",
            "open https://example.invalid/?k%3D[hidden]",
        ),
        (
            "export MY_pk-abcdefghijklmnopqrstuvwx",
            "pk-abcdefghijklmnopqrstuvwx",
            "export MY_[hidden]",
        ),
        (
            r#"{"text":"keys\nsk-abcdefghijklmnopqrstuvwx"}"#,
            "sk-abcdefghijklmnopqrstuvwx",
            r#"{"text":"keys\n[hidden]"}"#,
        ),
        (
            "curl -H 'Authorization: Bearer abc.def-123' x",
            "abc.def-123",
            "curl -H 'Authorization: [hidden]' x",
        ),
        (
            "tool --bearer abc.def-123 -v",
            "abc.def-123",
            "tool --[hidden] -v",
        ),
        (
            "curl --oauth2-bearer abc.def-123 --version",
            "abc.def-123",
            "curl --oauth2-[hidden] --version",
        ),
        (
            "mysql -psk-abcdefghijklmnopqrstuvwx shop",
            "sk-abcdefghijklmnopqrstuvwx",
            "mysql -p[hidden] shop",
        ),
        (
            r#"{"query":"key\u003dsk-abcdefghijklmnopqrstuvwx"}"#,
            "sk-abcdefghijklmnopqrstuvwx",
            r#"{"query":"key\u003d[hidden]"}"#,
        ),
        (
            "PASSWORD='hunter2 hunter3' make",
            "hunter2",
            "[hidden] hunter3' make",
        ),
        (
            "tool --api-key=hunter2; ls",
            "hunter2",
            "tool --[hidden]; ls",
        ),
        (
            "git clone https://me:hunter2@example.com/app.git",
            "hunter2",
            "git clone [hidden]example.com/app.git",
        ),
        (
            "https://x-access-token:hunter2@example.com/app",
            "hunter2",
            "https://x-access-[hidden]",
        ),
    ];

    #[test]
    fn what_the_owner_approves_stays_readable_but_for_credentials() {
        for (text, _, shown) in HIDDEN_FROM_THE_OWNER {
            assert_eq!(redact_credentials(text), *shown);
        }
        // None of these holds a credential. Hidden, they could not be approved alone.
        for text in [
            "psql --password inventory",
            "vercel deploy --token $VERCEL_TOKEN",
            "docker build --secret id=npmrc,src=.npmrc .",
            r#"git commit -m "Add the --token option""#,
            "grep -e'Password:' -e'Token:' file",
            r#"{"text":"--password ","kind":"help"}"#,
            "const token = ' '",
        ] {
            assert_eq!(redact_credentials(text), text);
        }
    }

    #[test]
    fn recorded_text_loses_every_credential_that_the_owner_does_not_see() {
        for (text, credential, _) in HIDDEN_FROM_THE_OWNER {
            assert!(text.contains(*credential), "{text}");
            let recorded = mask_recorded_credentials(text);
            assert!(recorded.contains(CREDENTIAL_MASK), "{recorded}");
            assert!(!recorded.contains(*credential), "{recorded}");
        }
    }

    #[test]
    fn a_very_long_line_keeps_the_plain_patterns_and_changes_no_other_line() {
        let filler = r#"\"'a'"#.repeat(10_000);
        let text = |value: &str, quoted: &str| {
            format!("{quoted} make\n{filler} {value} {filler}\n{quoted} make\n")
        };
        for (value, shown) in [
            ("TOKEN=hunter2", CREDENTIAL_MASK),
            (r#"PASSWORD="two \" words""#, CREDENTIAL_MASK),
            // Only the pairing of quotes finds this one, and it is skipped here.
            ("PASSWORD=' two words'", "PASSWORD=' two words'"),
        ] {
            assert_eq!(
                mask_recorded_credentials(&text(value, "PASSWORD=' two words'")),
                text(shown, CREDENTIAL_MASK)
            );
        }
    }

    fn assert_masks(hits: &[(&str, &str)], ordinary: &[&str]) {
        for (text, shown) in hits {
            assert_eq!(mask_recorded_credentials(text), *shown);
        }
        for text in ordinary {
            assert_eq!(mask_recorded_credentials(text), *text);
        }
    }

    #[test]
    fn a_masked_address_can_still_be_read() {
        assert_masks(
            &[
                (
                    "git clone https://me:hunter2@example.com/app.git",
                    "git clone https://[hidden]@example.com/app.git",
                ),
                (
                    "https://x-access-token:ghp_abc123@example.com/app",
                    "https://[hidden]@example.com/app",
                ),
            ],
            &["curl http://localhost:3000/@me https://example.com/a:b"],
        );
    }

    #[test]
    fn a_key_starts_a_word_and_a_bearer_token_goes_whole() {
        assert_masks(
            &[
                (
                    "KEY=sk-abcdefghijklmnopqrstuvwx pk-abcdefghijklmnopqrstuvwx",
                    "KEY=[hidden] [hidden]",
                ),
                (
                    "Authorization: Bearer ghp_abcdefghijklmnopqrstuvwx.more",
                    "Authorization: [hidden]",
                ),
                ("Bearer token: abc.def-123 works", "[hidden] works"),
                (
                    "curl --oauth2-bearer 'abc def' --version",
                    "curl --[hidden] --version",
                ),
                // Serialized JSON: the line breaks are a backslash and an `n`.
                (
                    r#"{"text":"keys\nsk-abcdefghijklmnopqrstuvwx\nBearer abc123"}"#,
                    r#"{"text":"keys\n[hidden]\n[hidden]"}"#,
                ),
            ],
            &["cd flask-react-postgres-starter"],
        );
    }

    #[test]
    fn a_quoted_value_is_masked_to_its_closing_quote() {
        assert_masks(
            &[
                ("PASSWORD='two words' make", "[hidden] make"),
                (r#"api_key: "two words", port: 1"#, "[hidden], port: 1"),
                // Without a closing quote, only the first word surely belongs to it.
                ("PASSWORD='two words", "[hidden] words"),
            ],
            &[
                "PASSWORD='' make",
                r#"{"label":"Password:","hint":"two words"}"#,
            ],
        );
    }

    #[test]
    fn a_quoted_value_can_begin_with_a_space_or_a_delimiter() {
        assert_masks(
            &[
                ("PASSWORD=' two words' make", "[hidden] make"),
                (
                    r#"export A="b" PASSWORD=" two words " TOKEN=';x'"#,
                    r#"export A="b" [hidden] [hidden]"#,
                ),
                ("don't print PASSWORD=' two words'", "don't print [hidden]"),
                (r#"PASSWORD=" two \" words" make"#, "[hidden] make"),
                (
                    r#"sh -c "PASSWORD=' two words' make""#,
                    r#"sh -c "[hidden] make""#,
                ),
                (
                    r#"{"label":"Password:","run":"TOKEN=' two words' make"}"#,
                    r#"{"label":"Password:","run":"[hidden] make"}"#,
                ),
            ],
            // Here the quote after the name ends a text.
            &[
                r#"["Password:" , "next"]"#,
                r#"say "Password:" then "next""#,
                r#"sh -c 'read -p "Password: " x; echo "$x"'"#,
                r#"url + "?token=" + id + "&page=" + page"#,
                r#"{"hint":"a 5\" token=","next":"x"}"#,
            ],
        );
    }

    #[test]
    fn an_option_that_takes_a_credential_loses_its_value() {
        for option in [
            "password",
            "token",
            "api-key",
            "apikey",
            "secret",
            "access-token",
            "auth-token",
            "client-secret",
        ] {
            let tool = format!("tool --{option}");
            for value in ["hunter2", "'two words'", r#"" two words""#] {
                assert_masks(
                    &[
                        (&format!("{tool} {value} -v"), "tool --[hidden] -v"),
                        (&format!("{tool} {value}; ls"), "tool --[hidden]; ls"),
                    ],
                    &[],
                );
            }
            assert_masks(
                &[],
                &[
                    &tool,
                    &format!("{tool} --verbose"),
                    &format!("{tool} -v"),
                    &format!("{tool}; ls"),
                    &format!("{tool}-file path"),
                ],
            );
        }
        assert_masks(
            &[("tool --password=hunter2 -v", "tool --[hidden] -v")],
            &[
                "docker login --username me --password-stdin",
                "git log --author=token --oneline",
                "tool --max-tokens 4096",
            ],
        );
    }

    #[test]
    fn a_token_is_known_by_its_shape() {
        for token in [
            "ghp_0123456789abcdefABCD",
            "gho_0123456789abcdefABCD",
            "ghu_0123456789abcdefABCD",
            "ghs_0123456789abcdefABCD",
            "ghr_0123456789abcdefABCD",
            "github_pat_0123456789_abcdefABCD",
            "xoxb-made-up-token",
            "xoxp-made-up-token",
            "AIzaMade-up_0123456789abcdefABCDEF",
            "AKIAIOSFODNN7EXAMPLE",
            "ASIAIOSFODNN7EXAMPLE",
        ] {
            assert_masks(
                &[
                    (&format!("echo {token} | tool"), "echo [hidden] | tool"),
                    // Serialized JSON with a line break.
                    (
                        &format!(r#"{{"text":"key\n{token}"}}"#),
                        r#"{"text":"key\n[hidden]"}"#,
                    ),
                ],
                &[],
            );
        }
        assert_masks(
            &[],
            &[
                "git checkout ghp_fix",
                "cat github_pat_notes.md",
                "echo xoxo-hug",
                "open AIza.txt",
                "echo AKIA_ROLE",
                "sha AKIAIOSFODNN7EXAMPLE0123456789",
            ],
        );
    }
}
