use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::session_store::worktree_root;

fn git(repo_root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root);
    cmd
}

fn run_ok(cmd: &mut Command) -> Result<String> {
    let out = cmd.output()?;
    if !out.status.success() {
        bail!(
            "{:?} failed: {}",
            cmd,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// The *main* worktree's root, even when called from inside a linked worktree.
/// `--show-toplevel` returns the linked worktree there, which would make muxai nest
/// a `.muxai/worktrees` tree inside a worktree and hide the repo's real sessions.
pub fn find_repo_root(start: &Path) -> Result<PathBuf> {
    find_repo_root_if_any(start)?
        .with_context(|| format!("{} is not inside a git repository", start.display()))
}

/// The main worktree root when `start` belongs to a repository, or `None` for an
/// ordinary directory. Failures to execute Git are still surfaced.
pub fn find_repo_root_if_any(start: &Path) -> Result<Option<PathBuf>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(start)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .context("running git rev-parse")?;
    if !out.status.success() {
        return Ok(None);
    }
    // <root>/.git -> <root>
    let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim().to_string());
    Ok(Some(common.parent().unwrap_or(&common).to_path_buf()))
}

pub struct Worktree {
    pub name: String,
    pub path: PathBuf,
}

fn list_under(repo_root: &Path, root: &Path) -> Result<Vec<Worktree>> {
    let out = run_ok(git(repo_root).args(["worktree", "list", "--porcelain"]))?;
    let mut found = Vec::new();
    let mut path: Option<PathBuf> = None;
    // Porcelain emits one blank-line-terminated block per worktree.
    for line in out.lines().chain(std::iter::once("")) {
        if let Some(rest) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(rest));
        } else if line.is_empty() {
            if let Some(p) = path.take() {
                if let Ok(name) = p.strip_prefix(root) {
                    if !name.as_os_str().is_empty() {
                        found.push(Worktree {
                            name: name.to_string_lossy().into_owned(),
                            path: p,
                        });
                    }
                }
            }
        }
    }
    Ok(found)
}

/// The worktrees git actually knows about under `<repo>/.muxai/worktrees`. This is the
/// durable record of a session's work — it survives the agent exiting, the tmux server
/// restarting, and the session store losing its row.
pub fn list(repo_root: &Path) -> Result<Vec<Worktree>> {
    list_under(repo_root, &worktree_root(repo_root))
}

/// Every active linked worktree Git knows about, regardless of where it was created.
/// The main checkout and worktrees already staged for background removal are excluded.
pub fn list_all(repo_root: &Path) -> Result<Vec<Worktree>> {
    let out = run_ok(git(repo_root).args(["worktree", "list", "--porcelain"]))?;
    let managed_root = worktree_root(repo_root);
    let trash = trash_root(repo_root);
    let mut found = Vec::new();
    let mut path: Option<PathBuf> = None;
    for line in out.lines().chain(std::iter::once("")) {
        if let Some(rest) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(rest));
        } else if line.is_empty() {
            if let Some(path) = path.take() {
                if path == repo_root || path.starts_with(&trash) {
                    continue;
                }
                let name = path
                    .strip_prefix(&managed_root)
                    .ok()
                    .filter(|name| !name.as_os_str().is_empty())
                    .map(|name| name.to_string_lossy().into_owned())
                    .or_else(|| {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    });
                if let Some(name) = name {
                    found.push(Worktree { name, path });
                }
            }
        }
    }
    Ok(found)
}

#[derive(Debug, PartialEq, Eq)]
pub enum StageOutcome {
    /// Moved into `<repo>/.muxai/trash` so recursive deletion can happen in the background.
    Staged(PathBuf),
    /// Removed immediately (for example, a missing/prunable worktree whose directory is
    /// already gone, or a worktree Git could not move into `.muxai/trash`).
    Removed,
}

fn trash_root(repo_root: &Path) -> PathBuf {
    repo_root.join(".muxai/trash")
}

fn is_registered(repo_root: &Path, path: &Path) -> Result<bool> {
    let out = run_ok(git(repo_root).args(["worktree", "list", "--porcelain"]))?;
    Ok(out
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|registered| Path::new(registered) == path))
}

fn repair(repo_root: &Path) -> Result<()> {
    run_ok(git(repo_root).args(["worktree", "repair"]))?;
    Ok(())
}

