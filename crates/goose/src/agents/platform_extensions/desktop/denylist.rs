//! App and window deny-list for Desktop Control (audit gap G3).
//!
//! Some apps must never be read or acted on by the agent, whatever the task
//! says: password managers, mail and messaging clients, banking apps, and the
//! System Settings Passwords pane. A denied target is REFUSED with a named
//! error (`desktop_target_denied`) — never silently skipped — so the model can
//! tell the owner why instead of guessing.
//!
//! The defaults are deliberately broad. The owner extends them with
//! `DESKTOP_DENY_APPS` and exempts entries with `DESKTOP_DENY_EXEMPT` (both
//! lists of glob patterns, `*` = any run of characters, case-insensitive,
//! matched against the bundle id OR the app name). Neither key is writable
//! through `configure_app` (it refuses unknown keys), so the agent cannot
//! loosen its own leash.

/// Config key: extra patterns to deny, in addition to the defaults.
pub const DENY_APPS_KEY: &str = "DESKTOP_DENY_APPS";
/// Config key: patterns the owner exempts from the deny-list (apps and windows).
pub const DENY_EXEMPT_KEY: &str = "DESKTOP_DENY_EXEMPT";

/// `(glob, why)`, matched against bundle id or localized app name.
pub const DEFAULT_APP_RULES: &[(&str, &str)] = &[
    // Password managers and credential stores.
    ("com.1password.*", "password manager"),
    ("com.agilebits.*", "password manager"),
    ("1Password*", "password manager"),
    ("com.bitwarden.*", "password manager"),
    ("Bitwarden", "password manager"),
    ("com.apple.keychainaccess", "Keychain Access"),
    ("Keychain Access", "Keychain Access"),
    ("com.apple.passwords", "Passwords app"),
    ("Passwords", "Passwords app"),
    ("org.keepassxc.*", "password manager"),
    ("com.lastpass.*", "password manager"),
    ("com.dashlane.*", "password manager"),
    ("io.enpass.*", "password manager"),
    ("me.proton.pass*", "password manager"),
    // Mail and messaging.
    ("com.apple.mail", "Mail"),
    ("Mail", "Mail"),
    ("com.apple.mobilesms", "Messages"),
    ("Messages", "Messages"),
    ("com.microsoft.outlook", "mail client"),
    ("org.mozilla.thunderbird", "mail client"),
    // Banking and money (bundle-id patterns).
    ("*bank*", "banking app"),
    ("com.chase.*", "banking app"),
    ("com.wellsfargo.*", "banking app"),
    ("com.citi.*", "banking app"),
    ("com.capitalone.*", "banking app"),
    ("com.usbank.*", "banking app"),
    ("com.americanexpress.*", "banking app"),
    ("com.ally.*", "banking app"),
    ("com.schwab.*", "brokerage app"),
    ("com.fidelity.*", "brokerage app"),
    ("com.vanguard.*", "brokerage app"),
    ("com.paypal.*", "payments app"),
    ("com.hsbc.*", "banking app"),
    ("com.barclays.*", "banking app"),
    ("com.monzo.*", "banking app"),
    ("com.revolut.*", "banking app"),
    ("com.coinbase.*", "crypto app"),
];

/// `(bundle glob, window-title glob, why)`: a window of an otherwise allowed
/// app that is denied. Checked against the LIVE window title at action time.
pub const DEFAULT_WINDOW_RULES: &[(&str, &str, &str)] = &[
    (
        "com.apple.systempreferences",
        "*password*",
        "System Settings Passwords pane",
    ),
    (
        "com.apple.systemsettings",
        "*password*",
        "System Settings Passwords pane",
    ),
];

/// Case-insensitive glob where `*` matches any run of characters. No other
/// metacharacters: `.` and `?` are literal.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// The effective policy: defaults + owner additions - owner exemptions.
#[derive(Debug, Clone, Default)]
pub struct DenyPolicy {
    extra: Vec<String>,
    exempt: Vec<String>,
}

impl DenyPolicy {
    pub fn new(extra: Vec<String>, exempt: Vec<String>) -> Self {
        Self { extra, exempt }
    }

    /// Read the owner's lists from config/env, re-read on every call so a
    /// change takes effect without a restart.
    pub fn from_config() -> Self {
        let cfg = crate::config::Config::global();
        Self {
            extra: cfg
                .get_param::<Vec<String>>(DENY_APPS_KEY)
                .unwrap_or_default(),
            exempt: cfg
                .get_param::<Vec<String>>(DENY_EXEMPT_KEY)
                .unwrap_or_default(),
        }
    }

    fn matches_any(patterns: &[String], name: &str, bundle: Option<&str>) -> bool {
        patterns
            .iter()
            .any(|p| glob_match(p, name) || bundle.is_some_and(|b| glob_match(p, b)))
    }

    fn exempted(&self, name: &str, bundle: Option<&str>) -> bool {
        Self::matches_any(&self.exempt, name, bundle)
    }

