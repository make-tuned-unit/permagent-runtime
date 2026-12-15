//! The coding shortcut always uses the embedded harness. A similarly named
//! recipe in the checkout must never get to replace a user's unattended run.
use crate::cli::{InputConfig, ModelOptions};
use crate::recipes::builtin_recipes::{builtin_recipe_file, PERMAGENT_CODING_RECIPE_NAME};
use anyhow::{ensure, Context, Result};
use clap::Args;
use permagent::config::{role_model_from_config, Config, GooseMode, ModelRole};
use permagent::projects::{self, CreateProject};
use permagent::recipe::Recipe;
use permagent::session::SessionManager;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Args, Debug)]
pub struct CodeOptions {
    /// Start with this task, then continue interactively unless --auto is set
    #[arg(value_name = "TASK", value_parser = nonempty_task)]
    pub task: Option<String>,

    /// Run a task unattended, automatically approving tool calls. Can change files and incur charges.
    #[arg(long, requires = "task")]
    pub auto: bool,

    /// Preview the launch offline without reading credentials, creating a session or calling a model
    #[arg(long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub model_opts: ModelOptions,
}

fn nonempty_task(task: &str) -> Result<String, String> {
    if task.trim().is_empty() {
        return Err("provide a non-empty task or omit it to start a conversation".into());
    }
    if task
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t' | '\r'))
    {
        return Err("remove terminal control characters from the task".into());
    }
    Ok(task.to_owned())
}

impl CodeOptions {
    pub(crate) fn mode(&self) -> GooseMode {
        if self.auto {
            GooseMode::Auto
        } else {
            GooseMode::Approve
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.validate_for(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
    }

    pub(crate) fn validate_for(&self, terminal: bool) -> Result<()> {
        for (flag, value) in [
            ("--provider", &self.model_opts.provider),
            ("--model", &self.model_opts.model),
        ] {
            if let Some(value) = value {
                ensure!(
                    !value.is_empty() && value.trim() == value && !value.contains(char::is_control),
                    "{flag} needs a non-empty identifier without surrounding whitespace"
                );
            }
        }
        ensure!(
            self.dry_run || self.auto || terminal,
            "Interactive coding needs a terminal for input and output. Run `permagent code` in a terminal, or explicitly use `permagent code --auto \"task\"` to approve tools unattended. Preview with --dry-run."
        );
        Ok(())
    }

    pub(crate) async fn prepare_workspace(&self) -> Result<()> {
        let config = Config::global();
        ensure!(
            config.get_goose_mode().ok() == Some(self.mode()),
            "Could not confirm the requested tool approval mode. No coding session started."
        );
        let cwd = std::env::current_dir()?.canonicalize()?;
        let root = git_root(&cwd)?;
        // Leave model selection to the session builder. Probe for a missing
        // pair here only to give a useful error before registering a project.
        if self.model_opts.provider.is_none() || self.model_opts.model.is_none() {
            let role = role_model_from_config(ModelRole::Harness);
            if role.route.is_none() {
                let provider = self
                    .model_opts
                    .provider
                    .clone()
                    .or_else(|| config.get_goose_provider().ok());
                let model = self
                    .model_opts
                    .model
                    .clone()
                    .or_else(|| config.get_goose_model().ok());
                ensure!(
                    provider.is_some_and(|p| !p.trim().is_empty()) && model.is_some_and(|m| !m.trim().is_empty()),
                    "No complete coding model is configured. Run `permagent configure` to connect a provider, or pass both --provider and --model for this run."
                );
            }
        }
        let pool = SessionManager::instance().pool_clone().await?;
        ensure_project(&pool, &cwd, &root).await
    }

    /// Build a copyable POSIX invocation, keeping even a task that starts
    /// with '--auto' in the positional argument slot.
    pub(crate) fn launch_command(&self) -> Result<String> {
        let mut args = vec!["permagent", "code"];
        if self.auto {
            args.push("--auto");
        }
        if let Some(provider) = &self.model_opts.provider {
            args.extend(["--provider", provider.as_str()]);
        }
        if let Some(model) = &self.model_opts.model {
            args.extend(["--model", model.as_str()]);
        }
        if let Some(task) = &self.task {
            if task.starts_with('-') {
                args.push("--");
            }
            args.push(task);
        }
        Ok(shlex::try_join(args)?)
    }

    pub(crate) fn preview(&self) -> Result<String> {
        let mode = if self.auto {
            "Unattended (--auto). Tool calls are automatically approved. Files may change and model charges may apply."
        } else {
            "Interactive (approve). Requires a terminal and requests approval for tools."
        };
        let provider = self
            .model_opts
            .provider
            .as_deref()
            .unwrap_or("<configured provider>");
        let model = self
            .model_opts
            .model
            .as_deref()
            .unwrap_or("<configured model>");
        let cwd = std::env::current_dir()?;
        Ok(format!(
            "Permagent Code · offline preview\n\
             Folder     {cwd:?}\n\
             Harness    {PERMAGENT_CODING_RECIPE_NAME} (built in)\n\
             Mode       {mode}\n\
             Requested  {provider}/{model}\n\
             Routing    Unspecified values follow the harness and session settings at launch.\n\
             Plan       Register the Git root locally if needed, plan the task, then verify changes.\n\
             Requires   A Git checkout with a commit and a provider (see `permagent configure`).\n\
             Launch     {}\n\
             No credentials read, files written, model calls or charges. Project and provider availability are unchecked.",
            self.launch_command()?
        ))
    }
}

/// Git applies its own ownership checks. Reject an environment override
/// pointing outside the current checkout, and never create history here.
fn git_root(cwd: &Path) -> Result<PathBuf> {
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(cwd)
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .context("Could not run Git. Install Git and retry in a trusted checkout")
    };
    let top = git(&["rev-parse", "--show-toplevel"])?;
    ensure!(
        top.status.success(),
        "Run `permagent code` in a trusted Git checkout. Git reported {}",
        String::from_utf8_lossy(&top.stderr).trim()
    );
    let path = std::str::from_utf8(&top.stdout)?.trim_end_matches(['\r', '\n']);
    let root = Path::new(path).canonicalize()?;
    ensure!(
        root.parent().is_some() && cwd.starts_with(&root) && path.trim() == path,
        "Git reported an unexpected project root. Check GIT_DIR and GIT_WORK_TREE before retrying."
    );
    ensure!(
        git(&["rev-parse", "--verify", "HEAD^{commit}"])?.status.success(),
        "Coding workers need a first commit. Review `git status`, stage the files you intend to track with `git add -- <files>`, then run `git commit -m 'Initial commit'` and retry."
    );
    Ok(root)
}

async fn ensure_project(pool: &sqlx::SqlitePool, cwd: &Path, root: &Path) -> Result<()> {
    let all = projects::list_projects(pool, None)
        .await
        .map_err(anyhow::Error::msg)?;
    if let Some(project) = all
        .iter()
        .filter_map(|project| {
            let registered = Path::new(project.root_path.as_deref()?)
                .canonicalize()
                .ok()?;
            // In a nested checkout, an enclosing project's Git history and
            // worker worktrees belong to a different repository.
            (registered.starts_with(root) && cwd.starts_with(&registered))
                .then_some((registered, project))
        })
        .max_by_key(|(path, _)| path.components().count())
        .map(|(_, project)| project)
    {
        ensure!(project.status == "active", "Project {:?} is {}. Reactivate it in Permagent Projects before starting a coding session.", project.name, project.status);
        return Ok(());
    }
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !projects::slugify(name).is_empty())
        .unwrap_or("Coding project");
    let project = projects::create_project(
        pool,
        CreateProject {
            name: name.to_owned(),
            root_path: Some(
                root.to_str()
                    .context("Git root must be valid UTF-8")?
                    .to_owned(),
            ),
            ..Default::default()
        },
    )
    .await
    .map_err(anyhow::Error::msg)
    .context("Could not register the local Git checkout")?;
    eprintln!("Registered local project {:?} at {root:?}.", project.name);
    Ok(())
}