fn move_worktree(repo_root: &Path, from: &Path, to: &Path) -> Result<()> {
    // Pass `--force` twice so locked worktrees (e.g. left behind by Claude Code) can
    // still be moved once the user has confirmed removal.
    run_ok(git(repo_root).args([
        "worktree",
        "move",
        "--force",
        "--force",
        &from.to_string_lossy(),
        &to.to_string_lossy(),
    ]))?;
    Ok(())
}

fn remove_worktree(repo_root: &Path, path: &Path) -> Result<()> {
    // Pass `--force` twice so dirty, missing, and locked worktrees all unregister cleanly.
    run_ok(git(repo_root).args([
        "worktree",
        "remove",
        "--force",
        "--force",
        &path.to_string_lossy(),
    ]))?;
    Ok(())
}

/// Moves a worktree out of the dashboard with a same-filesystem rename. The expensive
/// recursive deletion can then happen in the background. Git continues to register the
/// staged path, making interrupted cleanup discoverable on the next dashboard launch.
///
/// Missing worktrees (deleted externally or left behind after a repo move) have nothing
/// on disk to stage and are unregistered immediately. Worktrees whose `.git` backlink is
/// stale are repaired before retrying; worktrees Git still cannot move (e.g. cross-device
/// or containing submodules) fall back to direct removal.
pub fn stage_remove(repo_root: &Path, path: &Path) -> Result<StageOutcome> {
    if path == repo_root {
        bail!("refusing to remove main worktree {}", repo_root.display());
    }
    let root = worktree_root(repo_root);
    if path == root {
        bail!("refusing to remove worktree root {}", root.display());
    }
    if path.symlink_metadata().is_err() {
        if is_registered(repo_root, path)? {
            remove_registered(repo_root, path)?;
        }
        return Ok(StageOutcome::Removed);
    }

    let name = path
        .strip_prefix(&root)
        .ok()
        .filter(|name| !name.as_os_str().is_empty())
        .map(PathBuf::from)
        .or_else(|| path.file_name().map(PathBuf::from))
        .with_context(|| format!("could not name worktree {}", path.display()))?;
    let trash = trash_root(repo_root);
    let staged = trash.join(name);
    if staged.exists() {
        bail!(
            "cleanup is already pending at {}; retry after it finishes",
            staged.display()
        );
    }
    if let Some(parent) = staged.parent() {
        fs::create_dir_all(parent)?;
    }

    if move_worktree(repo_root, path, &staged).is_ok() {
        return Ok(StageOutcome::Staged(staged));
    }

    // Moving the main repo leaves linked worktrees with a stale `.git` backlink, which
    // makes `git worktree move` fail validation. Repair and retry before falling back.
    if repair(repo_root).is_ok() && move_worktree(repo_root, path, &staged).is_ok() {
        return Ok(StageOutcome::Staged(staged));
    }

    // Some valid worktrees cannot be moved into `.muxai/trash` (for example, cross-device
    // moves or worktrees with submodules). Remove them in place instead.
    remove_worktree(repo_root, path)?;
    Ok(StageOutcome::Removed)
}

/// Staged removals are a durable cleanup queue. They are outside the dashboard's
/// worktree root but remain registered with Git until deletion completes.
pub fn pending_removals(repo_root: &Path) -> Result<Vec<Worktree>> {
    list_under(repo_root, &trash_root(repo_root))
}

/// Ensures .muxai/ (our worktrees + scratch space) is git-ignored in the host repo.
fn ensure_gitignored(repo_root: &Path) -> Result<()> {
    let gitignore = repo_root.join(".gitignore");
    let entry = ".muxai/";
    let existing = fs::read_to_string(&gitignore).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == entry) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(entry);
    updated.push('\n');
    fs::write(&gitignore, updated).with_context(|| format!("writing {}", gitignore.display()))?;
    Ok(())
}

pub fn branch_exists(repo_root: &Path, branch: &str) -> Result<bool> {
    let reference = format!("refs/heads/{branch}");
    let status = git(repo_root)
        .args(["show-ref", "--verify", "--quiet", &reference])
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("git show-ref failed for branch '{branch}'"),
    }
}

