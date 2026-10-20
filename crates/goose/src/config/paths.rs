//! Filesystem roots. In lib test builds an unset `PERMAGENT_PATH_ROOT` falls back to the pinned temp root, never `~/.permagent`, so a test racing an env-var window cannot write to the live store.

use std::path::PathBuf;

pub struct Paths;

impl Paths {
    fn base_dir() -> PathBuf {
        if let Ok(test_root) = std::env::var("PERMAGENT_PATH_ROOT") {
            PathBuf::from(test_root)
        } else {
            Self::unset_root_fallback()
        }
    }

    #[cfg(not(test))]
    fn unset_root_fallback() -> PathBuf {
        dirs::home_dir()
            .expect("permagent requires a home dir")
            .join(".permagent")
    }

    #[cfg(test)]
    fn unset_root_fallback() -> PathBuf {
        crate::config::base::test_config_root()
    }

    pub fn config_dir() -> PathBuf {
        Self::base_dir()
    }

    pub fn data_dir() -> PathBuf {
        Self::base_dir()
    }

    pub fn state_dir() -> PathBuf {
        Self::base_dir()
    }

    pub fn in_state_dir(subpath: &str) -> PathBuf {
        Self::state_dir().join(subpath)
    }

    pub fn in_config_dir(subpath: &str) -> PathBuf {
        Self::config_dir().join(subpath)
    }

    pub fn in_data_dir(subpath: &str) -> PathBuf {
        Self::data_dir().join(subpath)
    }

    pub fn logs_dir() -> PathBuf {
        Self::base_dir().join("logs")
    }

    pub fn spectral_dir() -> PathBuf {
        Self::base_dir().join("spectral")
    }

    pub fn spectral_db() -> PathBuf {
        Self::spectral_dir().join("permagent.db")
    }

    /// Directory for the Spectral Brain (knowledge graph + fingerprint store).
    pub fn brain_dir() -> PathBuf {
        Self::base_dir().join("brain")
    }

    /// Permagent-owned intake directory. Browser downloads (and, later, other
    /// intake flows) land here as files on disk; a metadata row per file lives
    /// in permagent.db (see [`crate::inbox`]). `disk_path` columns are stored
    /// relative to this directory.
    pub fn inbox_dir() -> PathBuf {
        Self::base_dir().join("inbox")
    }

    /// Ontology file used by the Spectral Brain.
    pub fn brain_ontology() -> PathBuf {
        Self::brain_dir().join("ontology.toml")
    }

    /// Directory holding the user's skills as portable `SKILL.md` folders (the
    /// open agentskills.io standard). This is the source-of-truth store the
    /// `skills` platform extension already discovers as a global skills dir, and
    /// the target the auto-skills loop writes learned skills into. Skills here
    /// are portable in and out of Claude Code, Cursor, Codex, and any other
    /// agentskills.io-compatible client.
    pub fn skills_dir() -> PathBuf {
        Self::base_dir().join("skills")
    }

    /// Generated Grow stills and Higgsfield downloads, keyed by project then
    /// card: `grow-media/<project_id>/<card_id>/`. Per-user data dir — never a
    /// repo path, never a hardcoded project.
    pub fn grow_media_dir() -> PathBuf {
        Self::base_dir().join("grow-media")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lib_test_never_resolves_paths_to_the_home_permagent_dir_20261020() {
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", None::<&str>)]);
        let base = Paths::base_dir();
        assert!(
            base.starts_with(crate::config::base::test_config_root()),
            "{} must be under the test root",
            base.display()
        );
        let live = dirs::home_dir().expect("home dir").join(".permagent");
        assert!(!base.starts_with(&live));
    }
}
