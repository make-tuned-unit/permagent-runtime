//! `desktop_open_app`: launch or switch to an app by name or bundle id.
//!
//! Desktop Control lists running apps and acts on them, but until now it could
//! not start one that was not running, so the agent fell back to `shell` and
//! `osascript`. This is the narrow replacement: no shell is exposed to the
//! model, and the only process ever started is `/usr/bin/open`, with arguments
//! this module builds itself.
//!
//! What stops it being a hole:
//! - the argument is validated into either a bundle id or a plain app name;
//!   paths, flags and anything with a separator are refused, so the model can
//!   never point `open` at a file or an arbitrary bundle path;
//! - a name is resolved here, against the installed-apps folders, to the one
//!   `.app` it names, and `open` is handed that resolved path;
//! - the deny list is checked on the name the model gave, on the resolved
//!   display name and on the resolved bundle id (password managers, Keychain
//!   Access, System Settings, Permagent itself), BEFORE anything is started;
//! - an app that cannot be resolved is refused, never guessed.
//!
//! Opening an app changes nothing in the owner's data, so chat does not ask
//! about it; the voice gate asks for an on-screen confirm like every other
//! acting tool (see `events::voice_origin`).

use super::denylist::DenyPolicy;
use std::path::{Path, PathBuf};

/// Longest app name or bundle id accepted.
pub const APP_ARG_MAX: usize = 80;

/// What the model asked to open, after validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppRef {
    /// A reverse-DNS bundle id, e.g. `com.apple.Notes`.
    BundleId(String),
    /// A plain app name, e.g. `Notes`, without a `.app` suffix.
    Name(String),
}

/// Validate the model's argument. Pure.
pub fn parse_app_ref(raw: &str) -> Result<AppRef, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Name the app to open, e.g. \"Notes\".".to_string());
    }
    if trimmed.chars().count() > APP_ARG_MAX {
        return Err(format!(
            "The app name is too long (max {APP_ARG_MAX} characters)."
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("The app name contains control characters.".to_string());
    }
    let stem = {
        let cut = trimmed.len().checked_sub(4);
        match cut.and_then(|n| trimmed.get(..n).zip(trimmed.get(n..))) {
            Some((head, tail)) if tail.eq_ignore_ascii_case(".app") => head.trim_end(),
            _ => trimmed,
        }
    };
    if stem.is_empty() {
        return Err("Name the app to open, e.g. \"Notes\".".to_string());
    }
    if is_bundle_id(stem) {
        return Ok(AppRef::BundleId(stem.to_string()));
    }
    let first = stem.chars().next().unwrap_or(' ');
    let plain = stem.chars().all(|c| {
        c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '&' | '\'' | '+' | '(' | ')')
    });
    if !plain || first == '-' || first == '.' || stem.contains("..") {
        return Err(
            "Give the app's name (e.g. \"Notes\") or its bundle id (e.g. \"com.apple.Notes\"); \
             paths and options are not accepted."
                .to_string(),
        );
    }
    Ok(AppRef::Name(stem.to_string()))
}

/// `com.apple.Notes`: two or more dot-separated segments, no spaces.
fn is_bundle_id(s: &str) -> bool {
    let segs: Vec<&str> = s.split('.').collect();
    segs.len() >= 2
        && segs.iter().all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
}

/// The folders an app is looked up in, most specific to the owner first is NOT
/// wanted: system and shared folders come first so a same-named app in the
/// user's home cannot shadow the real one.
pub fn default_app_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Utilities"),
    ];
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Applications"));
    }
    roots
}

/// The `.app` folder whose name is `name` (case-insensitive), searched in
/// `roots` in order. Pure over the filesystem it is given.
pub fn find_app_by_name(name: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let want = name.to_lowercase();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut hits: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
                    && p.file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.to_lowercase() == want)
            })
            .collect();
        hits.sort();
        if let Some(first) = hits.into_iter().next() {
            return Some(first);
        }
    }
    None
}

/// The `.app` folder whose bundle id is `id` (case-insensitive), searched in
/// `roots` in order.
pub fn find_app_by_bundle(id: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut apps: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
            .collect();
        apps.sort();
        for app in apps.into_iter().take(2_000) {
            if bundle_id_of(&app).is_some_and(|b| b.eq_ignore_ascii_case(id)) {
                return Some(app);
            }
        }
    }
    None
}

/// `CFBundleIdentifier` of an app folder: read from an XML Info.plist
/// directly, from a binary one through `plutil`.
pub fn bundle_id_of(app: &Path) -> Option<String> {
    let plist = app.join("Contents").join("Info.plist");
    let bytes = std::fs::read(&plist).ok()?;
    if bytes.starts_with(b"bplist") {
        return binary_plist_bundle_id(&plist);
    }
    xml_plist_string(&String::from_utf8_lossy(&bytes), "CFBundleIdentifier")
}

