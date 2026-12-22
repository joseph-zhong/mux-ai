use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "muxai",
    version,
    about = "Grid-dashboard TUI for parallel coding agents across git worktrees"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Create a worktree + tmux session running an agent command in it.
    New {
        /// Session name (also used as the worktree directory name). `.` and `:` are
        /// replaced with `-`, since tmux cannot address a session whose name has either.
        name: String,
        /// Branch to create for the worktree (defaults to the session name).
        #[arg(long)]
        branch: Option<String>,
        /// Repo to create the worktree in (defaults to the current git repo).
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Agent preset to run: `codex` (default), `claude`, or `agy`.
        #[arg(long)]
        agent: Option<String>,
        /// Command to run in the session (defaults to the agent preset's command).
        #[arg(trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// Grid dashboard of all sessions (default when run with no subcommand).
    Dashboard,
    /// Kill a session.
    Kill {
        name: String,
        /// Also remove its git worktree.
        #[arg(long)]
        remove_worktree: bool,
    },
    /// Disk (shared cache vs. reclaimable per-worktree build state) and memory usage.
    Status,
    /// Reclaim per-worktree build state, prune dead worktrees, drop stale sessions.
    Reset {
        /// Actually delete/prune; without this, reset prints what it would do.
        #[arg(long)]
        yes: bool,
    },
    /// Update muxai to the latest GitHub release (or reinstall from source).
    Update {
        /// Install a specific release tag (e.g. `v0.7.0`) instead of the latest release.
        #[arg(long, conflicts_with_all = ["from_source", "path"])]
        version: Option<String>,
        /// Build and install from GitHub main instead of downloading a prebuilt release.
        #[arg(long, conflicts_with = "path")]
        from_source: bool,
        /// Build and install from a local mux-ai git checkout.
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,
        /// Reinstall even when already at the target version or when the release is older.
        #[arg(long)]
        force: bool,
    },
}