/// The built-in has no template parameters. Parse it directly, keeping all
/// task text out of YAML and system instructions.
pub(crate) fn coding_input(task: Option<String>) -> Result<(InputConfig, Option<Recipe>)> {
    let source = builtin_recipe_file(PERMAGENT_CODING_RECIPE_NAME)
        .context("The built-in coding recipe is missing")?;
    let recipe = Recipe::from_content(&source.content)?;
    let input = InputConfig {
        contents: task,
        additional_system_prompt: recipe.instructions.clone(),
    };
    Ok((input, Some(recipe)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_git_history_gets_first_commit_guidance_without_changing_history() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        assert!(Command::new("git")
            .current_dir(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let message = git_root(&root).unwrap_err().to_string();
        assert!(message.contains("first commit"), "{message}");
        assert!(!Command::new("git")
            .current_dir(&root)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .unwrap()
            .status
            .success());
    }

    #[tokio::test]
    async fn first_launch_registers_once_and_respects_an_archived_project() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = SessionManager::new(tmp.path().to_path_buf());
        let pool = manager.pool_clone().await.unwrap();
        let root = tmp.path().canonicalize().unwrap().join("fresh checkout");
        let cwd = root.join("src");
        std::fs::create_dir_all(&cwd).unwrap();
        // A project above this Git checkout must never claim it.
        let outer = root.parent().unwrap();
        ensure_project(&pool, outer, outer).await.unwrap();
        ensure_project(&pool, &cwd, &root).await.unwrap();
        ensure_project(&pool, &root, &root).await.unwrap();
        let projects = projects::list_projects(&pool, None).await.unwrap();
        let registered = projects
            .iter()
            .filter(|p| p.root_path.as_deref() == root.to_str())
            .collect::<Vec<_>>();
        assert_eq!(registered.len(), 1);
        projects::update_project(
            &pool,
            &registered[0].id,
            projects::UpdateProject {
                status: Some("archived".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let err = ensure_project(&pool, &cwd, &root).await.unwrap_err();
        assert!(err.to_string().contains("archived"));
        assert_eq!(
            projects::list_projects(&pool, None).await.unwrap().len(),
            projects.len()
        );
    }
}