fn xml_plist_string(xml: &str, key: &str) -> Option<String> {
    let marker = format!("<key>{key}</key>");
    let (_, after_key) = xml.split_once(&marker)?;
    let (_, after_open) = after_key.split_once("<string>")?;
    let (value, _) = after_open.split_once("</string>")?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(target_os = "macos")]
fn binary_plist_bundle_id(plist: &Path) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-", "--"])
        .arg(plist)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!id.is_empty()).then_some(id)
}

#[cfg(not(target_os = "macos"))]
fn binary_plist_bundle_id(_plist: &Path) -> Option<String> {
    None
}

/// An app the model asked for, resolved to what will actually be launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedApp {
    /// What the model asked for.
    pub asked: String,
    /// The app's own display name (the `.app` folder's name).
    pub name: String,
    pub bundle_id: Option<String>,
    /// The folder `open` will be handed; `None` when launching by bundle id.
    pub path: Option<PathBuf>,
}

/// Resolve and deny-check one request BEFORE anything is started.
pub fn resolve_and_check(
    raw: &str,
    roots: &[PathBuf],
    policy: &DenyPolicy,
) -> Result<ResolvedApp, String> {
    let parsed = parse_app_ref(raw)?;
    let resolved = match &parsed {
        AppRef::Name(name) => {
            // Check the asked-for name first so a denied name never even
            // reads the filesystem.
            deny(policy, name, None)?;
            let path = find_app_by_name(name, roots).ok_or_else(|| {
                format!(
                    "No installed app is named {name:?}. Check the spelling, or give its bundle \
                     id. desktop_apps lists what is running."
                )
            })?;
            let display = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(name)
                .to_string();
            let bundle_id = bundle_id_of(&path);
            ResolvedApp {
                asked: name.clone(),
                name: display,
                bundle_id,
                path: Some(path),
            }
        }
        AppRef::BundleId(id) => {
            // Same path as a name: deny-check the id, then find the real app
            // folder that carries it, so the display name and the true bundle
            // are checked too and `open` is handed that folder, never the id.
            deny(policy, id, Some(id))?;
            let path = find_app_by_bundle(id, roots).ok_or_else(|| {
                format!(
                    "No installed app has the bundle id {id:?}. Check it, or give the app's name."
                )
            })?;
            let display = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(id)
                .to_string();
            ResolvedApp {
                asked: id.clone(),
                name: display,
                bundle_id: bundle_id_of(&path).or_else(|| Some(id.clone())),
                path: Some(path),
            }
        }
    };
    deny(policy, &resolved.asked, resolved.bundle_id.as_deref())?;
    deny(policy, &resolved.name, resolved.bundle_id.as_deref())?;
    Ok(resolved)
}

fn deny(policy: &DenyPolicy, name: &str, bundle: Option<&str>) -> Result<(), String> {
    match policy.check_app(name, bundle) {
        Some(why) => Err(super::denylist::denied_error(&why)),
        None => Ok(()),
    }
}