/// Creates `<repo_root>/.muxai/worktrees/<name>`, reattaching `branch` when it already
/// exists and creating it otherwise.
pub fn create(repo_root: &Path, name: &str, branch: &str) -> Result<PathBuf> {
    ensure_gitignored(repo_root)?;
    let path = worktree_root(repo_root).join(name);
    if path.exists() {
        bail!("worktree path {} already exists", path.display());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if branch_exists(repo_root, branch)? {
        run_ok(git(repo_root).args(["worktree", "add", &path.to_string_lossy(), branch]))?;
    } else {
        run_ok(git(repo_root).args(["worktree", "add", "-b", branch, &path.to_string_lossy()]))?;
    }
    Ok(path)
}

pub fn remove(repo_root: &Path, path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok() || is_registered(repo_root, path)? {
        remove_registered(repo_root, path)?;
    }
    Ok(())
}

/// Removes a path known to be registered even if it is locked, its directory is already
/// gone, or its `.git` backlink is stale after moving the main repository.
pub fn remove_registered(repo_root: &Path, path: &Path) -> Result<()> {
    match remove_worktree(repo_root, path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            if path.symlink_metadata().is_ok() && repair(repo_root).is_ok() {
                remove_worktree(repo_root, path)
            } else {
                Err(first_err)
            }
        }
    }
}

