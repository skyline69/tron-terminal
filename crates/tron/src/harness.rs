//! Knowing which coding agent harness, such as Claude Code or Codex, runs in a
//! window, also inside tmux, for the glowing line at the top of the window.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use tron_config::HarnessConfig;
use winit::event_loop::EventLoopProxy;

/// Default quiet period after a harness turn before notifying.
pub const TURN_IDLE: Duration = Duration::from_secs(4);
/// Minimum delay after submitting a prompt before output starts a turn (skips key echo).
const SUBMIT_ECHO_GRACE: Duration = Duration::from_millis(500);
/// Minimum duration of work before an idle period counts as a finished turn.
const MIN_WORK_DURATION: Duration = Duration::from_millis(1500);
/// Window for accumulating unprompted output bursts.
const BURST_WINDOW: Duration = Duration::from_secs(3);
/// Unprompted output volume required to start a turn (ignores tmux status-bar ticks).
const MIN_UNPROMPTED_BYTES: u64 = 2048;
/// Cooldown after a harness bell notification to avoid rapid repeats.
const BELL_COOLDOWN: Duration = Duration::from_secs(5);
/// Programs that run commands on another host or container.
const REMOTE_COMMANDS: &[&str] = &["ssh", "mosh", "mosh-client", "et", "docker", "podman"];

/// How often the watcher looks at what runs in the window while active.
const POLL_ACTIVE: Duration = Duration::from_millis(500);
/// Maximum idle polling interval when the PTY has had no recent I/O.
const POLL_IDLE_MAX: Duration = Duration::from_secs(4);
/// Polling interval while the window is hidden or minimized.
const POLL_OCCLUDED: Duration = Duration::from_secs(10);

/// How long ago a harness may have started to count as starting when the watcher
/// finds it. Older ones were already running: brought back to the foreground,
/// or shown by switching tmux panes or windows.
const STARTING: Duration = Duration::from_secs(5);

/// npm packages whose scripts run through node, named by the harness they are.
const PACKAGES: &[(&str, &str)] = &[
    ("@anthropic-ai/claude-code", "claude"),
    ("@openai/codex", "codex"),
    ("opencode-ai", "opencode"),
    ("pi-coding-agent", "pi"),
    ("@google/gemini-cli", "gemini"),
    ("@sourcegraph/amp", "amp"),
    ("@charmland/crush", "crush"),
    ("@qwen-code/qwen-code", "qwen"),
];

/// Programs that run a script, where the script is what runs.
const RUNNERS: &[&str] = &["node", "nodejs", "bun", "deno", "npx", "bunx", "python", "python3", "uv", "uvx"];

/// Command names of the harnesses to look for: the known ones and those configured under `[harness]`.
pub fn names(config: &HarnessConfig) -> Vec<String> {
    config.names()
}

/// The line color of the harness `name`: from `[harness.colors]`, else its brand color.
pub fn color(name: &str, config: &HarnessConfig) -> Option<[u8; 3]> {
    config.color(name)
}

/// A program name from an argument: the file name without leading dots and a
/// script extension, and without a process title's suffix such as `tmux: client`.
fn command_name(arg: &str) -> &str {
    let name = arg.rsplit('/').next().unwrap_or(arg).trim_start_matches('.');
    let name = name.split([' ', ':']).next().unwrap_or(name);
    [".js", ".mjs", ".cjs", ".ts", ".py"].iter().find_map(|extension| name.strip_suffix(extension)).unwrap_or(name)
}

/// The harness a command line runs, by its name in `names`.
pub fn identify(args: &[String], names: &[String]) -> Option<String> {
    let known = |name: &str| names.iter().find(|known| *known == name).cloned();
    for (package, name) in PACKAGES {
        if args.iter().take(3).any(|arg| arg.contains(package))
            && let Some(name) = known(name)
        {
            return Some(name);
        }
    }
    let program = command_name(args.first()?);
    if RUNNERS.contains(&program) {
        let script = args.iter().skip(1).find(|arg| !arg.starts_with('-'))?;
        return known(command_name(script));
    }
    known(program)
}

