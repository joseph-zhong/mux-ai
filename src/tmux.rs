use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// mux-ai runs its own tmux server on a dedicated socket, isolated from the user's
/// normal tmux config and sessions. This is what lets us reserve unprefixed control
/// keys server-wide without touching ~/.tmux.conf.
const SOCKET: &str = "muxai";
const DETACH_KEY: &str = "C-\\";
const KILL_KEY: &str = "C-k";
const KILL_REQUEST_OPTION: &str = "@muxai-kill-requested";
const OWNER_OPTION: &str = "@muxai-owner";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerLease {
    pub id: String,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowState {
    pub width: u16,
    pub height: u16,
    pub attached: bool,
    pub owner: Option<OwnerLease>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AttachOutcome {
    Detached,
    KillRequested,
}

pub struct LiveSession {
    pub name: String,
    pub session_path: PathBuf,
    pub pane_path: PathBuf,
}

fn tmux() -> Command {
    tmux_on(SOCKET)
}

fn tmux_on(socket: &str) -> Command {
    let mut cmd = Command::new("tmux");
    cmd.args(["-L", socket]);
    cmd
}

fn run_ok(cmd: &mut Command) -> Result<String> {
    let out = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    if !out.status.success() {
        bail!(
            "{:?} failed: {}",
            cmd,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Every command shells out to tmux, and the failures are deliberately swallowed
/// throughout (a dead server is normal). Without this check a machine with no tmux
/// installed gets an empty dashboard, or a bare `No such file or directory (os error 2)`
/// from `muxai new`, neither of which names tmux.
pub fn ensure_available() -> Result<()> {
    match Command::new("tmux").arg("-V").output() {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "tmux is not installed or not on PATH — muxai runs every agent session inside it.\n  \
             macOS:  brew install tmux\n  \
             Debian: sudo apt install tmux"
        ),
        Err(e) => Err(e).context("running tmux -V"),
    }
}

/// Best-effort: starts the dedicated server and applies our keybind. tmux's
/// `exit-empty` default means a server with zero sessions can exit right back out
/// before the next command reaches it, so failures here are not fatal — `new_session`
/// re-applies the bind right after creating a session, which does keep the server up.
pub fn ensure_server() -> Result<()> {
    let _ = tmux().args(["start-server"]).output();
    let _ = bind_reserved_keys();
    let _ = configure_status_bar();
    let _ = configure_mouse();
    let _ = configure_clipboard();
    let _ = configure_window_sizing();
    Ok(())
}

/// -n binds with no prefix key. C-\ detaches; C-k asks the dashboard to run its
/// existing confirmed kill flow by marking the current session before detaching.
fn bind_reserved_keys() -> Result<()> {
    run_ok(tmux().args(["bind-key", "-n", DETACH_KEY, "detach-client"]))?;
    run_ok(tmux().args([
        "bind-key",
        "-n",
        KILL_KEY,
        "set-option",
        KILL_REQUEST_OPTION,
        "1",
        "\\;",
        "detach-client",
    ]))?;
    Ok(())
}

fn clear_kill_request(name: &str) -> Result<()> {
    run_ok(tmux().args(["set-option", "-u", "-t", name, KILL_REQUEST_OPTION]))?;
    Ok(())
}

fn take_kill_request(name: &str) -> Result<bool> {
    let out = tmux()
        .args(["show-options", "-v", "-t", name, KILL_REQUEST_OPTION])
        .output()?;
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != "1" {
        return Ok(false);
    }
    clear_kill_request(name)?;
    Ok(true)
}

/// Once attached, a session owns the whole screen and our dashboard's own
/// command bar can't render there — so the "how do I get back" hint has to
/// live in tmux's own status line instead, which stays on screen no matter
/// which pane is attached.
fn configure_status_bar() -> Result<()> {
    // status-left-length defaults to 10, which truncates our shortcuts before the
    // session name even starts rendering.
    run_ok(tmux().args(["set-option", "-g", "status-left-length", "80"]))?;
    run_ok(tmux().args([
        "set-option",
        "-g",
        "status-left",
        " ctrl-\\ dashboard  ctrl-k kill  [#S] ",
    ]))?;
    Ok(())
}

/// Full-screen agents own their viewport and ask the terminal for mouse events. Keep
/// their redraws in the alternate screen and pass wheel events through to them; for
/// ordinary shells, retain tmux's copy-mode scrolling fallback.
fn configure_mouse() -> Result<()> {
    run_ok(tmux().args(["set-option", "-g", "alternate-screen", "on"]))?;
    run_ok(tmux().args(["set-option", "-g", "mouse", "on"]))?;
    for (event, direction) in [
        ("WheelUpPane", "scroll-up"),
        ("WheelDownPane", "scroll-down"),
    ] {
        let fallback = format!("select-pane -t = ; copy-mode -e ; send-keys -X -N 5 {direction}");
        run_ok(tmux().args([
            "bind-key",
            "-T",
            "root",
            event,
            "if-shell",
            "-F",
            "#{mouse_any_flag}",
            "send-keys -M",
            &fallback,
        ]))?;
    }
    // A trackpad can report slight horizontal motion as mouse buttons 6/7. Codex
    // scrolls only vertically, and a leaked SGR packet starts with Escape — which
    // interrupts its active turn. Consume horizontal wheel events in tmux while
    // continuing to forward vertical wheel events above.
    for event in ["MouseDown6Pane", "MouseDown7Pane"] {
        run_ok(tmux().args(["bind-key", "-T", "root", event, "select-pane", "-t", "="]))?;
    }
    Ok(())
}

/// Let full-screen agents copy to the outer terminal via OSC 52. tmux defaults
/// `set-clipboard` to `external`, which exports only tmux copy-mode and drops
/// OSC 52 emitted by pane apps; `allow-passthrough` (tmux 3.3+) also forwards
/// DCS-wrapped sequences.
fn configure_clipboard() -> Result<()> {
    configure_clipboard_on(SOCKET)
}

fn configure_clipboard_on(socket: &str) -> Result<()> {
    run_ok(tmux_on(socket).args(["set-option", "-s", "set-clipboard", "on"]))?;
    // `allow-passthrough` was added in tmux 3.3; ignore on older versions.
    let _ = tmux_on(socket)
        .args(["set-option", "-gw", "allow-passthrough", "on"])
        .output();
    Ok(())
}

/// Dashboard tiles are much narrower than a real terminal. Re-wrapping a session's
/// 80-column output into a 44-column tile is what shreds the text, so instead we size
/// each window to its tile and let the agent inside wrap its own output correctly.
/// Keep global `window-size` at `latest` (tmux 3.3a crashes the server on
/// `new-session -d` when global `window-size` is `manual`) and flip each tile window
/// to `manual` per-window inside `resize_window`.
///
/// The hooks hand sizing back to `window-size latest` per window whenever a client
/// attaches, resizes, or becomes active — instead of `resize-window -A`, which sized to
/// the *largest* attached client (overflowing smaller Ghostty/laptop windows with
/// `window_bigger=1`) and re-locked `window-size` to `manual`. They only fire when a
/// client exists, so detached tile sizing is untouched.
fn configure_window_sizing() -> Result<()> {
    configure_window_sizing_on(SOCKET)
}

fn configure_window_sizing_on(socket: &str) -> Result<()> {
    run_ok(tmux_on(socket).args(["set-option", "-g", "window-size", "latest"]))?;
    for hook in ["client-attached", "client-resized"] {
        run_ok(tmux_on(socket).args(["set-hook", "-g", hook, "set-option -w window-size latest"]))?;
    }
    // `client-focus-in` (tmux 3.2+) and `client-active` (tmux 3.3+) recover if an older
    // dashboard left an attached window in `manual`; ignore on older tmux versions.
    for hook in ["client-active", "client-focus-in"] {
        let _ = tmux_on(socket)
            .args(["set-hook", "-g", hook, "set-option -w window-size latest"])
            .output();
    }
    // Also heal any already-attached windows left stuck in `manual` on a running server.
    if let Ok(live) = window_sizes_on(socket) {
        for (name, window) in live {
            if window.attached {
                let _ = follow_client_on(socket, &name);
            }
        }
    }
    Ok(())
}

/// tmux target specs split on `:` (window) and `.` (pane), so a session whose name
/// contains either can never be addressed by name — not even with the `=` exact-match
/// prefix, which is applied after the split. tmux accepts such a name at creation and
/// only fails later, on every attach and kill, so names are normalised up front.
pub fn sanitize_name(name: &str) -> String {
    name.replace(['.', ':'], "-")
}

/// Hand a window's sizing back to whoever attaches to it. `resize_window` leaves
/// `window-size` at `manual`, which outlives the attach.
pub fn follow_client(name: &str) -> Result<()> {
    follow_client_on(SOCKET, name)
}

fn follow_client_on(socket: &str, name: &str) -> Result<()> {
    run_ok(tmux_on(socket).args(["set-option", "-w", "-t", name, "window-size", "latest"]))?;
    Ok(())
}

pub fn resize_window(name: &str, width: u16, height: u16) -> Result<()> {
    resize_window_on(SOCKET, name, width, height)
}

fn tmux_quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        if matches!(ch, '\\' | '"' | '$') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Atomically resize a session's window only while zero clients are attached. Checking
/// `#{session_attached}` inside tmux's own command queue closes the race where a
/// background dashboard polls `attached=0`, a client attaches, and the stale poll then
/// shrinks the live client back down to tile size.
fn resize_window_on(socket: &str, name: &str, width: u16, height: u16) -> Result<()> {
    let target = tmux_quote(name);
    let body = format!(
        "set-option -w -t {target} window-size manual ; resize-window -t {target} -x {width} -y {height}"
    );
    run_ok(tmux_on(socket).args([
        "if-shell",
        "-t",
        name,
        "-F",
        "#{==:#{session_attached},0}",
        &body,
    ]))?;
    Ok(())
}

pub fn new_session(name: &str, cwd: &Path, command: &str) -> Result<()> {
    let pane_cwd = format!("MUXAI_CWD={}", cwd.to_string_lossy());
    run_ok(
        tmux()
            .args([
                "new-session",
                "-d",
                "-s",
                name,
                "-c",
                &cwd.to_string_lossy(),
                "-e",
                &pane_cwd,
            ])
            // tmux's server keeps the PWD from the process that first started it. If
            // that directory is later deleted, tmux 3.7 can ignore `-c` for the pane
            // even though `session_path` reports the requested directory. An explicit
            // shell `cd` repairs the process cwd before the interactive shell starts.
            .arg(r#"cd -- "$MUXAI_CWD" && exec "$SHELL""#),
    )?;
    let started = (|| {
        wait_for_pane_path(name, cwd)?;

        // The server is now guaranteed to have a live session, so these are guaranteed
        // to target it. UI configuration is best-effort: a failed keybind or hook must
        // not destroy a usable shell or strand it in a deleted worktree.
        let _ = bind_reserved_keys();
        let _ = configure_status_bar();
        let _ = configure_mouse();
        let _ = configure_clipboard();
        let _ = configure_window_sizing();

        // Run the agent inside the pane's interactive shell instead of replacing the
        // shell with it. If the agent exits during startup, the pane stays usable and
        // preserves the error at a prompt rather than disappearing without evidence.
        run_ok(tmux().args(["send-keys", "-t", name, "-l", command]))?;
        run_ok(tmux().args(["send-keys", "-t", name, "Enter"]))?;
        Ok(())
    })();
    if let Err(e) = started {
        let _ = kill_session(name);
        return Err(e);
    }
    Ok(())
}

fn wait_for_pane_path(name: &str, cwd: &Path) -> Result<()> {
    let mut actual = None;
    for _ in 0..100 {
        if let Some(session) = list_sessions()?
            .into_iter()
            .find(|session| session.name == name)
        {
            if session.pane_path == cwd && session.pane_path.exists() {
                return Ok(());
            }
            actual = Some(session.pane_path);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    bail!(
        "tmux pane '{name}' started in {}, not {}",
        actual.as_deref().map_or_else(
            || "an unknown directory".to_string(),
            |path| path.display().to_string()
        ),
        cwd.display()
    )
}

/// Live sessions plus both tmux's configured session directory and the active pane's
/// actual directory. They can differ when a shell changes directory, and the latter
/// can become invalid if its directory is deleted underneath it.
pub fn list_sessions() -> Result<Vec<LiveSession>> {
    let out = tmux()
        .args([
            "list-sessions",
            "-F",
            "#{session_name}\t#{session_path}\t#{pane_current_path}",
        ])
        .output()?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    Ok(parse_sessions(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_sessions(out: &str) -> Vec<LiveSession> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            Some(LiveSession {
                name: fields.next()?.to_string(),
                session_path: PathBuf::from(fields.next()?),
                pane_path: PathBuf::from(fields.next()?),
            })
        })
        .collect()
}

/// Every session's actual window size, attach state, and dashboard sizing lease. The
/// dashboard measures live state rather than trusting what it last pushed, so a session
/// snaps back after an external attach detaches, while the `@muxai-owner` lease keeps
/// multiple open dashboards from fighting over the same window.
pub fn window_sizes() -> Result<HashMap<String, WindowState>> {
    window_sizes_on(SOCKET)
}

fn window_sizes_on(socket: &str) -> Result<HashMap<String, WindowState>> {
    let format = format!(
        "#{{session_name}}\t#{{window_width}}\t#{{window_height}}\t#{{session_attached}}\t#{{{OWNER_OPTION}}}"
    );
    let out = tmux_on(socket)
        .args(["list-sessions", "-F", &format])
        .output()?;
    if !out.status.success() {
        return Ok(HashMap::new());
    }
    Ok(parse_window_sizes(&String::from_utf8_lossy(&out.stdout)))
}

pub fn set_window_owner(name: &str, id: &str, updated_at: u64) -> Result<()> {
    set_window_owner_on(SOCKET, name, id, updated_at)
}

fn set_window_owner_on(socket: &str, name: &str, id: &str, updated_at: u64) -> Result<()> {
    let value = format!("{id}:{updated_at}");
    run_ok(tmux_on(socket).args(["set-option", "-t", name, OWNER_OPTION, &value]))?;
    Ok(())
}

pub fn clear_window_owner(name: &str) -> Result<()> {
    clear_window_owner_on(SOCKET, name)
}

fn clear_window_owner_on(socket: &str, name: &str) -> Result<()> {
    run_ok(tmux_on(socket).args(["set-option", "-u", "-t", name, OWNER_OPTION]))?;
    Ok(())
}

fn parse_owner_lease(raw: &str) -> Option<OwnerLease> {
    let (id, ts) = raw.rsplit_once(':')?;
    if id.is_empty() {
        return None;
    }
    Some(OwnerLease {
        id: id.to_string(),
        updated_at: ts.parse().ok()?,
    })
}

fn parse_window_sizes(out: &str) -> HashMap<String, WindowState> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let name = f.next()?.to_string();
            let width = f.next()?.parse().ok()?;
            let height = f.next()?.parse().ok()?;
            let attached = f.next()? != "0";
            let owner = f.next().and_then(parse_owner_lease);
            Some((
                name,
                WindowState {
                    width,
                    height,
                    attached,
                    owner,
                },
            ))
        })
        .collect()
}

/// Live tail of a session's pane, most recent `lines` rows.
pub fn capture_pane(name: &str, lines: u16) -> Result<String> {
    let start = format!("-{lines}");
    let out = tmux()
        .args(["capture-pane", "-p", "-t", name, "-S", &start])
        .output()?;
    if !out.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// PID of the process tmux runs for this session's active pane (root of its process
/// tree — used for the memory rollup in stats.rs).
pub fn pane_pid(name: &str) -> Result<Option<u32>> {
    let out = tmux()
        .args(["list-panes", "-t", name, "-F", "#{pane_pid}"])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .and_then(|s| s.trim().parse().ok()))
}

/// Hands the real terminal to tmux for an interactive attach. Blocks until the user
/// detaches, requests a kill, or the session ends. Caller is responsible for
/// suspending/resuming its own raw-mode TUI around this call.
pub fn attach(name: &str) -> Result<AttachOutcome> {
    // The client-attached hook resizes the window to the real terminal as soon as
    // this client lands, undoing the tile size we imposed for the grid. The dashboard
    // re-imposes tile sizes once it has the screen back.
    // A dashboard interrupted immediately after a previous C-k may have left the
    // marker behind. Only a request made during this attach should count.
    let _ = clear_kill_request(name);
    let child = tmux()
        .args(["attach-session", "-t", name])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = child.wait_with_output()?;
    if take_kill_request(name)? {
        return Ok(AttachOutcome::KillRequested);
    }
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let reason = stderr.trim();
        if reason.is_empty() {
            bail!("tmux attach-session -t {name} exited with {}", out.status);
        }
        bail!("tmux attach-session -t {name}: {reason}");
    }
    Ok(AttachOutcome::Detached)
}

pub fn kill_session(name: &str) -> Result<()> {
    run_ok(tmux().args(["kill-session", "-t", name]))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        clear_window_owner_on, configure_clipboard_on, configure_window_sizing_on, parse_sessions,
        parse_window_sizes, resize_window_on, run_ok, sanitize_name, set_window_owner_on, tmux_on,
        tmux_quote, window_sizes_on, OwnerLease, WindowState,
    };
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};

    struct ServerGuard(String);

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            let _ = tmux_on(&self.0).args(["kill-server"]).output();
        }
    }

    #[test]
    fn creating_a_second_session_after_tile_resize_keeps_server_alive() {
        if Command::new("tmux").arg("-V").output().is_err() {
            return;
        }
        let socket = format!("muxai-test-{}", std::process::id());
        let _guard = ServerGuard(socket.clone());

        run_ok(tmux_on(&socket).args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "s1",
            "sleep 30",
        ]))
        .expect("create first session");
        configure_window_sizing_on(&socket).expect("configure window sizing");
        resize_window_on(&socket, "s1", 60, 20).expect("resize first session");

        // Regression guard for tmux 3.3a, which crashes the whole server on
        // new-session -d when global window-size is set to manual.
        run_ok(tmux_on(&socket).args(["new-session", "-d", "-s", "s2", "sleep 30"]))
            .expect("create second session without crashing tmux server");
        resize_window_on(&socket, "s2", 50, 18).expect("resize second session");

        let sizes = window_sizes_on(&socket).expect("list sessions");
        assert_eq!(
            sizes.get("s1"),
            Some(&WindowState {
                width: 60,
                height: 20,
                attached: false,
                owner: None,
            })
        );
        assert_eq!(
            sizes.get("s2"),
            Some(&WindowState {
                width: 50,
                height: 18,
                attached: false,
                owner: None,
            })
        );
    }

    #[test]
    fn window_owner_lease_roundtrips_through_tmux() {
        if Command::new("tmux").arg("-V").output().is_err() {
            return;
        }
        let socket = format!("muxai-owner-test-{}", std::process::id());
        let _guard = ServerGuard(socket.clone());

        run_ok(tmux_on(&socket).args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "s1",
            "sleep 30",
        ]))
        .expect("create session");
        set_window_owner_on(&socket, "s1", "123-456", 1_700_000_000).expect("set owner");

        let sizes = window_sizes_on(&socket).expect("read window sizes");
        assert_eq!(
            sizes.get("s1").and_then(|w| w.owner.as_ref()),
            Some(&OwnerLease {
                id: "123-456".to_string(),
                updated_at: 1_700_000_000,
            })
        );

        clear_window_owner_on(&socket, "s1").expect("clear owner");
        let sizes = window_sizes_on(&socket).expect("read window sizes after clear");
        assert_eq!(sizes.get("s1").and_then(|w| w.owner.as_ref()), None);
    }

    #[test]
    fn configure_clipboard_enables_osc52_from_pane_apps() {
        if Command::new("tmux").arg("-V").output().is_err() {
            return;
        }
        let socket = format!("muxai-clip-test-{}", std::process::id());
        let _guard = ServerGuard(socket.clone());

        run_ok(tmux_on(&socket).args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "s1",
            "sleep 30",
        ]))
        .expect("create session");
        run_ok(tmux_on(&socket).args(["set-option", "-s", "set-clipboard", "external"]))
            .expect("seed set-clipboard to external");

        configure_clipboard_on(&socket).expect("configure clipboard");

        let clipboard = run_ok(tmux_on(&socket).args(["show-options", "-sv", "set-clipboard"]))
            .expect("query set-clipboard");
        assert_eq!(clipboard.trim(), "on");

        // `allow-passthrough` was added in tmux 3.3; verify it whenever supported.
        let passthrough = tmux_on(&socket)
            .args(["show-options", "-gwv", "allow-passthrough"])
            .output()
            .expect("query allow-passthrough");
        if passthrough.status.success() {
            assert_eq!(String::from_utf8_lossy(&passthrough.stdout).trim(), "on");
        }
    }

    #[test]
    fn window_sizes_carry_the_measured_size_attach_state_and_owner() {
        let out = "idle\t142\t59\t0\t\none-client\t288\t186\t1\t10-1:1700000000\ntwo-clients\t80\t24\t2\tbad\n";
        assert_eq!(
            parse_window_sizes(out),
            HashMap::from([
                (
                    "idle".to_string(),
                    WindowState {
                        width: 142,
                        height: 59,
                        attached: false,
                        owner: None,
                    }
                ),
                (
                    "one-client".to_string(),
                    WindowState {
                        width: 288,
                        height: 186,
                        attached: true,
                        owner: Some(OwnerLease {
                            id: "10-1".to_string(),
                            updated_at: 1_700_000_000,
                        }),
                    }
                ),
                (
                    "two-clients".to_string(),
                    WindowState {
                        width: 80,
                        height: 24,
                        attached: true,
                        owner: None,
                    }
                ),
            ])
        );
        assert!(parse_window_sizes("").is_empty());
    }

    #[test]
    fn sessions_carry_configured_and_actual_paths() {
        let sessions = parse_sessions("headlamp\t/repo/headlamp\t/deleted/old-cwd\n");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].name, "headlamp");
        assert_eq!(sessions[0].session_path, PathBuf::from("/repo/headlamp"));
        assert_eq!(sessions[0].pane_path, PathBuf::from("/deleted/old-cwd"));
    }

    #[test]
    fn target_separators_become_dashes() {
        assert_eq!(sanitize_name("fix-josephzho.ng"), "fix-josephzho-ng");
        assert_eq!(sanitize_name("a:b.c"), "a-b-c");
        assert_eq!(sanitize_name("already-fine"), "already-fine");
    }

    #[test]
    fn tmux_quote_escapes_special_characters() {
        assert_eq!(tmux_quote("simple"), "\"simple\"");
        assert_eq!(tmux_quote("my session"), "\"my session\"");
        assert_eq!(tmux_quote(r#"a"b\c$d"#), r#""a\"b\\c\$d""#);
    }

    fn wait_for_window(
        socket: &str,
        session: &str,
        expected: (u16, u16),
        timeout: Duration,
    ) -> WindowState {
        let deadline = Instant::now() + timeout;
        loop {
            let sizes = window_sizes_on(socket).expect("query window sizes");
            if let Some(state) = sizes.get(session) {
                if (state.width, state.height) == expected {
                    return state.clone();
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "timed out waiting for '{session}' to reach {expected:?}; got {:?}",
                    sizes.get(session)
                );
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn smaller_second_client_fits_window_and_resize_guard_skips_attached_sessions() {
        if Command::new("tmux").arg("-V").output().is_err() {
            return;
        }
        let pid = std::process::id();
        let socket = format!("muxai-fit-test-{pid}");
        let harness = format!("muxai-fit-harness-{pid}");
        let _guard = ServerGuard(socket.clone());
        let _harness_guard = ServerGuard(harness.clone());

        run_ok(tmux_on(&socket).args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "app",
            "-x",
            "80",
            "-y",
            "24",
            "sleep 30",
        ]))
        .expect("create app session");
        run_ok(tmux_on(&socket).args([
            "new-session",
            "-d",
            "-s",
            "idle",
            "-x",
            "80",
            "-y",
            "24",
            "sleep 30",
        ]))
        .expect("create idle session");
        configure_window_sizing_on(&socket).expect("configure window sizing");
        resize_window_on(&socket, "app", 42, 18).expect("tile-size detached app");

        // Attach a large client (200x60): window snaps to 200x59 (minus status line).
        let attach_cmd = format!("env -u TMUX tmux -L {socket} attach-session -t app");
        run_ok(tmux_on(&harness).args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "c1",
            "-x",
            "200",
            "-y",
            "60",
            &attach_cmd,
        ]))
        .expect("attach large client");
        wait_for_window(&socket, "app", (200, 59), Duration::from_secs(3));

        // A racing dashboard tile-resize must not shrink the attached window, while
        // detached sessions still resize normally.
        resize_window_on(&socket, "app", 42, 18).expect("guarded resize on attached app");
        resize_window_on(&socket, "idle", 42, 18).expect("guarded resize on detached idle");
        let sizes = window_sizes_on(&socket).expect("read sizes after guarded resize");
        assert_eq!((sizes["app"].width, sizes["app"].height), (200, 59));
        assert_eq!((sizes["idle"].width, sizes["idle"].height), (42, 18));

        // Attach a smaller client (120x40): `window-size latest` shrinks to fit the
        // newer client so it never overflows (`window_bigger=0`).
        run_ok(tmux_on(&harness).args([
            "new-session",
            "-d",
            "-s",
            "c2",
            "-x",
            "120",
            "-y",
            "40",
            &attach_cmd,
        ]))
        .expect("attach smaller client");
        wait_for_window(&socket, "app", (120, 39), Duration::from_secs(3));
        let bigger =
            run_ok(tmux_on(&socket).args(["list-clients", "-t", "app", "-F", "#{window_bigger}"]))
                .expect("query window_bigger");
        assert!(
            bigger.lines().all(|line| line.trim() == "0"),
            "expected every client to fit without overflow, got:\n{bigger}"
        );

        // Resizing the active smaller client updates the window immediately.
        run_ok(tmux_on(&harness).args(["resize-window", "-t", "c2", "-x", "150", "-y", "50"]))
            .expect("resize smaller client");
        wait_for_window(&socket, "app", (150, 49), Duration::from_secs(3));

        // Detaching the smaller client snaps the window back to the remaining client.
        run_ok(tmux_on(&harness).args(["kill-session", "-t", "c2"])).expect("detach c2");
        wait_for_window(&socket, "app", (200, 59), Duration::from_secs(3));

        // If an attached session was left stuck in `manual` (e.g. by an older binary),
        // `configure_window_sizing_on` heals it back to the attached client's size.
        run_ok(tmux_on(&socket).args(["set-option", "-w", "-t", "app", "window-size", "manual"]))
            .expect("force manual");
        run_ok(tmux_on(&socket).args(["resize-window", "-t", "app", "-x", "60", "-y", "20"]))
            .expect("shrink attached window");
        configure_window_sizing_on(&socket).expect("heal attached manual window");
        wait_for_window(&socket, "app", (200, 59), Duration::from_secs(3));
    }
}