/// Start the app. `open` is run directly (no shell) with arguments built from
/// the validated, resolved request only.
#[cfg(target_os = "macos")]
pub fn launch(app: &ResolvedApp) -> Result<(), String> {
    let mut cmd = std::process::Command::new("/usr/bin/open");
    match &app.path {
        Some(path) => {
            cmd.arg(path);
        }
        None => return Err("Nothing to open.".to_string()),
    }
    let out = cmd
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Could not start the app: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let why = String::from_utf8_lossy(&out.stderr);
        let why = why.trim();
        Err(format!(
            "macOS could not open {}: {}",
            app.name,
            if why.is_empty() { "unknown error" } else { why }
        ))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn launch(_app: &ResolvedApp) -> Result<(), String> {
    Err("Desktop Control is only available on macOS.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_app(root: &Path, name: &str, bundle: &str) -> PathBuf {
        let app = root.join(format!("{name}.app"));
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(
            app.join("Contents").join("Info.plist"),
            format!(
                "<?xml version=\"1.0\"?><plist><dict><key>CFBundleName</key><string>{name}</string>\
                 <key>CFBundleIdentifier</key><string>{bundle}</string></dict></plist>"
            ),
        )
        .unwrap();
        app
    }

    #[test]
    fn parses_names_bundle_ids_and_refuses_paths_and_flags() {
        assert_eq!(
            parse_app_ref("Notes").unwrap(),
            AppRef::Name("Notes".into())
        );
        assert_eq!(
            parse_app_ref("  notes.app ").unwrap(),
            AppRef::Name("notes".into())
        );
        assert_eq!(
            parse_app_ref("Final Cut Pro").unwrap(),
            AppRef::Name("Final Cut Pro".into())
        );
        assert_eq!(
            parse_app_ref("com.apple.Notes").unwrap(),
            AppRef::BundleId("com.apple.Notes".into())
        );
        for bad in [
            "",
            "   ",
            "/Applications/Notes.app",
            "../Notes",
            "-a Notes",
            "--args",
            "Notes; rm -rf ~",
            "Notes\nTextEdit",
            "~/Library/Evil",
            ".hidden",
            &"x".repeat(APP_ARG_MAX + 1),
        ] {
            assert!(parse_app_ref(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn finds_an_app_case_insensitively_and_reads_its_bundle_id() {
        let dir = tempfile::tempdir().unwrap();
        let app = fake_app(dir.path(), "Notes", "com.example.notes");
        let roots = vec![dir.path().to_path_buf()];
        assert_eq!(find_app_by_name("notes", &roots), Some(app.clone()));
        assert_eq!(find_app_by_name("Missing", &roots), None);
        assert_eq!(bundle_id_of(&app).as_deref(), Some("com.example.notes"));
    }

    #[test]
    fn earlier_roots_win_so_a_home_folder_app_cannot_shadow_the_system_one() {
        let system = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let real = fake_app(system.path(), "Notes", "com.example.real");
        fake_app(home.path(), "Notes", "com.example.fake");
        let roots = vec![system.path().to_path_buf(), home.path().to_path_buf()];
        assert_eq!(find_app_by_name("Notes", &roots), Some(real));
    }

    #[test]
    fn resolves_a_name_to_its_folder_and_bundle() {
        let dir = tempfile::tempdir().unwrap();
        fake_app(dir.path(), "Notes", "com.example.notes");
        let r = resolve_and_check("notes", &[dir.path().to_path_buf()], &DenyPolicy::default())
            .unwrap();
        assert_eq!(r.name, "Notes");
        assert_eq!(r.bundle_id.as_deref(), Some("com.example.notes"));
        assert!(r.path.unwrap().ends_with("Notes.app"));
    }

    #[test]
    fn the_deny_list_refuses_by_asked_name_resolved_name_and_bundle_id() {
        let dir = tempfile::tempdir().unwrap();
        let roots = vec![dir.path().to_path_buf()];
        let policy = DenyPolicy::default();
        // By the name the model typed, with nothing installed at all.
        let e = resolve_and_check("Keychain Access", &roots, &policy).unwrap_err();
        assert!(e.contains("desktop_target_denied"), "{e}");
        // By bundle id, before anything is looked up.
        let e = resolve_and_check("com.1password.1password", &roots, &policy).unwrap_err();
        assert!(e.contains("desktop_target_denied"), "{e}");
        // By a bundle id whose real app carries a denied name.
        fake_app(dir.path(), "Keychain Access", "com.example.kc");
        let e = resolve_and_check("com.example.kc", &roots, &policy).unwrap_err();
        assert!(e.contains("desktop_target_denied"), "{e}");
        // Permagent itself, and System Settings, can never be opened by it.
        for locked in [
            "Permagent",
            "System Settings",
            "com.apple.systempreferences",
        ] {
            let e = resolve_and_check(locked, &roots, &policy).unwrap_err();
            assert!(e.contains("desktop_target_denied"), "{locked}: {e}");
        }
        // A harmless-looking name whose bundle id is denied.
        fake_app(dir.path(), "Vault Helper", "com.bitwarden.desktop");
        let e = resolve_and_check("Vault Helper", &roots, &policy).unwrap_err();
        assert!(e.contains("desktop_target_denied"), "{e}");
    }

    #[test]
    fn a_bundle_id_resolves_to_the_real_folder_or_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fake_app(dir.path(), "Notes", "com.example.notes");
        let roots = vec![dir.path().to_path_buf()];
        let r = resolve_and_check("com.example.NOTES", &roots, &DenyPolicy::default()).unwrap();
        assert_eq!(r.name, "Notes");
        assert!(
            r.path.unwrap().ends_with("Notes.app"),
            "launched by folder, not by id"
        );
        let e = resolve_and_check("com.example.none", &roots, &DenyPolicy::default()).unwrap_err();
        assert!(e.contains("No installed app"), "{e}");
    }

    #[test]
    fn an_owner_added_deny_pattern_applies() {
        let dir = tempfile::tempdir().unwrap();
        fake_app(dir.path(), "Ledger", "com.example.ledger");
        let policy = DenyPolicy::new(vec!["com.example.ledger".to_string()], vec![]);
        assert!(resolve_and_check("Ledger", &[dir.path().to_path_buf()], &policy).is_err());
    }

    #[test]
    fn an_app_that_is_not_installed_is_refused_not_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let e = resolve_and_check(
            "Nonexistent",
            &[dir.path().to_path_buf()],
            &DenyPolicy::default(),
        )
        .unwrap_err();
        assert!(e.contains("No installed app"), "{e}");
    }

    #[test]
    fn plist_reader_ignores_other_keys() {
        let xml = "<dict><key>CFBundleIdentifierX</key><string>no</string>\
                   <key>CFBundleIdentifier</key>\n<string> com.example.ok </string></dict>";
        assert_eq!(
            xml_plist_string(xml, "CFBundleIdentifier").as_deref(),
            Some("com.example.ok")
        );
    }
}
