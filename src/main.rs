use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Datelike, Local};
use futures::{StreamExt as _, TryStreamExt as _};
use jj_lib::config::{ConfigSource, StackedConfig};
use jj_lib::default_backend_factories::{
    default_backend_factories, default_working_copy_factories,
};
use jj_lib::git::{
    self, GitFetch, GitFetchRefExpression, GitImportOptions, GitSettings,
    GitSidebandLineTerminator, GitSubprocessCallback, expand_fetch_refspecs,
};
use jj_lib::gitignore::GitIgnoreFile;
use jj_lib::matchers::{EverythingMatcher, NothingMatcher};
use jj_lib::ref_name::{RefName, RemoteRefSymbol};
use jj_lib::repo::{ReadonlyRepo, Repo};
use jj_lib::repo_path::RepoPath;
use jj_lib::revset::{RevsetExpression, RevsetFilterPredicate};
use jj_lib::settings::UserSettings;
use jj_lib::str_util::StringExpression;
use jj_lib::working_copy::SnapshotOptions;
use jj_lib::workspace::Workspace;
use rayon::prelude::*;

const VERSION: &str = "0.5.0";
const USAGE: &str = r#"Uberstat: native Jujutsu status across every repository in a workspace.

Usage:
  uberstat [rootDir] [options]

Options:
  -h, --help       Show this help message
  -v, --version    Print version information and exit
  -c, --no-color   Disable ANSI colors
  -f, --no-files   Do not list working-copy changes
      --no-fetch   Use locally cached remote state without fetching
      --verbose    Show change IDs, bookmarks, and full timestamps

If rootDir is omitted, uberstat uses $UBERSTAT_ROOT.
"#;

#[derive(Clone, Debug)]
struct Options {
    root: Option<PathBuf>,
    color: bool,
    files: bool,
    fetch: bool,
    verbose: bool,
    help: bool,
    version: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            root: None,
            color: true,
            files: true,
            fetch: true,
            verbose: false,
            help: false,
            version: false,
        }
    }
}

#[derive(Debug)]
struct Project {
    name: String,
    change_id: String,
    description: String,
    parent_ids: String,
    parent_description: String,
    bookmarks: String,
    empty: bool,
    conflict: bool,
    modified: Option<DateTime<Local>>,
    diff: Vec<String>,
    local_changes: usize,
    divergent_changes: usize,
    behind_main: Option<usize>,
    fetch_error: Option<String>,
    error: Option<String>,
}

impl Project {
    fn failed(name: String, error: anyhow::Error) -> Self {
        Self {
            name,
            change_id: String::new(),
            description: String::new(),
            parent_ids: String::new(),
            parent_description: String::new(),
            bookmarks: String::new(),
            empty: true,
            conflict: false,
            modified: None,
            diff: vec![],
            local_changes: 0,
            divergent_changes: 0,
            behind_main: None,
            fetch_error: None,
            error: Some(format!("{error:#}")),
        }
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("uberstat: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut options = parse_args(env::args().skip(1))?;
    if options.help {
        print!("{USAGE}");
        return Ok(());
    }
    if options.version {
        println!("uberstat {VERSION}");
        return Ok(());
    }
    if options.root.is_none() {
        options.root = env::var_os("UBERSTAT_ROOT").map(PathBuf::from);
    }
    let root = options.root.as_deref().ok_or_else(|| {
        anyhow!("no workspace directory provided (and $UBERSTAT_ROOT is not set)")
    })?;

    let settings = Arc::new(load_user_settings()?);
    let (mut projects, excluded) = inspect_workspace(root, settings, options.files, options.fetch)?;
    projects.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.name.cmp(&right.name))
    });
    render(io::stdout().lock(), &projects, &excluded, &options)?;
    Ok(())
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options> {
    let mut options = Options::default();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => options.help = true,
            "-v" | "--version" => options.version = true,
            "-c" | "--no-color" => options.color = false,
            "-f" | "--no-files" => options.files = false,
            "--no-fetch" => options.fetch = false,
            "--verbose" => options.verbose = true,
            _ if arg.starts_with('-') => bail!("unknown option {arg:?}"),
            _ if options.root.is_some() => bail!("only one workspace directory may be provided"),
            _ => options.root = Some(arg.into()),
        }
    }
    Ok(options)
}