/// A harness running in the foreground of a window's terminal or tmux pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Harness {
    /// Its command name.
    pub name: String,
    /// Its process group.
    pub group: u32,
    /// Whether it had just started when the watcher found it.
    pub starting: bool,
}

/// Identifies a harness either run directly or passed as a remote command to `ssh`.
fn identify_or_ssh(args: &[String], names: &[String]) -> Option<String> {
    if let Some(found) = identify(args, names) {
        return Some(found);
    }
    let first = command_name(args.first()?);
    if first != "ssh" {
        return None;
    }
    let remote = ssh_remote_command(&args[1..])?;
    identify(remote, names)
}

/// Slice of arguments starting at the remote command in an `ssh` invocation.
fn ssh_remote_command(args: &[String]) -> Option<&[String]> {
    let mut dest = false;
    let mut ended = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if dest && (ended || !arg.starts_with('-') || arg == "-") {
            return Some(&args[i..]);
        }
        if !ended && arg == "--" {
            ended = true;
            i += 1;
            continue;
        }
        if !ended && arg.starts_with('-') && arg != "-" {
            let mut chars = arg[1..].chars();
            let mut takes_next = false;
            while let Some(flag) = chars.next() {
                if "BDEFIJLOPQRSWbceilmopw".contains(flag) {
                    if chars.as_str().is_empty() {
                        takes_next = true;
                    }
                    break;
                }
            }
            i += if takes_next { 2 } else { 1 };
            continue;
        }
        dest = true;
        i += 1;
    }
    None
}

/// Tracks whether the active coding agent harness is working on a turn and
/// deduplicates notifications across explicit OSC, progress bar, bell and idle signals.
pub struct TurnState {
    harness: Option<String>,
    submitted_at: Option<Instant>,
    work_started: Option<Instant>,
    last_output: Option<Instant>,
    burst_started: Option<Instant>,
    burst_bytes: u64,
    notified: bool,
    last_bell_notify: Option<Instant>,
    idle_timeout: Duration,
}

impl Default for TurnState {
    fn default() -> Self {
        Self {
            harness: None,
            submitted_at: None,
            work_started: None,
            last_output: None,
            burst_started: None,
            burst_bytes: 0,
            notified: false,
            last_bell_notify: None,
            idle_timeout: TURN_IDLE,
        }
    }
}

impl TurnState {
    pub fn set_idle_timeout(&mut self, timeout: Duration) {
        self.idle_timeout = timeout.max(Duration::from_secs(1));
    }

    pub fn set_harness(&mut self, name: Option<&str>) {
        if self.harness.as_deref() == name {
            return;
        }
        self.harness = name.map(str::to_owned);
        self.clear_turn();
        self.notified = false;
    }

    pub fn was_notified(&self) -> bool {
        self.notified
    }

    pub fn next_wake(&self) -> Option<Instant> {
        self.last_output.filter(|_| self.work_started.is_some() && !self.notified).map(|last| last + self.idle_timeout)
    }

    pub fn on_key(&mut self, now: Instant, is_submit: bool) {
        if self.harness.is_none() {
            return;
        }
        if is_submit {
            self.submitted_at = Some(now);
            self.work_started = None;
            self.last_output = None;
            self.burst_started = None;
            self.burst_bytes = 0;
            self.notified = false;
        } else if self.work_started.is_none() {
            self.submitted_at = None;
        }
    }

    pub fn on_output(&mut self, now: Instant, bytes: u64) -> Option<Instant> {
        if self.harness.is_none() || bytes == 0 {
            return self.next_wake();
        }
        if self.work_started.is_some() {
            self.last_output = Some(now);
            return self.next_wake();
        }
        if let Some(submitted) = self.submitted_at {
            if now.saturating_duration_since(submitted) >= SUBMIT_ECHO_GRACE {
                self.work_started = Some(submitted);
                self.last_output = Some(now);
                self.notified = false;
            }
            return self.next_wake();
        }
        let fresh = self.burst_started.is_none_or(|start| now.saturating_duration_since(start) > BURST_WINDOW);
        if fresh {
            self.burst_started = Some(now);
            self.burst_bytes = bytes;
        } else {
            self.burst_bytes = self.burst_bytes.saturating_add(bytes);
        }
        if self.burst_bytes >= MIN_UNPROMPTED_BYTES {
            self.work_started = self.burst_started;
            self.last_output = Some(now);
            self.burst_started = None;
            self.burst_bytes = 0;
            self.notified = false;
        }
        self.next_wake()
    }

