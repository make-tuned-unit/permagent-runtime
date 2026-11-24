//! Pure focus guard: may an input event be sent right now?
//!
//! The live runner (and any future keystroke primitive) probes the OS for the
//! frontmost app/window and passes the observation here with the task's
//! expectation. Anything short of a full match refuses, and the event is NOT
//! sent. Keeping the decision pure makes the rule (the single most important
//! safety rule on an owner's working machine) deterministic and testable
//! without a screen.

use regex::Regex;

#[derive(Debug, Clone, Default)]
pub struct Expected {
    pub pid: i32,
    pub bundle_id: String,
    /// Regex the focused window's title must match. `None` = not checked.
    pub window_title_regex: Option<String>,
    /// The focused window's document must live under this directory.
    pub document_root: Option<String>,
    /// The focused web view's URL must start with this prefix.
    pub url_prefix: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Observed {
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub window_title: Option<String>,
    pub document_path: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NoFocusedWindow,
    WrongPid {
        expected: i32,
        actual: i32,
    },
    WrongBundle {
        expected: String,
        actual: Option<String>,
    },
    TitleMismatch {
        actual: Option<String>,
    },
    DocumentOutsideRoot {
        actual: Option<String>,
    },
    UrlMismatch {
        actual: Option<String>,
    },
    BadExpectation(String),
}

impl Refusal {
    /// Stable machine-readable name, the head of the named error.
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::NoFocusedWindow => "no_focused_window",
            Refusal::WrongPid { .. } => "wrong_app",
            Refusal::WrongBundle { .. } => "wrong_app_bundle",
            Refusal::TitleMismatch { .. } => "wrong_window",
            Refusal::DocumentOutsideRoot { .. } => "document_outside_root",
            Refusal::UrlMismatch { .. } => "url_mismatch",
            Refusal::BadExpectation(_) => "bad_expectation",
        }
    }

    /// The error text returned to the model: names the refusal and says what
    /// to do. Nothing was sent.
    pub fn named_error(&self) -> String {
        let detail = match self {
            Refusal::WrongPid { actual, .. } => {
                format!("the frontmost app (pid {actual}) is not the app this action targets")
            }
            Refusal::WrongBundle { actual, .. } => format!(
                "the frontmost app ({}) is not the app this action targets",
                actual.as_deref().unwrap_or("unknown bundle")
            ),
            Refusal::TitleMismatch { actual } => format!(
                "the focused window ({}) is not the window this action targets",
                actual
                    .as_deref()
                    .map_or("untitled".to_string(), |t| format!("{t:?}"))
            ),
            Refusal::NoFocusedWindow => "the target app has no focused window".to_string(),
            other => format!("{other:?}"),
        };
        format!(
            "focus_guard_refused ({}): {detail}. Nothing was sent. Ask the user to bring the \
             target window to the front (Desktop Control never switches windows itself), then \
             take a fresh desktop_tree snapshot and retry.",
            self.code()
        )
    }
}

/// Lexical containment check: `path` must sit strictly under `root`, with no
/// `..` segment that could climb out (symlinks are the caller's problem; the
/// runner creates the root itself and refuses to follow links inside it).
fn under_root(path: &str, root: &str) -> bool {
    if path.split('/').any(|seg| seg == "..") {
        return false;
    }
    let root = root.trim_end_matches('/');
    !root.is_empty() && path.starts_with(&format!("{root}/"))
}

/// Build the expectation for an action on `window_title` of the app with
/// `pid`/`bundle_id`. The title is matched literally and in full.
pub fn expectation_for(pid: i32, bundle_id: Option<&str>, window_title: Option<&str>) -> Expected {
    Expected {
        pid,
        bundle_id: bundle_id.unwrap_or_default().to_string(),
        window_title_regex: window_title
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("^{}$", regex::escape(t))),
        document_root: None,
        url_prefix: None,
    }
}