fn load_user_settings() -> Result<UserSettings> {
    let mut config = StackedConfig::with_defaults();
    let mut paths = vec![];
    if let Some(config_paths) = env::var_os("JJ_CONFIG") {
        paths.extend(env::split_paths(&config_paths));
    } else if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let legacy = home.join(".jjconfig.toml");
        if legacy.exists() {
            paths.push(legacy);
        }
        let config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        paths.push(config_home.join("jj/config.toml"));
        let fragments = config_home.join("jj/conf.d");
        if fragments.is_dir() {
            config
                .load_dir(ConfigSource::User, &fragments)
                .with_context(|| format!("load {}", fragments.display()))?;
        }
    }
    for path in paths.into_iter().filter(|path| path.is_file()) {
        config
            .load_file(ConfigSource::User, &path)
            .with_context(|| format!("load {}", path.display()))?;
    }
    UserSettings::from_config(config).context("load jj settings")
}

fn inspect_workspace(
    root: &Path,
    settings: Arc<UserSettings>,
    include_files: bool,
    fetch: bool,
) -> Result<(Vec<Project>, Vec<String>)> {
    let root = root
        .canonicalize()
        .with_context(|| format!("read {}", root.display()))?;
    let mut repositories = vec![];
    let mut excluded = vec![];
    for entry in fs::read_dir(&root).with_context(|| format!("read {}", root.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().join(".jj").is_dir() {
            repositories.push((name, entry.path()));
        } else {
            excluded.push(name);
        }
    }
    excluded.sort();

    let projects = repositories
        .into_par_iter()
        .map(|(name, path)| {
            pollster::block_on(inspect_project(
                &name,
                &path,
                &settings,
                include_files,
                fetch,
            ))
            .unwrap_or_else(|error| Project::failed(name, error))
        })
        .collect();
    Ok((projects, excluded))
}

async fn inspect_project(
    name: &str,
    path: &Path,
    settings: &UserSettings,
    include_files: bool,
    fetch: bool,
) -> Result<Project> {
    let factories = default_backend_factories();
    let working_copy_factories = default_working_copy_factories();
    let mut workspace = Workspace::load(settings, path, &factories, &working_copy_factories)
        .with_context(|| format!("load jj workspace {}", path.display()))?;
    let repo = workspace
        .repo_loader()
        .load_at_head()
        .await
        .context("load repository")?;

    // Capture activity before fetching so uberstat's own operation doesn't
    // make every repository appear recently modified.
    let modified = repo
        .operation()
        .metadata()
        .time
        .end
        .to_datetime()
        .ok()
        .map(|time| time.with_timezone(&Local));

    let remotes = git::get_all_remote_names(repo.store()).context("list git remotes")?;
    let primary_remote = remotes
        .iter()
        .find(|remote| remote.as_str() == "origin")
        .or_else(|| remotes.first())
        .cloned();
    let mut fetch_error = None;
    let mut fetched_tx = None;
    if fetch && let Some(remote) = &primary_remote {
        let mut tx = repo.start_transaction();
        let result: Result<()> = async {
            let git_settings = GitSettings::from_settings(settings).context("load git settings")?;
            let import_options = GitImportOptions {
                // A status dashboard must not rewrite or abandon local commits.
                abandon_unreachable_commits: false,
                record_synthetic_predecessors: git_settings.record_synthetic_predecessors,
                remote_auto_track_bookmarks: Default::default(),
            };
            let refs = expand_fetch_refspecs(
                remote,
                GitFetchRefExpression {
                    bookmark: StringExpression::all(),
                    tag: StringExpression::none(),
                },
            )
            .context("prepare fetch")?;
            let mut subprocess_options = git_settings.to_subprocess_options();
            subprocess_options
                .environment
                .insert("GIT_TERMINAL_PROMPT".into(), "0".into());
            let mut fetcher = GitFetch::new(tx.repo_mut(), subprocess_options, &import_options)
                .context("prepare git fetch")?;
            fetcher
                .fetch(remote, refs, &mut NullGitCallback, None)
                .with_context(|| format!("fetch {}", remote.as_str()))?;
            fetcher.import_refs().await.context("import fetched refs")?;
            Ok(())
        }
        .await;
        if let Err(error) = result {
            fetch_error = Some(format!("{error:#}"));
        } else {
            // Inspect the imported view in memory. Publishing it would make a
            // status command alter bookmarks and pollute the operation log.
            fetched_tx = Some(tx);
        }
    }
    let status_repo: &dyn Repo = fetched_tx
        .as_ref()
        .map_or(repo.as_ref(), |tx| tx.repo() as &dyn Repo);

    let wc_id = status_repo
        .view()
        .get_wc_commit_id(workspace.workspace_name())
        .ok_or_else(|| anyhow!("workspace has no working-copy commit"))?
        .clone();
    let wc_commit = status_repo
        .store()
        .get_commit_async(&wc_id)
        .await
        .context("load working-copy commit")?;
    let parents = wc_commit.parents().await.context("load parent commits")?;
    let parent_tree = wc_commit
        .parent_tree(status_repo)
        .await
        .context("merge parent trees")?;

    // Snapshot into a transient tree. Dropping the lock leaves the repository
    // and operation log untouched while still observing current filesystem edits.
    let base_ignores = base_ignores(&repo)?;
    let current_tree = {
        let mut locked = workspace
            .start_working_copy_mutation()
            .await
            .context("lock working copy")?;
        let options = SnapshotOptions {
            base_ignores,
            progress: None,
            start_tracking_matcher: &EverythingMatcher,
            force_tracking_matcher: &NothingMatcher,
            max_new_file_size: 10 * 1024 * 1024,
        };
        let (tree, _) = locked
            .locked_wc()
            .snapshot(&options)
            .await
            .context("snapshot working copy")?;
        tree
    };

    let empty = current_tree.tree_ids_and_labels() == parent_tree.tree_ids_and_labels();
    let conflict = current_tree.has_conflict();
    let mut diff = vec![];
    if include_files {
        let mut stream = parent_tree.diff_stream(&current_tree, &EverythingMatcher);
        while let Some(entry) = stream.next().await {
            let values = entry.values.context("read tree difference")?;
            let status = if values.before.is_absent() {
                "A"
            } else if values.after.is_absent() {
                "D"
            } else {
                "M"
            };
            diff.push(format!("{status} {}", entry.path.as_internal_file_string()));
        }
    }

    let email = settings.user_email().to_owned();
    let authored =
        RevsetExpression::visible_heads()
            .ancestors()
            .intersection(&RevsetExpression::filter(
                RevsetFilterPredicate::AuthorEmail(StringExpression::exact(email)),
            ));
    let remote_ids = status_repo
        .view()
        .all_remote_bookmarks()
        .filter(|(symbol, _)| symbol.remote.as_str() != "git")
        .flat_map(|(_, remote)| remote.target.added_ids().cloned())
        .collect();
    let unpublished = authored.minus(&RevsetExpression::commits(remote_ids).ancestors());
    let unpublished_ids: Vec<_> = unpublished
        .evaluate(status_repo)
        .context("evaluate unpublished changes")?
        .stream()
        .try_collect()
        .await
        .context("read unpublished changes")?;
    let mut local_changes = 0;
    for id in unpublished_ids {
        let nonempty = if id == wc_id {
            !empty
        } else {
            !status_repo
                .store()
                .get_commit_async(&id)
                .await
                .context("load unpublished commit")?
                .is_empty(status_repo)
                .await
                .context("inspect unpublished commit")?
        };
        local_changes += usize::from(nonempty);
    }

    let divergent_changes = authored
        .intersection(&RevsetExpression::divergent())
        .evaluate(status_repo)
        .context("evaluate divergent changes")?
        .stream()
        .try_collect::<Vec<_>>()
        .await
        .context("read divergent changes")?
        .len();

    let remote_main_ids = primary_remote
        .as_ref()
        .into_iter()
        .flat_map(|remote| {
            status_repo
                .view()
                .get_remote_bookmark(RemoteRefSymbol {
                    name: RefName::new("main"),
                    remote,
                })
                .target
                .added_ids()
                .cloned()
        })
        .collect::<Vec<_>>();
    let main_ids = if remote_main_ids.is_empty() {
        status_repo
            .view()
            .get_local_bookmark(RefName::new("main"))
            .added_ids()
            .cloned()
            .collect()
    } else {
        remote_main_ids
    };
    let behind_main = if main_ids.is_empty() {
        None
    } else {
        Some(
            RevsetExpression::commits(main_ids)
                .ancestors()
                .minus(&RevsetExpression::commit(wc_id.clone()).ancestors())
                .evaluate(status_repo)
                .context("evaluate changes behind main")?
                .stream()
                .try_collect::<Vec<_>>()
                .await
                .context("read changes behind main")?
                .len(),
        )
    };

    let parent_ids = parents
        .iter()
        .map(|commit| short_change_id(commit.change_id()))
        .collect::<Vec<_>>()
        .join("+");
    let parent_description = parents
        .iter()
        .map(|commit| first_line(commit.description()))
        .filter(|description| !description.is_empty())
        .collect::<Vec<_>>()
        .join(" + ");
    let mut bookmarks = status_repo
        .view()
        .local_bookmarks_for_commit(&wc_id)
        .map(|(bookmark, _)| bookmark.as_str().to_owned())
        .collect::<Vec<_>>();
    for parent in &parents {
        bookmarks.extend(
            status_repo
                .view()
                .local_bookmarks_for_commit(parent.id())
                .map(|(bookmark, _)| bookmark.as_str().to_owned()),
        );
    }
    bookmarks.sort();
    bookmarks.dedup();

    Ok(Project {
        name: name.to_owned(),
        change_id: short_change_id(wc_commit.change_id()),
        description: first_line(wc_commit.description()),
        parent_ids,
        parent_description,
        bookmarks: bookmarks.join(","),
        empty,
        conflict,
        modified,
        diff,
        local_changes,
        divergent_changes,
        behind_main,
        fetch_error,
        error: None,
    })
}

struct NullGitCallback;

impl GitSubprocessCallback for NullGitCallback {
    fn needs_progress(&self) -> bool {
        false
    }

    fn progress(&mut self, _progress: &git::GitProgress) -> io::Result<()> {
        Ok(())
    }

    fn local_sideband(
        &mut self,
        _message: &[u8],
        _term: Option<GitSidebandLineTerminator>,
    ) -> io::Result<()> {
        Ok(())
    }

    fn remote_sideband(
        &mut self,
        _message: &[u8],
        _term: Option<GitSidebandLineTerminator>,
    ) -> io::Result<()> {
        Ok(())
    }
}

fn base_ignores(repo: &Arc<ReadonlyRepo>) -> Result<Arc<GitIgnoreFile>> {
    let mut ignores = GitIgnoreFile::empty();
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    if let Some(config_home) = config_home {
        ignores = ignores
            .chain_with_file(RepoPath::root(), config_home.join("git/ignore"))
            .context("load global git excludes")?;
    }
    if let Ok(backend) = jj_lib::git::get_git_backend(repo.store()) {
        ignores = ignores
            .chain_with_file(
                RepoPath::root(),
                backend.git_repo_path().join("info/exclude"),
            )
            .context("load repository git excludes")?;
    }
    Ok(ignores)
}

fn short_change_id(id: &jj_lib::backend::ChangeId) -> String {
    id.reverse_hex().chars().take(8).collect()
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().trim().to_owned()
}

fn render(
    mut output: impl Write,
    projects: &[Project],
    excluded: &[String],
    options: &Options,
) -> io::Result<()> {
    let name_width = projects
        .iter()
        .map(|project| project.name.chars().count())
        .max()
        .unwrap_or(0);
    let detail_width = projects
        .iter()
        .map(|project| {
            if options.verbose {
                project.change_id.chars().count() + 1
            } else {
                compact_summary(project).chars().count()
            }
        })
        .max()
        .unwrap_or(0);
    let badge_width = if options.verbose {
        0
    } else {
        projects
            .iter()
            .map(|project| compact_badges(project).chars().count())
            .max()
            .unwrap_or(0)
    };
    let now = Local::now();

    for project in projects {
        if let Some(error) = &project.error {
            writeln!(output, "{:<name_width$}  error: {error}", project.name)?;
            continue;
        }
        let mut name = project.name.clone();
        let mut detail = compact_summary(project);
        let mut badges = compact_badges(project);
        let timestamp = if options.verbose {
            detail = format!("@{}", project.change_id);
            badges = verbose_badges(project);
            project
                .modified
                .map(|time| time.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "unknown".to_owned())
        } else {
            format_compact_time(project.modified, now)
        };

        if options.color {
            name = if project.empty {
                format!("\x1b[1m{name}\x1b[0m")
            } else {
                format!("\x1b[1;33m{name}\x1b[0m")
            };
            if options.verbose {
                detail = format!("\x1b[36m{detail}\x1b[0m");
            }
            if project.conflict || project.divergent_changes > 0 || project.fetch_error.is_some() {
                badges = format!("\x1b[31m{badges}\x1b[0m");
            } else if project.local_changes > 0 || project.behind_main.unwrap_or(0) > 0 {
                badges = format!("\x1b[33m{badges}\x1b[0m");
            }
            if options.verbose {
                writeln!(
                    output,
                    "{:>width$}  {:<detail$}  {}{}  \x1b[90m{}\x1b[0m",
                    name,
                    detail,
                    verbose_context(project),
                    badges,
                    timestamp,
                    width = name_width + ansi_width(&name),
                    detail = detail_width + ansi_width(&detail),
                )?;
            } else {
                writeln!(
                    output,
                    "{:>width$}  {:<detail_width$}  {:<badges_width$}  \x1b[90m{}\x1b[0m",
                    name,
                    detail,
                    badges,
                    timestamp,
                    width = name_width + ansi_width(&name),
                    badges_width = badge_width + ansi_width(&badges),
                )?;
            }
        } else {
            let dirty = if project.empty { ' ' } else { '*' };
            if options.verbose {
                writeln!(
                    output,
                    "{:>name_width$}{dirty}  {detail:<detail_width$}  {}{}  {timestamp}",
                    project.name,
                    verbose_context(project),
                    badges,
                )?;
            } else {
                writeln!(
                    output,
                    "{:>name_width$}{dirty}  {detail:<detail_width$}  {badges:<badge_width$}  {timestamp}",
                    project.name,
                )?;
            }
        }
        if options.files {
            for line in &project.diff {
                writeln!(output, "{:name_width$}  {line}", "")?;
            }
        }
        if options.verbose
            && let Some(error) = &project.fetch_error
        {
            writeln!(output, "{:name_width$}  fetch: {error}", "")?;
        }
    }
    if !excluded.is_empty() {
        writeln!(output, "Excluded (non-jj) dirs: {}", excluded.join(", "))?;
    }
    Ok(())
}

fn compact_summary(project: &Project) -> String {
    let summary = if !project.description.is_empty() {
        &project.description
    } else if project.empty && !project.parent_description.is_empty() {
        &project.parent_description
    } else {
        "(undescribed)"
    };
    let characters: Vec<_> = summary.chars().collect();
    if characters.len() > 48 {
        characters[..45].iter().collect::<String>() + "..."
    } else {
        summary.to_owned()
    }
}

fn compact_badges(project: &Project) -> String {
    let mut badges = vec![];
    if project.local_changes > 0 {
        badges.push(format!("↑{}", project.local_changes));
    }
    if project.conflict {
        badges.push("!".to_owned());
    }
    if project.divergent_changes > 0 {
        badges.push(format!("≠{}", project.divergent_changes));
    }
    if project.behind_main.unwrap_or(0) > 0 {
        badges.push(format!("↓{}", project.behind_main.unwrap()));
    }
    if project.fetch_error.is_some() {
        badges.push("fetch!".to_owned());
    }
    badges.join(" ")
}

fn verbose_context(project: &Project) -> String {
    let bookmark = if project.bookmarks.is_empty() {
        String::new()
    } else {
        format!(" [{}]", project.bookmarks)
    };
    if !project.description.is_empty() {
        format!("{}{}", project.description, bookmark)
    } else if project.empty {
        let mut parent = project.parent_ids.clone();
        if !project.parent_description.is_empty() {
            parent.push(' ');
            parent.push_str(&project.parent_description);
        }
        format!("empty after {parent}{bookmark}")
    } else {
        format!("(no description){bookmark}")
    }
}

fn verbose_badges(project: &Project) -> String {
    let mut badges = vec![];
    if project.local_changes > 0 {
        badges.push(format!("{} local", project.local_changes));
    }
    if project.conflict {
        badges.push("conflict".to_owned());
    }
    if project.divergent_changes > 0 {
        badges.push(format!("{} divergent", project.divergent_changes));
    }
    if project.behind_main.unwrap_or(0) > 0 {
        badges.push(format!("{} behind main", project.behind_main.unwrap()));
    }
    if project.fetch_error.is_some() {
        badges.push("fetch failed".to_owned());
    }
    if badges.is_empty() {
        String::new()
    } else {
        format!("  [{}]", badges.join(", "))
    }
}

fn format_compact_time(time: Option<DateTime<Local>>, now: DateTime<Local>) -> String {
    let Some(time) = time else {
        return "unknown".to_owned();
    };
    if time.date_naive() == now.date_naive() {
        time.format("%H:%M").to_string()
    } else if now.signed_duration_since(time).num_hours() < 7 * 24
        && now.signed_duration_since(time).num_seconds() >= 0
    {
        time.format("%a %H:%M").to_string()
    } else if time.year() == now.year() {
        time.format("%b %d").to_string()
    } else {
        time.format("%Y-%m-%d").to_string()
    }
}

fn ansi_width(text: &str) -> usize {
    let mut in_escape = false;
    text.chars()
        .filter(|character| {
            if *character == '\x1b' {
                in_escape = true;
                return true;
            }
            if in_escape {
                if *character == 'm' {
                    in_escape = false;
                }
                return true;
            }
            false
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_options_anywhere() {
        let options = parse_args([
            "workspace".to_owned(),
            "--no-color".to_owned(),
            "--verbose".to_owned(),
        ])
        .unwrap();
        assert_eq!(options.root, Some(PathBuf::from("workspace")));
        assert!(!options.color);
        assert!(options.fetch);
        assert!(options.verbose);
    }

    #[test]
    fn truncates_summary() {
        let mut project = Project::failed("repo".to_owned(), anyhow!("unused"));
        project.description = "x".repeat(60);
        assert_eq!(compact_summary(&project), "x".repeat(45) + "...");
    }

    #[test]
    fn renders_behind_main_and_fetch_failure_badges() {
        let mut project = Project::failed("repo".to_owned(), anyhow!("unused"));
        project.behind_main = Some(4);
        project.fetch_error = Some("offline".to_owned());
        assert_eq!(compact_badges(&project), "↓4 fetch!");
        assert_eq!(verbose_badges(&project), "  [4 behind main, fetch failed]");
    }

    #[test]
    fn disables_fetch() {
        let options = parse_args(["--no-fetch".to_owned()]).unwrap();
        assert!(!options.fetch);
    }
}