    pub fn poll_idle(&mut self, now: Instant) -> Option<String> {
        let (started, last) = (self.work_started?, self.last_output?);
        if self.harness.is_none() || now.saturating_duration_since(last) < self.idle_timeout {
            return None;
        }
        let notify = !self.notified && last.saturating_duration_since(started) >= MIN_WORK_DURATION;
        self.clear_turn();
        if notify {
            self.notified = true;
            return self.harness.clone();
        }
        None
    }

    pub fn on_explicit_notification(&mut self) {
        self.clear_turn();
        self.notified = true;
    }

    pub fn on_progress_done(&mut self) -> Option<String> {
        let name = self.harness.clone()?;
        let notify = !self.notified;
        self.clear_turn();
        self.notified = true;
        notify.then_some(name)
    }

    pub fn on_bell(&mut self, now: Instant, recent_key: bool) -> Option<String> {
        if self.harness.is_none() || recent_key || self.notified {
            return None;
        }
        if self.last_bell_notify.is_some_and(|at| now.saturating_duration_since(at) < BELL_COOLDOWN) {
            return None;
        }
        self.last_bell_notify = Some(now);
        self.clear_turn();
        self.notified = true;
        self.harness.clone()
    }

    fn clear_turn(&mut self) {
        self.submitted_at = None;
        self.work_started = None;
        self.last_output = None;
        self.burst_started = None;
        self.burst_bytes = 0;
    }
}

/// What a window's terminal runs: the harness found last, the names to look for,
/// whether a remote session (`ssh`, `mosh`, `docker`, ...) is in the foreground,
/// and whether the active tmux pane is in copy-mode.
#[derive(Default)]
pub struct Watch {
    names: Mutex<Arc<Vec<String>>>,
    found: Mutex<Option<Harness>>,
    remote: AtomicBool,
    copy_mode: AtomicBool,
    /// Set whenever `found` or `remote` changes so idle windows skip locking `found`.
    changed: AtomicBool,
    /// Set while the window is occluded so background polling backs off.
    occluded: AtomicBool,
    /// True while the watcher is sleeping on an idle/occluded backoff interval.
    idle: AtomicBool,
    /// Set when the session shuts down so the watcher exits promptly.
    stopped: AtomicBool,
    wake_lock: Mutex<()>,
    wake_cv: Condvar,
}

impl Watch {
    pub fn set_names(&self, names: Vec<String>) {
        *self.names.lock() = Arc::new(names);
        self.poke();
    }

    /// The harness running now.
    pub fn found(&self) -> Option<Harness> {
        self.found.lock().clone()
    }

    /// Returns `true` once after the detected harness or remote status changes.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// Updates window occlusion so background polling can slow down while hidden.
    pub fn set_occluded(&self, occluded: bool) {
        let was = self.occluded.swap(occluded, Ordering::AcqRel);
        if was && !occluded {
            self.poke();
        }
    }

    /// Wakes the watcher early if it backed off while idle.
    pub fn poke(&self) {
        if self.idle.load(Ordering::Acquire) && self.idle.swap(false, Ordering::AcqRel) {
            let _guard = self.wake_lock.lock();
            self.wake_cv.notify_one();
        }
    }

    /// Stops the watcher thread cleanly when the session closes.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _guard = self.wake_lock.lock();
        self.wake_cv.notify_one();
    }

    /// Whether the foreground command is a remote session such as `ssh`.
    pub fn in_remote(&self) -> bool {
        self.remote.load(Ordering::Acquire)
    }

    /// Whether the active tmux pane is currently in a mode (such as copy-mode).
    pub fn in_copy_mode(&self) -> bool {
        self.copy_mode.load(Ordering::Acquire)
    }
}