    /// `Some(reason)` when the app must not be read or acted on.
    pub fn check_app(&self, name: &str, bundle: Option<&str>) -> Option<String> {
        if self.exempted(name, bundle) {
            return None;
        }
        let why = DEFAULT_APP_RULES
            .iter()
            .find(|(g, _)| glob_match(g, name) || bundle.is_some_and(|b| glob_match(g, b)))
            .map(|(_, why)| (*why).to_string())
            .or_else(|| {
                Self::matches_any(&self.extra, name, bundle)
                    .then(|| "on the owner's deny-list".to_string())
            })?;
        Some(format!("{name} is on the deny-list ({why})"))
    }

    /// `Some(reason)` when this window of an otherwise allowed app is denied.
    pub fn check_window(
        &self,
        name: &str,
        bundle: Option<&str>,
        window_title: Option<&str>,
    ) -> Option<String> {
        let title = window_title?;
        if self.exempted(name, bundle) {
            return None;
        }
        let bundle = bundle?;
        DEFAULT_WINDOW_RULES
            .iter()
            .find(|(b, t, _)| glob_match(b, bundle) && glob_match(t, title))
            .map(|(_, _, why)| format!("window {title:?} is the {why}"))
    }
}

/// The named error every denied target is refused with.
pub fn denied_error(reason: &str) -> String {
    format!(
        "desktop_target_denied: {reason}. Desktop Control never reads or acts on this target \
         (password managers, Mail, Messages, banking apps and the Passwords settings pane are \
         off limits). Tell the user; do not try another route to it. The owner can adjust the \
         list with {DENY_APPS_KEY} / {DENY_EXEMPT_KEY}."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_basics() {
        assert!(glob_match("com.1password.*", "com.1password.1password"));
        assert!(glob_match("COM.APPLE.MAIL", "com.apple.mail"));
        assert!(glob_match("*bank*", "com.bankofamerica.app"));
        assert!(!glob_match("com.apple.mail", "com.apple.mailtool"));
        assert!(!glob_match("Mail", "Mailbox Cleaner"));
        assert!(glob_match("*", "anything"));
        assert!(!glob_match("a.b", "axb"), "dot is literal");
    }

    #[test]
    fn default_denied_apps_are_refused_by_bundle_or_name() {
        let p = DenyPolicy::default();
        for (name, bundle) in [
            ("1Password", Some("com.1password.1password")),
            ("1Password 7", Some("com.agilebits.onepassword7")),
            ("Bitwarden", Some("com.bitwarden.desktop")),
            ("Keychain Access", Some("com.apple.keychainaccess")),
            ("Mail", Some("com.apple.mail")),
            ("Messages", Some("com.apple.MobileSMS")),
            ("Chase", Some("com.chase.mobile")),
            ("Some Bank", Some("com.example.mybanking")),
            ("Mail", None),
        ] {
            let why = p.check_app(name, bundle);
            assert!(why.is_some(), "{name} must be denied");
        }
    }

    #[test]
    fn ordinary_apps_are_not_denied() {
        let p = DenyPolicy::default();
        for (name, bundle) in [
            ("TextEdit", Some("com.apple.TextEdit")),
            ("Calculator", Some("com.apple.calculator")),
            ("Safari", Some("com.apple.Safari")),
            ("Mailbox Cleaner", Some("com.example.cleaner")),
            ("Notes", Some("com.apple.Notes")),
        ] {
            assert_eq!(p.check_app(name, bundle), None, "{name}");
        }
    }

    #[test]
    fn owner_can_extend_and_exempt() {
        let extend = DenyPolicy::new(vec!["com.example.secretapp".into()], vec![]);
        assert!(extend
            .check_app("Secret", Some("com.example.SecretApp"))
            .is_some());
        let exempt = DenyPolicy::new(vec![], vec!["com.apple.mail".into()]);
        assert_eq!(exempt.check_app("Mail", Some("com.apple.mail")), None);
        // Exemption is per pattern: Messages is still denied.
        assert!(exempt
            .check_app("Messages", Some("com.apple.MobileSMS"))
            .is_some());
    }

    #[test]
    fn system_settings_passwords_pane_is_a_window_rule() {
        let p = DenyPolicy::default();
        let b = Some("com.apple.systempreferences");
        assert!(p
            .check_window("System Settings", b, Some("Passwords"))
            .is_some());
        assert!(p
            .check_window("System Settings", b, Some("Touch ID & Password"))
            .is_some());
        assert_eq!(p.check_window("System Settings", b, Some("Wi-Fi")), None);
        assert_eq!(p.check_window("System Settings", b, None), None);
        // The app itself is not denied, only that pane.
        assert_eq!(p.check_app("System Settings", b), None);
        // A password-titled window of another app is not this rule's business.
        assert_eq!(
            p.check_window(
                "TextEdit",
                Some("com.apple.TextEdit"),
                Some("passwords.txt")
            ),
            None
        );
    }

    #[test]
    fn refusal_is_named_and_explains() {
        let e = denied_error("1Password is on the deny-list (password manager)");
        assert!(e.starts_with("desktop_target_denied:"));
        assert!(e.contains("Tell the user"));
    }

    #[test]
    fn deny_keys_are_not_writable_by_the_agent() {
        use crate::agents::platform_extensions::configure_app::{classify, KeyClass};
        for k in [DENY_APPS_KEY, DENY_EXEMPT_KEY, "DESKTOP_CONTROL_ENABLED"] {
            assert!(matches!(classify(k), KeyClass::Unknown), "{k}");
        }
    }
}
