use std::{
    env::{self},
    ffi::{OsStr, OsString},
    path::PathBuf,
};

use anyhow::{Context, Result};

use crate::config::Config;

pub struct SearchPaths {
    paths: Vec<PathBuf>,
}

impl SearchPaths {
    pub fn builder() -> Self {
        let configured_paths = Config::global()
            .get_goose_search_paths()
            .unwrap_or_default();

        let mut paths = configured_paths
            .into_iter()
            .map(|path| PathBuf::from(&*shellexpand::tilde(&path)))
            .collect::<Vec<_>>();

        let mise_data_dir = env::var_os("MISE_DATA_DIR");
        let xdg_data_home = env::var_os("XDG_DATA_HOME");
        let home = dirs::home_dir();
        if let Some(shims) = mise_shims_directory(
            mise_data_dir.as_deref(),
            xdg_data_home.as_deref(),
            home.as_deref(),
        ) {
            // mise exposes installed tool shims here. Adding only this stable
            // entry point lets both executable probes and spawned children use
            // the same launcher without scanning versioned install trees.
            paths.push(shims);
        }

        paths.push(PathBuf::from(&*shellexpand::tilde("~/.local/bin")));

        #[cfg(unix)]
        {
            paths.push("/usr/local/bin".into());
        }

        if cfg!(target_os = "macos") {
            paths.push("/opt/homebrew/bin".into());
            paths.push("/opt/local/bin".into());
        }

        Self { paths }
    }

    pub fn with_npm(mut self) -> Self {
        if cfg!(windows) {
            if let Some(appdata) = dirs::data_dir() {
                self.paths.push(appdata.join("npm"));
            }
        } else if let Some(home) = dirs::home_dir() {
            self.paths.push(home.join(".npm-global/bin"));
        }
        self
    }

    pub fn path(&self) -> Result<OsString> {
        env::join_paths(
            self.paths.iter().cloned().chain(
                env::var_os("PATH")
                    .as_ref()
                    .map(env::split_paths)
                    .into_iter()
                    .flatten(),
            ),
        )
        .map_err(Into::into)
    }

    pub fn resolve<N>(&self, name: N) -> Result<PathBuf>
    where
        N: AsRef<OsStr>,
    {
        which::which_in_global(name.as_ref(), Some(self.path()?))?
            .next()
            .with_context(|| {
                format!(
                    "could not resolve command '{}': file does not exist",
                    name.as_ref().to_string_lossy()
                )
            })
    }
}

fn mise_shims_directory(
    mise_data_dir: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let absolute_nonempty = |value: Option<&OsStr>| {
        let path = PathBuf::from(value?);
        (!path.as_os_str().is_empty() && path.is_absolute()).then_some(path)
    };

    if let Some(data_dir) = absolute_nonempty(mise_data_dir) {
        return Some(data_dir.join("shims"));
    }
    if let Some(data_home) = absolute_nonempty(xdg_data_home) {
        return Some(data_home.join("mise").join("shims"));
    }
    home.map(|home| home.join(".local").join("share").join("mise").join("shims"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mise_shims_directory_prefers_mise_data_dir() {
        let path = mise_shims_directory(
            Some(OsStr::new("/custom/mise-data")),
            Some(OsStr::new("/custom/xdg-data")),
            Some(std::path::Path::new("/home/tester")),
        );

        assert_eq!(path, Some(PathBuf::from("/custom/mise-data/shims")));
    }

    #[test]
    fn mise_shims_directory_uses_xdg_data_home_before_the_home_default() {
        let path = mise_shims_directory(
            None,
            Some(OsStr::new("/custom/xdg-data")),
            Some(std::path::Path::new("/home/tester")),
        );

        assert_eq!(path, Some(PathBuf::from("/custom/xdg-data/mise/shims")));
    }

    #[test]
    fn mise_shims_directory_falls_back_to_home_and_ignores_empty_or_relative_overrides() {
        let path = mise_shims_directory(
            Some(OsStr::new("relative/mise-data")),
            Some(OsStr::new("")),
            Some(std::path::Path::new("/home/tester")),
        );

        assert_eq!(
            path,
            Some(PathBuf::from("/home/tester/.local/share/mise/shims"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn mise_shim_fixtures_resolve_and_enter_the_spawn_path() {
        use std::os::unix::fs::PermissionsExt;

        let root = env::temp_dir().join(format!(
            "permagent-mise-shims-test-{}",
            uuid::Uuid::new_v4()
        ));
        let data_dir = root.join("mise-data");
        let shims = data_dir.join("shims");
        std::fs::create_dir_all(&shims).unwrap();

        for name in ["codex", "node"] {
            let fixture = shims.join(name);
            std::fs::write(&fixture, b"#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let shims = mise_shims_directory(Some(data_dir.as_os_str()), None, None).unwrap();
        let search_paths = SearchPaths {
            paths: vec![shims.clone()],
        };
        assert_eq!(search_paths.resolve("codex").unwrap(), shims.join("codex"));
        assert_eq!(search_paths.resolve("node").unwrap(), shims.join("node"));

        let child_path = search_paths.path().unwrap();
        assert!(env::split_paths(&child_path).any(|path| path == shims));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn test_path_preserves_existing_path() {
        let search_paths = SearchPaths::builder();
        let combined_path = search_paths.path().unwrap();

        if let Some(existing_path) = env::var_os("PATH") {
            let combined_str = combined_path.to_string_lossy();
            let existing_str = existing_path.to_string_lossy();

            assert!(combined_str.contains(&existing_str.to_string()));
        }
    }

    #[test]
    fn test_resolve_nonexistent_executable() {
        let search_paths = SearchPaths::builder();

        let result = search_paths.resolve("nonexistent_executable_12345_abcdef");

        assert!(
            result.is_err(),
            "Resolving nonexistent executable should return an error"
        );
    }

    #[test]
    fn test_resolve_common_executable() {
        let search_paths = SearchPaths::builder();

        #[cfg(unix)]
        let test_executable = "sh";

        #[cfg(windows)]
        let test_executable = "cmd";

        search_paths
            .resolve(test_executable)
            .expect("should resolve sh (or cmd on Windows)");
    }
}