/// Watches the terminal of `shell`, whose device is `tty`, for harnesses on a
/// thread, which wakes the event loop when the one running changes and ends once
/// `watch` is dropped.
pub fn spawn(
    tty: PathBuf,
    shell: u32,
    watch: &Arc<Watch>,
    proxy: EventLoopProxy,
    io_counter: impl Fn() -> u64 + Send + 'static,
) {
    let watch: Weak<Watch> = Arc::downgrade(watch);
    let spawned = thread::Builder::new().name("harness-watch".into()).spawn(move || {
        #[cfg(target_os = "macos")]
        crate::macos::set_thread_qos(crate::macos::ThreadQos::Utility);
        let mut delay = POLL_ACTIVE;
        let mut last_io = io_counter();
        let mut idle_polls: u32 = 0;
        loop {
            {
                let Some(watch) = watch.upgrade() else { break };
                if watch.stopped.load(Ordering::Acquire) {
                    break;
                }
                let sleep_for = if watch.occluded.load(Ordering::Acquire) { POLL_OCCLUDED } else { delay };
                if sleep_for > POLL_ACTIVE {
                    watch.idle.store(true, Ordering::Release);
                    let mut guard = watch.wake_lock.lock();
                    if !watch.stopped.load(Ordering::Acquire) && watch.idle.load(Ordering::Acquire) {
                        let _ = watch.wake_cv.wait_for(&mut guard, sleep_for);
                    }
                    watch.idle.store(false, Ordering::Release);
                } else {
                    drop(watch);
                    thread::sleep(sleep_for);
                }
            }
            let Some(watch) = watch.upgrade() else { break };
            if watch.stopped.load(Ordering::Acquire) {
                break;
            }
            let io_now = io_counter();
            let io_changed = io_now != last_io;
            last_io = io_now;

            let names = watch.names.lock().clone();
            let (found, remote, copy_mode) = find(&tty, shell, &names);
            let remote_changed = watch.remote.swap(remote, Ordering::AcqRel) != remote;
            watch.copy_mode.store(copy_mode, Ordering::Release);
            let mut current = watch.found.lock();
            let key = |harness: &Harness| (harness.name.clone(), harness.group);
            let harness_changed = current.as_ref().map(key) != found;
            if harness_changed {
                *current = found.map(|(name, group)| Harness {
                    starting: tron_pty::process_age(group).is_some_and(|age| age < STARTING),
                    name,
                    group,
                });
            }
            drop(current);
            if harness_changed || remote_changed {
                watch.changed.store(true, Ordering::Release);
                proxy.wake_up();
            }
            if io_changed || harness_changed || remote_changed {
                idle_polls = 0;
                delay = POLL_ACTIVE;
            } else {
                idle_polls = idle_polls.saturating_add(1);
                if idle_polls >= 4 {
                    delay = (delay * 2).min(POLL_IDLE_MAX);
                }
            }
        }
    });
    if let Err(error) = spawned {
        log::warn!("cannot watch for coding agents: {error}");
    }
}

/// Maximum nesting depth when inspecting tmux inside tmux.
const MAX_TMUX_DEPTH: usize = 4;

/// The harness in the foreground of the terminal of `shell`, whose device is
/// `tty`, or in tmux's active pane when the foreground is a tmux client, with its
/// process group, plus whether a remote command is in the foreground and whether
/// tmux is in copy-mode.
fn find(tty: &Path, shell: u32, names: &[String]) -> (Option<(String, u32)>, bool, bool) {
    let Some(group) = tron_pty::terminal_foreground(shell) else { return (None, false, false) };
    let Some(args) = tron_pty::process_group_args(group) else { return (None, false, false) };
    let Some(program) = args.first().map(|arg| command_name(arg)) else { return (None, false, false) };
    if program == "tmux" {
        let found = in_tmux(group, &args, tty, names, 0);
        log::debug!("harness watch: tmux client {group} {args:?}: {found:?}");
        return found;
    }
    let remote = REMOTE_COMMANDS.contains(&program);
    (identify_or_ssh(&args, names).map(|name| (name, group)), remote, false)
}