/// `Ok(())` only when every configured check passes. A missing window (no
/// focused window at all) refuses. An unparsable expectation refuses too
/// (fail closed).
pub fn check(expected: &Expected, observed: &Observed) -> Result<(), Refusal> {
    if observed.pid != expected.pid {
        return Err(Refusal::WrongPid {
            expected: expected.pid,
            actual: observed.pid,
        });
    }
    if observed.bundle_id.as_deref() != Some(expected.bundle_id.as_str()) {
        return Err(Refusal::WrongBundle {
            expected: expected.bundle_id.clone(),
            actual: observed.bundle_id.clone(),
        });
    }
    if observed.window_title.is_none() && observed.document_path.is_none() && observed.url.is_none()
    {
        return Err(Refusal::NoFocusedWindow);
    }
    if let Some(re) = &expected.window_title_regex {
        let re = Regex::new(re).map_err(|e| Refusal::BadExpectation(e.to_string()))?;
        match observed.window_title.as_deref() {
            Some(t) if re.is_match(t) => {}
            _ => {
                return Err(Refusal::TitleMismatch {
                    actual: observed.window_title.clone(),
                })
            }
        }
    }
    if let Some(root) = &expected.document_root {
        match observed.document_path.as_deref() {
            Some(p) if under_root(p, root) => {}
            _ => {
                return Err(Refusal::DocumentOutsideRoot {
                    actual: observed.document_path.clone(),
                })
            }
        }
    }
    if let Some(prefix) = &expected.url_prefix {
        match observed.url.as_deref() {
            Some(u) if u.starts_with(prefix.as_str()) => {}
            _ => {
                return Err(Refusal::UrlMismatch {
                    actual: observed.url.clone(),
                })
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected() -> Expected {
        Expected {
            pid: 4242,
            bundle_id: "com.apple.TextEdit".into(),
            window_title_regex: Some(r"^note\.txt".into()),
            document_root: Some("/tmp/cu-run".into()),
            url_prefix: None,
        }
    }
    fn observed() -> Observed {
        Observed {
            pid: 4242,
            bundle_id: Some("com.apple.TextEdit".into()),
            window_title: Some("note.txt — Edited".into()),
            document_path: Some("/tmp/cu-run/te/note.txt".into()),
            url: None,
        }
    }

    #[test]
    fn exact_target_passes() {
        assert_eq!(check(&expected(), &observed()), Ok(()));
    }

    #[test]
    fn the_owners_own_instance_of_the_same_app_is_refused() {
        let mut o = observed();
        o.pid = 99; // same bundle id, different process
        assert!(matches!(
            check(&expected(), &o),
            Err(Refusal::WrongPid { .. })
        ));
    }

    #[test]
    fn another_app_is_refused() {
        let mut o = observed();
        o.bundle_id = Some("com.apple.Terminal".into());
        assert!(matches!(
            check(&expected(), &o),
            Err(Refusal::WrongBundle { .. })
        ));
        o.bundle_id = None;
        assert!(matches!(
            check(&expected(), &o),
            Err(Refusal::WrongBundle { .. })
        ));
    }

    #[test]
    fn a_decoy_window_of_the_right_app_is_refused() {
        let mut o = observed();
        o.window_title = Some("decoy.txt".into());
        assert!(matches!(
            check(&expected(), &o),
            Err(Refusal::TitleMismatch { .. })
        ));
        o.window_title = None;
        o.document_path = Some("/tmp/cu-run/te/note.txt".into());
        assert!(matches!(
            check(&expected(), &o),
            Err(Refusal::TitleMismatch { .. })
        ));
    }

    #[test]
    fn documents_outside_the_root_or_climbing_out_are_refused() {
        for p in [
            "/Users/someone/Documents/note.txt",
            "/tmp/cu-run-evil/note.txt",
            "/tmp/cu-run/../../etc/note.txt",
            "/tmp/cu-run",
        ] {
            let mut o = observed();
            o.document_path = Some(p.into());
            assert!(
                matches!(
                    check(&expected(), &o),
                    Err(Refusal::DocumentOutsideRoot { .. })
                ),
                "{p}"
            );
        }
        let mut o = observed();
        o.document_path = None;
        assert!(matches!(
            check(&expected(), &o),
            Err(Refusal::DocumentOutsideRoot { .. })
        ));
    }

    #[test]
    fn browser_must_be_on_the_local_test_origin() {
        let e = Expected {
            pid: 7,
            bundle_id: "com.apple.Safari".into(),
            window_title_regex: Some("^CU-TEST".into()),
            document_root: None,
            url_prefix: Some("http://127.0.0.1:18931/".into()),
        };
        let mut o = Observed {
            pid: 7,
            bundle_id: Some("com.apple.Safari".into()),
            window_title: Some("CU-TEST form".into()),
            document_path: None,
            url: Some("http://127.0.0.1:18931/form.html".into()),
        };
        assert_eq!(check(&e, &o), Ok(()));
        for bad in [
            "http://127.0.0.1:18932/form.html",
            "http://127.0.0.1:18931.evil.test/",
            "https://mail.example.test/",
        ] {
            o.url = Some(bad.into());
            assert!(
                matches!(check(&e, &o), Err(Refusal::UrlMismatch { .. })),
                "{bad}"
            );
        }
        o.url = None;
        assert!(check(&e, &o).is_err());
    }

    #[test]
    fn no_window_and_bad_expectations_fail_closed() {
        let mut o = observed();
        o.window_title = None;
        o.document_path = None;
        assert_eq!(check(&expected(), &o), Err(Refusal::NoFocusedWindow));
        let mut e = expected();
        e.window_title_regex = Some("(".into());
        assert!(matches!(
            check(&e, &observed()),
            Err(Refusal::BadExpectation(_))
        ));
    }
}