pub fn prune(repo_root: &Path) -> Result<()> {
    run_ok(git(repo_root).args(["worktree", "prune"]))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TMP_REPO: AtomicU64 = AtomicU64::new(0);

    fn tmp_repo() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "muxai-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_TMP_REPO.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&dir).unwrap();
        // macOS temp_dir is a symlink; canonicalize so it matches git's absolute output.
        let dir = dir.canonicalize().unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "t"],
            vec!["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            assert!(git(&dir).args(&args).status().unwrap().success());
        }
        dir
    }

    #[test]
    fn lists_muxai_worktrees_and_resolves_main_root_from_inside_one() {
        let repo = tmp_repo();
        let alpha = create(&repo, "alpha", "alpha").unwrap();
        create(&repo, "beta", "beta").unwrap();
        create(&repo, "team/gamma", "team/gamma").unwrap();
        assert!(git(&repo)
            .args(["branch", "orphaned"])
            .status()
            .unwrap()
            .success());
        create(&repo, "orphaned", "orphaned").unwrap();
        // A worktree outside .muxai/worktrees may have been created by Codex or
        // another tool. It is hidden from the managed-only list but visible globally.
        let outside = repo.with_extension("external-worktree");
        run_ok(git(&repo).args([
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            &outside.to_string_lossy(),
        ]))
        .unwrap();

        let mut names: Vec<String> = list(&repo).unwrap().into_iter().map(|w| w.name).collect();
        names.sort();
        assert_eq!(names, vec!["alpha", "beta", "orphaned", "team/gamma"]);

        let mut all_names: Vec<String> = list_all(&repo)
            .unwrap()
            .into_iter()
            .map(|w| w.name)
            .collect();
        all_names.sort();
        let mut expected = vec![
            "alpha".to_string(),
            "beta".to_string(),
            "orphaned".to_string(),
            "team/gamma".to_string(),
            outside.file_name().unwrap().to_string_lossy().into_owned(),
        ];
        expected.sort();
        assert_eq!(all_names, expected);

        // The bug this guards: from inside a linked worktree, --show-toplevel returns
        // the worktree itself, so the dashboard would look for sessions in the wrong place.
        assert_eq!(find_repo_root(&alpha).unwrap(), repo);

        remove_registered(&repo, &outside).unwrap();
        fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn stages_removal_outside_the_dashboard_then_cleans_it_up() {
        let repo = tmp_repo();
        let active = create(&repo, "team/alpha", "team/alpha").unwrap();

        let StageOutcome::Staged(staged) = stage_remove(&repo, &active).unwrap() else {
            panic!("expected existing worktree to be staged");
        };

        assert!(!active.exists());
        assert!(staged.exists());
        assert!(list(&repo).unwrap().is_empty());
        let pending = pending_removals(&repo).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].name, "team/alpha");
        assert_eq!(pending[0].path, staged);

        remove_registered(&repo, &staged).unwrap();
        assert!(!staged.exists());
        assert!(pending_removals(&repo).unwrap().is_empty());

        fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn stages_an_external_worktree_for_the_same_background_cleanup() {
        let repo = tmp_repo();
        let external = repo.with_extension("external-worktree");
        run_ok(git(&repo).args([
            "worktree",
            "add",
            "-q",
            "-b",
            "external",
            &external.to_string_lossy(),
        ]))
        .unwrap();

        let StageOutcome::Staged(staged) = stage_remove(&repo, &external).unwrap() else {
            panic!("expected external worktree to be staged");
        };

        assert!(!external.exists());
        assert!(staged.exists());
        assert!(list_all(&repo).unwrap().is_empty());
        remove_registered(&repo, &staged).unwrap();
        assert!(!staged.exists());

        fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn staging_failure_leaves_the_active_worktree_in_place() {
        let repo = tmp_repo();
        let active = create(&repo, "alpha", "alpha").unwrap();
        let collision = trash_root(&repo).join("alpha");
        fs::create_dir_all(&collision).unwrap();

        assert!(stage_remove(&repo, &active).is_err());
        assert!(active.exists());
        assert_eq!(list(&repo).unwrap().len(), 1);

        fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn stages_and_removes_a_locked_worktree() {
        let repo = tmp_repo();
        let locked = repo.with_extension("locked-worktree");
        run_ok(git(&repo).args([
            "worktree",
            "add",
            "-q",
            "-b",
            "locked-branch",
            &locked.to_string_lossy(),
        ]))
        .unwrap();
        run_ok(git(&repo).args([
            "worktree",
            "lock",
            "--reason",
            "claude session",
            &locked.to_string_lossy(),
        ]))
        .unwrap();

        let StageOutcome::Staged(staged) = stage_remove(&repo, &locked).unwrap() else {
            panic!("expected existing locked worktree to be staged");
        };
        assert!(!locked.exists());
        assert!(staged.exists());
        assert!(list_all(&repo).unwrap().is_empty());

        remove_registered(&repo, &staged).unwrap();
        assert!(!staged.exists());
        assert!(pending_removals(&repo).unwrap().is_empty());

        fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn removes_missing_unlocked_and_locked_worktrees_immediately() {
        let repo = tmp_repo();
        let unlocked = repo.with_extension("missing-unlocked");
        let locked = repo.with_extension("missing-locked");
        for (branch, path) in [("u", &unlocked), ("l", &locked)] {
            run_ok(git(&repo).args([
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                &path.to_string_lossy(),
            ]))
            .unwrap();
        }
        run_ok(git(&repo).args([
            "worktree",
            "lock",
            "--reason",
            "claude session",
            &locked.to_string_lossy(),
        ]))
        .unwrap();
        fs::remove_dir_all(&unlocked).unwrap();
        fs::remove_dir_all(&locked).unwrap();

        assert_eq!(
            stage_remove(&repo, &unlocked).unwrap(),
            StageOutcome::Removed
        );
        assert_eq!(stage_remove(&repo, &locked).unwrap(), StageOutcome::Removed);
        assert!(list_all(&repo).unwrap().is_empty());
        assert!(pending_removals(&repo).unwrap().is_empty());

        fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn repairs_and_stages_a_worktree_after_moving_the_main_repo() {
        let old_repo = tmp_repo();
        let external = old_repo.with_extension("external-moved");
        run_ok(git(&old_repo).args([
            "worktree",
            "add",
            "-q",
            "-b",
            "moved-branch",
            &external.to_string_lossy(),
        ]))
        .unwrap();

        let new_repo = old_repo.with_extension("relocated-repo");
        fs::rename(&old_repo, &new_repo).unwrap();

        let StageOutcome::Staged(staged) = stage_remove(&new_repo, &external).unwrap() else {
            panic!("expected repaired worktree to be staged");
        };
        assert!(!external.exists());
        assert!(staged.exists());
        assert!(list_all(&new_repo).unwrap().is_empty());

        remove_registered(&new_repo, &staged).unwrap();
        assert!(!staged.exists());
        assert!(pending_removals(&new_repo).unwrap().is_empty());

        fs::remove_dir_all(&new_repo).unwrap();
    }

    #[test]
    fn removes_an_unregistered_missing_worktree_as_a_noop() {
        let repo = tmp_repo();
        let ghost = worktree_root(&repo).join("already-gone");

        assert_eq!(stage_remove(&repo, &ghost).unwrap(), StageOutcome::Removed);

        fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn cli_remove_unregisters_missing_and_locked_worktrees() {
        let repo = tmp_repo();
        let gone_locked = create(&repo, "gone-locked", "gone-locked").unwrap();
        run_ok(git(&repo).args([
            "worktree",
            "lock",
            "--reason",
            "stale lock",
            &gone_locked.to_string_lossy(),
        ]))
        .unwrap();
        fs::remove_dir_all(&gone_locked).unwrap();

        remove(&repo, &gone_locked).unwrap();
        assert!(list_all(&repo).unwrap().is_empty());

        fs::remove_dir_all(&repo).unwrap();
    }
}