/// Extracts a tmux socket path embedded in `setproctitle` output such as
/// `tmux: client (/tmp/tmux-1000/custom)` (BSD / Linux with `libbsd`).
fn setproctitle_socket(argv0: &str) -> Option<&str> {
    let start = argv0.find(" (")? + 2;
    let rest = &argv0[start..];
    let path = rest.strip_suffix(')')?;
    (!path.is_empty()).then_some(path)
}

/// Extracts the socket path from a client's `TMUX` env var (`<path>,<pid>,<idx>`).
fn tmux_env_socket(tmux_env: &str) -> Option<&str> {
    let path = tmux_env.split(',').next()?;
    (!path.is_empty()).then_some(path)
}

/// Parses `#{pane_pid}\t#{pane_tty}\t#{pane_in_mode}` output from `tmux display-message`.
fn parse_tmux_pane_info(stdout: &str) -> Option<(u32, Option<PathBuf>, bool)> {
    let mut parts = stdout.trim().split('\t');
    let pid = parts.next()?.parse::<u32>().ok()?;
    let tty = parts.next().filter(|s| !s.is_empty()).map(PathBuf::from);
    let in_mode = parts.next().is_some_and(|s| s == "1");
    Some((pid, tty, in_mode))
}

/// The harness in the active pane of the tmux client `client`, attached to `tty`,
/// plus whether that pane's foreground command is remote and whether it is in a mode.
fn in_tmux(
    client: u32,
    args: &[String],
    tty: &Path,
    names: &[String],
    depth: usize,
) -> (Option<(String, u32)>, bool, bool) {
    if depth >= MAX_TMUX_DEPTH {
        return (None, false, false);
    }
    let program = tron_pty::process_path(client).unwrap_or_else(|| PathBuf::from("tmux"));
    let mut command = Command::new(program);
    // 1. Explicit `-L` / `-S` flags from argv when preserved.
    let mut explicit_socket = false;
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        if arg == "-L" || arg == "-S" {
            if let Some(val) = rest.next() {
                command.arg(arg).arg(val);
                explicit_socket = true;
            }
        } else if arg.len() > 2 && (arg.starts_with("-L") || arg.starts_with("-S")) {
            command.arg(arg);
            explicit_socket = true;
        }
    }
    // 2. Socket path embedded by `setproctitle("tmux: client (%s)", socket_path)`
    //    when BSD / Linux-libbsd overwrote argv.
    if !explicit_socket && let Some(sock) = args.first().and_then(|a| setproctitle_socket(a)) {
        command.arg("-S").arg(sock);
        explicit_socket = true;
    }
    // 3. Client's own `$TMUX` environment socket override (before removing `$TMUX`).
    if !explicit_socket
        && let Some(tmux_env) = tron_pty::process_env_var(client, "TMUX")
        && let Some(sock) = tmux_env_socket(&tmux_env)
    {
        command.arg("-S").arg(sock);
    }
    // Clear tron's own TMUX/TMUX_PANE and inherit the client's TMUX_TMPDIR.
    command.env_remove("TMUX").env_remove("TMUX_PANE");
    match tron_pty::process_env_var(client, "TMUX_TMPDIR") {
        Some(dir) => command.env("TMUX_TMPDIR", dir),
        None => command.env_remove("TMUX_TMPDIR"),
    };
    let output = match command
        .args(["display-message", "-p", "-c"])
        .arg(tty)
        .arg("#{pane_pid}\t#{pane_tty}\t#{pane_in_mode}")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(output) => output,
        Err(_) => return (None, false, false),
    };
    if !output.status.success() {
        log::debug!("harness watch: tmux display-message failed: {}", String::from_utf8_lossy(&output.stderr).trim());
        return (None, false, false);
    }
    let Some((pane_shell, pane_tty, in_mode)) = parse_tmux_pane_info(&String::from_utf8_lossy(&output.stdout)) else {
        return (None, false, false);
    };
    let Some(group) = tron_pty::terminal_foreground(pane_shell) else { return (None, false, in_mode) };
    let Some(pane_args) = tron_pty::process_group_args(group) else { return (None, false, in_mode) };
    // Recurse into nested tmux sessions via the inner pane's tty.
    if pane_args.first().is_some_and(|arg| command_name(arg) == "tmux")
        && let Some(inner_tty) = pane_tty
    {
        let (found, remote, inner_mode) = in_tmux(group, &pane_args, &inner_tty, names, depth + 1);
        return (found, remote, in_mode || inner_mode);
    }
    let remote = pane_args.first().is_some_and(|arg| REMOTE_COMMANDS.contains(&command_name(arg)));
    log::debug!("harness watch: tmux pane shell {pane_shell}, foreground {group} {pane_args:?}");
    (identify_or_ssh(&pane_args, names).map(|name| (name, group)), remote, in_mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    fn known() -> Vec<String> {
        names(&HarnessConfig::default())
    }

    #[test]
    fn identifies_harnesses_from_their_command_lines() {
        let names = known();
        assert_eq!(identify(&args("claude"), &names).as_deref(), Some("claude"));
        assert_eq!(identify(&args("/home/me/.local/bin/claude --resume"), &names).as_deref(), Some("claude"));
        assert_eq!(
            identify(&args("node /usr/lib/node_modules/@openai/codex/bin/codex.js"), &names).as_deref(),
            Some("codex")
        );
        assert_eq!(
            identify(&args("node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"), &names).as_deref(),
            Some("claude")
        );
        assert_eq!(identify(&args("/opt/opencode/.opencode"), &names).as_deref(), Some("opencode"));
        assert_eq!(identify(&args("bun --smol /usr/bin/pi"), &names).as_deref(), Some("pi"));
        assert_eq!(identify(&args("npx @google/gemini-cli"), &names).as_deref(), Some("gemini"));
        assert_eq!(identify(&args("agy"), &names).as_deref(), Some("agy"));
        assert_eq!(
            identify(&args("/Users/me/.local/bin/agy --dangerously-skip-permissions"), &names).as_deref(),
            Some("agy")
        );
        assert_eq!(identify(&args("fish"), &names), None);
        assert_eq!(identify(&args("node server.js"), &names), None);
        assert_eq!(identify(&args("vim claude.md"), &names), None);
    }

    #[test]
    fn config_adds_harnesses_and_overrides_colors() {
        let config = tron_config::Config::parse("[harness.colors]\nclaude = \"#112233\"\nmyagent = \"#445566\"")
            .expect("valid harness config")
            .harness;
        let names = names(&config);
        assert_eq!(identify(&args("myagent --fast"), &names).as_deref(), Some("myagent"));
        assert_eq!(color("claude", &config), Some([0x11, 0x22, 0x33]));
        assert_eq!(color("codex", &config), Some([0xFA, 0xFA, 0xFA]));
        assert_eq!(color("myagent", &config), Some([0x44, 0x55, 0x66]));
        assert_eq!(color("unknown", &config), None);
    }

    #[test]
    fn program_names_drop_paths_titles_and_extensions() {
        assert_eq!(command_name("/usr/bin/tmux"), "tmux");
        assert_eq!(command_name("tmux: client"), "tmux");
        assert_eq!(command_name("cli.mjs"), "cli");
        assert_eq!(command_name(".opencode"), "opencode");
    }

    #[test]
    fn turn_state_notifies_once_after_work_goes_idle() {
        let t0 = Instant::now();
        let mut state = TurnState::default();
        state.set_harness(Some("agy"));

        // Immediate key echo after Enter does not start a turn.
        state.on_key(t0, true);
        assert!(state.on_output(t0 + Duration::from_millis(100), 4).is_none());
        assert!(state.poll_idle(t0 + Duration::from_secs(10)).is_none());

        // Real output after echo grace starts a turn; notifies after idle.
        let wake = state.on_output(t0 + Duration::from_millis(800), 120).unwrap();
        assert_eq!(wake, t0 + Duration::from_millis(800) + TURN_IDLE);
        let wake = state.on_output(t0 + Duration::from_secs(2), 200).unwrap();
        assert!(state.poll_idle(wake - Duration::from_millis(1)).is_none());
        assert_eq!(state.poll_idle(wake).as_deref(), Some("agy"));
        assert!(state.poll_idle(wake + Duration::from_secs(5)).is_none());
    }

    #[test]
    fn turn_state_ignores_short_and_status_bar_output() {
        let t0 = Instant::now();
        let mut state = TurnState::default();
        state.set_harness(Some("agy"));

        // Small periodic status-bar ticks never trigger a turn.
        for s in 0..10 {
            assert!(state.on_output(t0 + Duration::from_secs(s), 80).is_none());
        }
        assert!(state.poll_idle(t0 + Duration::from_secs(20)).is_none());

        // Large unprompted burst starts a turn and notifies once idle.
        assert!(state.on_output(t0 + Duration::from_secs(30), 2500).is_some());
        let wake = state.on_output(t0 + Duration::from_secs(32), 100).unwrap();
        assert_eq!(state.poll_idle(wake).as_deref(), Some("agy"));

        // Non-submit typing cancels a pending Enter before work begins.
        let t1 = t0 + Duration::from_secs(40);
        state.on_key(t1, true);
        state.on_key(t1 + Duration::from_millis(100), false);
        assert!(state.on_output(t1 + Duration::from_millis(800), 500).is_none());
    }

    #[test]
    fn turn_state_deduplicates_explicit_progress_and_bell_signals() {
        let t0 = Instant::now();
        let mut state = TurnState::default();
        state.set_harness(Some("claude"));

        // Explicit OSC notification suppresses idle and progress duplicates.
        state.on_key(t0, true);
        assert!(state.on_output(t0 + Duration::from_secs(2), 500).is_some());
        state.on_explicit_notification();
        assert!(state.on_progress_done().is_none());
        assert!(state.on_bell(t0 + Duration::from_secs(3), false).is_none());
        assert!(state.poll_idle(t0 + Duration::from_secs(10)).is_none());

        // Progress completion notifies once for the next turn.
        let t1 = t0 + Duration::from_secs(15);
        state.on_key(t1, true);
        assert_eq!(state.on_progress_done().as_deref(), Some("claude"));
        assert!(state.on_progress_done().is_none());

        // Bell notifies only without a recent key and respects cooldown.
        let t2 = t0 + Duration::from_secs(25);
        state.on_key(t2, true);
        assert!(state.on_bell(t2 + Duration::from_millis(100), true).is_none());
        assert_eq!(state.on_bell(t2 + Duration::from_secs(1), false).as_deref(), Some("claude"));
        state.on_key(t2 + Duration::from_secs(2), true);
        assert!(state.on_bell(t2 + Duration::from_secs(3), false).is_none());
    }

    #[test]
    fn identifies_harnesses_run_over_ssh() {
        let names = known();
        assert_eq!(identify_or_ssh(&args("ssh -t -p 2222 user@host agy --resume"), &names).as_deref(), Some("agy"));
        assert_eq!(identify_or_ssh(&args("ssh -oForwardAgent=no host claude"), &names).as_deref(), Some("claude"));
        assert_eq!(identify_or_ssh(&args("ssh host -- codex"), &names).as_deref(), Some("codex"));
        assert_eq!(identify_or_ssh(&args("ssh host ls -la"), &names), None);
        assert_eq!(identify_or_ssh(&args("ssh host"), &names), None);
    }

    #[test]
    fn parses_tmux_sockets_and_pane_info() {
        assert_eq!(setproctitle_socket("tmux: client (/tmp/tmux-1000/work)"), Some("/tmp/tmux-1000/work"));
        assert_eq!(setproctitle_socket("tmux: client"), None);
        assert_eq!(tmux_env_socket("/tmp/tmux-1000/custom,1234,0"), Some("/tmp/tmux-1000/custom"));
        assert_eq!(tmux_env_socket(""), None);
        assert_eq!(
            parse_tmux_pane_info("4321\t/dev/ttys005\t1\n"),
            Some((4321, Some(PathBuf::from("/dev/ttys005")), true))
        );
        assert_eq!(
            parse_tmux_pane_info("4321\t/dev/ttys005\t0"),
            Some((4321, Some(PathBuf::from("/dev/ttys005")), false))
        );
    }
}
