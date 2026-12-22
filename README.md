# mux-ai

[![ci](https://github.com/joseph-zhong/mux-ai/actions/workflows/ci.yml/badge.svg)](https://github.com/joseph-zhong/mux-ai/actions/workflows/ci.yml)

Grid-dashboard TUI for running several coding agents in parallel, each in its own git
worktree, on top of tmux. See [`DESIGN.md`](DESIGN.md) for the architecture and
[`ALTERNATIVES.md`](ALTERNATIVES.md) for why this exists instead of just using aoe /
Claude Squad / etc.

**No daemon, no server, no port.** Session state lives in the tmux server, not in the
`muxai` process — every invocation is a short-lived client. So there is nothing here to
expose and nothing here to authenticate. Reaching your agents from a phone is your
operating system's SSH over a WireGuard mesh, not a web UI behind a shared password:
see [`PHONE_ACCESS.md`](PHONE_ACCESS.md).

## Install

Runtime prerequisites either way: `tmux` and `git`. See
[Dependencies](#dependencies) below.

**Prebuilt binary.** The installer selects the universal macOS binary (Apple Silicon
and Intel) or the Linux binary for your architecture (x86-64 or ARM64). The Linux
binaries are built on Ubuntu 22.04 and require glibc 2.35 or newer.

```sh
curl -fsSL https://raw.githubusercontent.com/joseph-zhong/mux-ai/main/install.sh | sh
```

It drops `muxai` in `~/.local/bin` and prints a PATH hint if that directory isn't on
your `PATH`. Set `MUXAI_INSTALL_DIR` / `--install-dir` to choose another directory,
`MUXAI_VERSION` / `--version` to select a release tag, `--from-source` (or
`MUXAI_FROM_SOURCE=1`) to build from source via `cargo`, or `--force` to bypass the
downgrade/up-to-date guard. On Linux, pass `--from-source` if the latest release does
not yet publish a Linux archive.

The installer verifies the archive against its published SHA-256 checksum. For private
repositories, it can download through the GitHub CLI after `gh auth login`.

**From source.** Needs Rust stable via [rustup](https://rustup.rs):

```sh
make install                                                 # from a clone (installs to ~/.local/bin)
cargo install --git https://github.com/joseph-zhong/mux-ai   # from anywhere (installs to ~/.cargo/bin)
cargo build --release                                        # or just build it
```

**Updating.** Reinstall or upgrade the running `muxai` binary in place:

```sh
muxai update                 # latest GitHub release (verifies SHA-256)
muxai update --from-source   # build and install latest main via cargo
muxai update --path .        # build and install from a local checkout
```

**Verifying what you downloaded.** Every release asset is built by
`.github/workflows/release.yml` and carries a signed provenance attestation, so you can
confirm the binary came from this repo's workflow and not from someone else:

```sh
gh attestation verify muxai-v0.1.0-macos-universal.tar.gz --repo joseph-zhong/mux-ai
```

The `.sha256` published alongside it covers integrity; the attestation covers origin.

**If macOS refuses to open the binary.** Downloading the tarball in a browser tags it
with a quarantine flag, and these binaries are ad-hoc signed rather than notarized, so
Gatekeeper blocks them. The installer above avoids this entirely (`curl` doesn't set
the flag). If you did download by hand:

```sh
xattr -d com.apple.quarantine ./muxai
```

## Demo

Create sessions from inside a git repo:

```sh
muxai new demo -- 'echo hello from demo; sleep 300'   # worktree + tmux session
muxai new demo2                                        # a second one, running codex
muxai new demo3 --agent claude                         # a third, running claude

muxai                # opens the grid dashboard
# arrow keys: move selection    Enter: attach into the session
# C-\ (inside a session): back to dashboard   C-k: confirm kill
# n: new session (pick the agent, then name it)   k: kill selected   q: quit

muxai status         # disk (shared cache vs. reclaimable) + memory, across all sessions
muxai reset          # dry run — shows what it would reclaim
muxai reset --yes    # actually reclaims it
```

The dashboard can also be launched from any non-repository directory, including `/`.
There it shows live and muxai-recorded sessions across every repository muxai has
seen, without filling the dashboard with every stopped worktree. Press `a` to reveal
all Git-linked worktrees for explicit cleanup. Launching inside a repository keeps the
original repository-scoped all-worktree view.

Muxai remembers a repository when you launch the dashboard inside it or create a
session for it. From a global dashboard, `n` targets the selected worktree's repository;
when no repository is selectable, use `muxai new <name> --repo <path>` once.

## Agents

A session is just a command in a tmux pane, so any agent CLI works. Presets give the
ones you actually run a name, and tag the dashboard tile so a mixed grid stays readable:

| Preset | Runs |
|---|---|
| `codex` (default) | `codex` |
| `claude` | `claude` |
| `agy` | `agy` |

The dashboard's `n` asks which agent before it asks for a name, and only offers the ones
installed — so with a single agent on `PATH` it goes straight to the name, and with
several nothing silently defaults. `muxai new --agent <preset>` is the same choice from
the command line, and fails up front if that preset's CLI isn't installed.

An explicit `-- <command...>` still wins over the preset, and is tagged `custom`. Presets
live in [`src/agent.rs`](src/agent.rs); the fuller backend story — provider failover,
open-model and local rungs — is in
[`plans/investigation/local-agent-fallback.md`](plans/investigation/local-agent-fallback.md).

## Dev / local run

```sh
cargo run -- status          # iterate without installing
cargo run                    # dashboard
cargo build                  # debug build, faster compiles
```

Module layout: `tmux.rs` (dedicated-socket tmux wrapper), `worktree.rs` (git worktree
lifecycle), `agent.rs` (agent presets), `session_store.rs` (JSON state file),
`stats.rs` (disk/memory accounting),
`ui/dashboard.rs` (the ratatui grid), `main.rs` (CLI dispatch + `create_session`, shared
by `muxai new` and the dashboard's `n` key). No daemon — every invocation is a fresh
process that shells out to `tmux`/`git` and reads/writes the store.

## Dependencies

- **tmux** — developed against 3.7b; anything reasonably recent should work.
- **git** ≥ 2.5 (worktree support).
- **Rust** stable, via [rustup](https://rustup.rs) — only to build from source; the
  prebuilt binary needs no toolchain. No MSRV pinned yet.
- Crate dependencies (ratatui, crossterm, clap, sysinfo, serde, chrono, dirs) are
  pulled by Cargo — nothing else to install manually.
- **Supported platforms** — macOS (Apple Silicon and Intel) and Linux (x86-64 and
  ARM64).

## Known gotchas & trade-offs

- **Own tmux socket.** Every mux-ai session runs on `tmux -L muxai`, isolated from your
  normal tmux server — they won't show up in a plain `tmux ls` and your `~/.tmux.conf`
  is untouched. This is deliberate: it's what lets us reserve unprefixed `C-\` to
  detach and `C-k` to request a confirmed kill without clobbering your own tmux
  keybindings. To nuke everything mux-ai owns:
  `tmux -L muxai kill-server` (kills the sessions) and remove
  `~/.local/state/muxai/sessions.json` (drops the bookkeeping).
- **Grid is polled, not streamed.** Each cell redraws from `tmux capture-pane` every
  ~300ms rather than a true live PTY feed, so there's a few hundred ms of lag. Fine for
  "is this agent stuck or working," not frame-accurate. Real fix tracked in
  [`FUTURE.md`](FUTURE.md) (item 1).
- **Needs a real terminal.** The dashboard requires an actual TTY; run it from a
  non-interactive shell/pipe and it fails fast with a clean error instead of hanging or
  corrupting terminal state (raw mode is only entered after that check succeeds).
- **Memory budget is hardcoded** (32GB default in `stats::DEFAULT_MEMORY_BUDGET_BYTES`)
  — not yet config-driven. See [`FUTURE.md`](FUTURE.md) (item 6).
- **`reset` is conservative by design.** It only ever deletes known per-worktree build
  dirs (`target/`, `node_modules/`, `.venv/`, `dist/`, `.next/`, `__pycache__/`) and
  never touches shared global caches (uv/cargo/pnpm) — see `DESIGN.md`'s
  "global-buck-clone" table for why that split matters. It won't reclaim anything
  outside that list, even if it's large.
- **No execution sandboxing.** Worktrees isolate source state, not what a command run
  inside one can do — there's no seatbelt/container boundary yet. Don't point an agent
  in full-auto mode at a worktree doing anything you wouldn't run unsandboxed today.
  Docker is intentionally not the answer here (no Metal/GPU passthrough on macOS, and
  it competes with unified memory reserved for local inference) — see `DESIGN.md`.

## Future work

See [`FUTURE.md`](FUTURE.md) — live control-mode streaming, a sandboxed/remote runner,
merged-branch-aware `reset`, cache-env auto-injection on session creation, a config
file, multi-repo dashboard filtering, and open-model agent presets. Not yet filed as
GitHub issues.

## CI

`.github/workflows/ci.yml` runs on every pull request and every push to `main`:
`cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, a release build, and a
smoke test that the built binary starts on macOS and on Linux x86-64 and ARM64.

Actions are pinned to commit SHAs rather than tags, since both workflows can write to
the repo and one publishes binaries people download. Dependabot moves those pins, and
the crate dependencies, on a monthly schedule.

## Releasing

Releases are cut by tag. `.github/workflows/release.yml` builds a universal macOS
binary and native Linux binaries for x86-64 and ARM64. Once all builds pass, the
workflow publishes their tarballs and SHA-256 checksums in one GitHub Release. The
tag must match the `version` in `Cargo.toml`.

```sh
# 1. update the version in Cargo.toml and Cargo.lock, then merge the PR

# 2. tag the merged commit — after the PR is merged, not before, or the tag lands
#    on a commit the workflow does not exist on yet
git checkout main && git pull
git tag v0.2.0 && git push origin v0.2.0

# 3. watch it, then check the assets landed. `gh run watch` needs an explicit run id
#    when stdin is not a TTY, so resolve it first.
gh run watch "$(gh run list --repo joseph-zhong/mux-ai --limit 1 --json databaseId --jq '.[0].databaseId')" --exit-status
gh release view v0.2.0 --repo joseph-zhong/mux-ai
```

`workflow_dispatch` also takes a tag, for re-running a build without re-tagging.

## License

MIT — see [`LICENSE`](LICENSE).
