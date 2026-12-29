//! Installs the bundled `xterm-tron` terminfo entry.
//!
//! When `xterm-tron` is not already available in the default terminfo search
//! paths, the source is compiled with `tic` into the data directory once per
//! version of the source and exposed to child processes through `TERMINFO_DIRS`.
//!
//! Remote hosts do not have the entry. An `ssh` wrapper placed first in `PATH`
//! copies it to each host before the first interactive session, and remembers
//! the hosts that have it. Hosts that cannot take it get `TERM=xterm-256color`.
//!
//! tmux resets the cursor of `xterm-*` terminals to a block whatever the entry
//! says. A `tmux` wrapper beside the `ssh` one has it reset to the configured
//! cursor instead.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const SOURCE: &str = include_str!("../terminfo/xterm-tron.terminfo");
const SSH_WRAPPER: &str = include_str!("../terminfo/ssh");
const TMUX_WRAPPER: &str = include_str!("../terminfo/tmux");

/// Commands that tron wraps while it uses its own terminfo entry.
pub const WRAPPED: &[&str] = &["ssh", "tmux"];

/// Fingerprint of the bundled wrapper scripts so `launcher::install` can validate
/// all installed scripts with a single stamp read on warm launches.
pub fn wrappers_fingerprint() -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for text in [SSH_WRAPPER, TMUX_WRAPPER] {
        for byte in text.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Writes the `ssh` and `tmux` wrappers and returns their directory.
pub fn install_wrappers(data_dir: &Path) -> Option<PathBuf> {
    let dir = data_dir.join("bin");
    let ssh = crate::launcher::write_executable(&dir.join("ssh"), SSH_WRAPPER);
    let tmux = crate::launcher::write_executable(&dir.join("tmux"), TMUX_WRAPPER);
    (ssh && tmux).then_some(dir)
}

/// `PATH` value with `dir` first, unless it is already in the path.
pub fn path_with(dir: &Path) -> OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&existing).any(|entry| entry == dir) {
        return existing;
    }
    let mut value = OsString::from(dir);
    if !existing.is_empty() {
        value.push(":");
        value.push(existing);
    }
    value
}

/// Fast filesystem probe of standard system terminfo directories so cold startup
/// avoids spawning `infocmp` when `xterm-tron` is not installed system-wide.
fn has_system_terminfo_file() -> bool {
    const STANDARD_DIRS: &[&str] = &[
        "/etc/terminfo",
        "/lib/terminfo",
        "/usr/lib/terminfo",
        "/usr/share/terminfo",
        "/usr/local/share/terminfo",
        "/opt/homebrew/share/terminfo",
        "/opt/local/share/terminfo",
        "/run/current-system/sw/share/terminfo",
    ];
    let has_entry = |dir: &Path| ["x", "78"].iter().any(|sub| dir.join(sub).join("xterm-tron").exists());
    if let Some(home) = std::env::home_dir()
        && has_entry(&home.join(".terminfo"))
    {
        return true;
    }
    STANDARD_DIRS.iter().any(|dir| has_entry(Path::new(dir)))
}

/// Returns `true` if an up-to-date `xterm-tron` entry is already found in the
/// default terminfo search paths without needing `TERMINFO_DIRS`.
///
/// Cached for the lifetime of the process so opening new windows or tabs does
/// not invoke `infocmp` repeatedly. Always returns `false` inside a Flatpak,
/// where the child shell runs on the host outside the sandbox.
pub fn is_system_installed() -> bool {
    if tron_pty::in_flatpak() {
        return false;
    }
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| {
        if !has_system_terminfo_file() {
            return false;
        }
        let Ok(output) = Command::new("infocmp")
            .args(["-x", "xterm-tron"])
            .env_remove("TERMINFO")
            .env_remove("TERMINFO_DIRS")
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        // Require the modern capabilities bundled with this version so a stale
        // system-wide entry does not shadow an updated bundled entry.
        const REQUIRED: &[&str] = &["Esgr", "Spt=", "Iscrl", "Swd=", "Enesc=", "Nobr=", "id=%p1%s"];
        REQUIRED.iter().all(|cap| text.contains(cap))
    })
}

/// Returns the directory holding the compiled entry, compiling it when needed.
pub fn install(data_dir: &Path) -> Option<PathBuf> {
    let dir = data_dir.join("terminfo");
    let stamp = dir.join(".source-hash");
    let fingerprint = fingerprint(SOURCE);
    let compiled = || ["x", "78"].iter().any(|sub| dir.join(sub).join("xterm-tron").exists());
    if std::fs::read_to_string(&stamp).ok().as_deref() == Some(fingerprint.as_str()) && compiled() {
        return Some(dir);
    }
    if let Err(error) = std::fs::create_dir_all(&dir) {
        log::warn!("cannot create {}: {error}", dir.display());
        return None;
    }
    let source = dir.join("xterm-tron.terminfo");
    std::fs::write(&source, SOURCE).ok()?;
    let output = Command::new("tic")
        .arg("-x")
        .arg("-o")
        .arg(&dir)
        .arg(&source)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    match output {
        Ok(output) if output.status.success() && compiled() => {
            let _ = std::fs::write(&stamp, fingerprint);
            Some(dir)
        }
        Ok(output) => {
            log::warn!("tic failed: {}", String::from_utf8_lossy(&output.stderr).trim());
            None
        }
        Err(error) => {
            log::warn!("cannot run tic: {error}");
            None
        }
    }
}

/// `TERMINFO_DIRS` value with `dir` appended as a fallback, unless it is
/// already listed. Preserves any empty entries (which tell ncurses where to
/// search the system defaults), adding a trailing empty entry when none is
/// present.
pub fn search_path(dir: &Path) -> OsString {
    search_path_with(dir, std::env::var_os("TERMINFO_DIRS").as_deref())
}

fn search_path_with(dir: &Path, existing: Option<&OsStr>) -> OsString {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut has_default = false;
    if let Some(existing) = existing.filter(|v| !v.is_empty()) {
        for entry in std::env::split_paths(existing) {
            if entry.as_os_str().is_empty() {
                if !has_default {
                    has_default = true;
                    paths.push(entry);
                }
            } else if !paths.contains(&entry) {
                paths.push(entry);
            }
        }
    }
    if !paths.iter().any(|entry| entry == dir) {
        paths.push(dir.to_path_buf());
    }
    if !has_default {
        paths.push(PathBuf::new());
    }
    std::env::join_paths(paths).unwrap_or_else(|_| {
        let mut fallback = OsString::from(dir);
        fallback.push(":");
        fallback
    })
}

fn fingerprint(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    use tron_pty::{Pty, SpawnOptions, WindowSize};

    /// Stands in for OpenSSH: logs each call, answers `-G`, and runs the remote
    /// command locally against an isolated home directory.
    const FAKE_SSH: &str = r#"#!/bin/sh
printf 'TERM=%s %s\n' "$TERM" "$*" >>"$FAKE_LOG"
if [ "$1" = -G ]; then
    printf 'user u\nhostname h\nport 22\n'
    [ -n "$FAKE_REMOTE_CMD" ] && printf 'remotecommand %s\n' "$FAKE_REMOTE_CMD"
    [ -n "$FAKE_REQUEST_TTY" ] && printf 'requesttty %s\n' "$FAKE_REQUEST_TTY"
    exit 0
fi
for last; do :; done
case $last in
    "sh -c "*)
        unset TERMINFO TERMINFO_DIRS
        HOME=$FAKE_HOME
        PATH="$FAKE_REMOTE_BIN:$PATH"
        export HOME PATH
        eval "$last" ;;
esac
"#;

    /// Remote `infocmp` stub that checks only `$HOME/.terminfo`, isolating the
    /// simulated host from any system-installed `xterm-tron` on the test machine.
    const FAKE_REMOTE_INFOCMP: &str = r#"#!/bin/sh
[ -f "$HOME/.terminfo/x/$1" ] || [ -f "$HOME/.terminfo/78/$1" ]
"#;

    struct Fixture {
        root: PathBuf,
        wrapper: PathBuf,
        env: Vec<(OsString, OsString)>,
    }

    impl Fixture {
        fn new(name: &str, bundled: bool) -> Self {
            let root = std::env::temp_dir().join(format!("tron-ssh-wrapper-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let terminfo = if bundled {
                install(&root).expect("tic compiles the entry")
            } else {
                let external = root.join("external");
                install(&external).expect("tic compiles the entry")
            };
            let wrapper_dir = install_wrappers(&root).unwrap();
            assert_eq!(install_wrappers(&root), Some(wrapper_dir.clone()));

            let fake_dir = root.join("fake");
            let remote_bin = root.join("remote-bin");
            std::fs::create_dir_all(root.join("home")).unwrap();
            std::fs::create_dir_all(&fake_dir).unwrap();
            std::fs::create_dir_all(&remote_bin).unwrap();
            let fake = fake_dir.join("ssh");
            std::fs::write(&fake, FAKE_SSH).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let remote_infocmp = remote_bin.join("infocmp");
            std::fs::write(&remote_infocmp, FAKE_REMOTE_INFOCMP).unwrap();
            std::fs::set_permissions(&remote_infocmp, std::fs::Permissions::from_mode(0o755)).unwrap();

            let mut path = OsString::from(&wrapper_dir);
            path.push(":");
            path.push(&fake_dir);
            path.push(":");
            path.push(std::env::var_os("PATH").unwrap_or_default());
            let env = vec![
                ("PATH".into(), path),
                ("TERMINFO_DIRS".into(), search_path_with(&terminfo, None)),
                ("XDG_RUNTIME_DIR".into(), root.clone().into()),
                ("FAKE_LOG".into(), root.join("log").into()),
                ("FAKE_HOME".into(), root.join("home").into()),
                ("FAKE_REMOTE_BIN".into(), remote_bin.into()),
            ];
            Self { wrapper: wrapper_dir.join("ssh"), root, env }
        }

        /// Runs the wrapper and returns the ssh calls it made.
        fn run(&self, args: &[&str], tty: bool) -> Vec<String> {
            let status = if tty {
                let options = SpawnOptions {
                    program: Some(self.wrapper.to_string_lossy().into_owned()),
                    args: args.iter().map(|&a| a.to_owned()).collect(),
                    term: "xterm-tron".into(),
                    env: self.env.clone(),
                    ..SpawnOptions::default()
                };
                let size = WindowSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
                let mut pty = Pty::spawn(&options, size).unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    if let Some(status) = pty.try_wait().unwrap() {
                        break status;
                    }
                    assert!(Instant::now() < deadline, "wrapper did not exit");
                    std::thread::sleep(Duration::from_millis(10));
                }
            } else {
                Command::new(&self.wrapper)
                    .args(args)
                    .env("TERM", "xterm-tron")
                    .envs(self.env.iter().map(|(k, v)| (k, v)))
                    .stdin(Stdio::null())
                    .status()
                    .unwrap()
            };
            assert!(status.success());
            let log = self.root.join("log");
            let calls = std::fs::read_to_string(&log).unwrap_or_default().lines().map(str::to_owned).collect();
            let _ = std::fs::remove_file(&log);
            calls
        }
    }

    #[test]
    fn ssh_wrapper_installs_terminfo_once_per_host() {
        let fixture = Fixture::new("bundled", true);
        let cache = fixture.root.join("ssh-terminfo-hosts");

        let calls = fixture.run(&["-p", "2222", "user@host"], true);
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[0].starts_with("TERM=xterm-tron -G "), "{calls:?}");
        assert!(calls[1].contains("-o ControlMaster=yes"), "{calls:?}");
        assert!(calls[2].starts_with("TERM=xterm-tron -o ControlPath="), "{calls:?}");
        assert!(calls[2].ends_with(" -p 2222 user@host"), "{calls:?}");
        let home = fixture.root.join("home/.terminfo");
        assert!(home.join("x/xterm-tron").exists() || home.join("78/xterm-tron").exists());
        assert!(std::fs::read_to_string(&cache).unwrap().ends_with(" u@h:22\n"));

        // Known host: no install connection.
        let calls = fixture.run(&["-p", "2222", "user@host"], true);
        assert_eq!(calls.last().unwrap(), "TERM=xterm-tron -p 2222 user@host");
        assert_eq!(calls.len(), 2, "{calls:?}");
        let calls = fixture.run(&["-t", "user@host", "htop"], true);
        assert_eq!(calls.last().unwrap(), "TERM=xterm-tron -t user@host htop");

        // No terminal, like scp or git.
        let calls = fixture.run(&["user@host"], false);
        assert_eq!(calls, ["TERM=xterm-256color user@host"]);

        // Unknown host with a remote command and no -t: no install.
        std::fs::remove_file(&cache).unwrap();
        let calls = fixture.run(&["user@host", "-p", "22", "ls", "-l"], true);
        assert_eq!(calls.last().unwrap(), "TERM=xterm-256color user@host -p 22 ls -l");
        assert_eq!(calls.len(), 2, "{calls:?}");

        // Unknown host with -t and a remote command (e.g. ssh -t host tmux): installs
        // without passing `-t` or `tmux` to the probe connection.
        let calls = fixture.run(&["-t", "user@host", "tmux"], true);
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[1].contains("-o RequestTTY=no"), "{calls:?}");
        assert!(calls[1].contains("-o ClearAllForwardings=yes"), "{calls:?}");
        assert!(!calls[1].contains(" -t "), "probe must strip -t: {calls:?}");
        assert!(!calls[1].contains(" tmux "), "probe must strip remote command: {calls:?}");
        assert!(calls[2].ends_with(" -t user@host tmux"), "{calls:?}");

        // Remote stale entry is overwritten when the host is not cached.
        std::fs::remove_file(&cache).unwrap();
        let stale_path = if fixture.root.join("home/.terminfo/x/xterm-tron").exists() {
            fixture.root.join("home/.terminfo/x/xterm-tron")
        } else {
            fixture.root.join("home/.terminfo/78/xterm-tron")
        };
        std::fs::write(&stale_path, b"stale").unwrap();
        let calls = fixture.run(&["user@host"], true);
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert_ne!(std::fs::read(&stale_path).unwrap(), b"stale");

        // RemoteCommand or RequestTTY no skips probing and falls back cleanly.
        std::fs::remove_file(&cache).unwrap();
        let mut rc_fixture = Fixture::new("remote-cmd", true);
        rc_fixture.env.push(("FAKE_REMOTE_CMD".into(), "tmux new".into()));
        let calls = rc_fixture.run(&["user@host"], true);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[1], "TERM=xterm-256color user@host");
        std::fs::remove_dir_all(&rc_fixture.root).unwrap();

        let mut no_tty_fixture = Fixture::new("request-tty-no", true);
        no_tty_fixture.env.push(("FAKE_REQUEST_TTY".into(), "no".into()));
        let calls = no_tty_fixture.run(&["user@host"], true);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[1], "TERM=xterm-256color user@host");
        std::fs::remove_dir_all(&no_tty_fixture.root).unwrap();

        // Long XDG_RUNTIME_DIR picks a short ControlPath under macOS's 104-byte limit.
        let mut long_fixture = Fixture::new("long-runtime", true);
        let long_dir = long_fixture.root.join("a-very-long-runtime-directory-name-exceeding-limit");
        std::fs::create_dir_all(&long_dir).unwrap();
        for (k, v) in &mut long_fixture.env {
            if k == "XDG_RUNTIME_DIR" {
                *v = long_dir.clone().into();
            }
        }
        let calls = long_fixture.run(&["user@host"], true);
        assert_eq!(calls.len(), 3, "{calls:?}");
        let control =
            calls[1].split_whitespace().find_map(|tok| tok.strip_prefix("ControlPath=")).expect("ControlPath present");
        // `%C` expands to 40 bytes and OpenSSH appends a 17-byte temp suffix.
        assert!(control.len() - 2 + 40 + 17 <= 103, "ControlPath too long: {control}");
        std::fs::remove_dir_all(&long_fixture.root).unwrap();

        // Forwarding flags (-L/-R/-D, including bundled) are stripped from the probe, kept on the real session.
        let fwd_fixture = Fixture::new("forwards", true);
        let calls =
            fwd_fixture.run(&["-4L", "8080:localhost:8080", "-R9090:localhost:9090", "-D", "1080", "user@host"], true);
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(!calls[1].contains("8080") && !calls[1].contains("9090") && !calls[1].contains("1080"), "{calls:?}");
        assert!(calls[1].contains(" -4 "), "bundled non-forwarding flag preserved: {calls:?}");
        assert!(calls[1].contains("-o ClearAllForwardings=yes"), "{calls:?}");
        assert!(
            calls[2].contains("-4L 8080:localhost:8080") && calls[2].contains("-R9090:localhost:9090"),
            "{calls:?}"
        );
        assert!(calls[2].contains("-D 1080"), "{calls:?}");
        std::fs::remove_dir_all(&fwd_fixture.root).unwrap();

        std::fs::remove_dir_all(&fixture.root).unwrap();
    }

    #[test]
    fn ssh_wrapper_works_without_bundled_terminfo() {
        let fixture = Fixture::new("system", false);
        assert!(!fixture.root.join("terminfo/.source-hash").exists());
        let cache = fixture.root.join("ssh-terminfo-hosts");

        let calls = fixture.run(&["-p", "2222", "user@host"], true);
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(calls[1].contains("-o ControlMaster=yes"), "{calls:?}");
        assert!(calls[2].starts_with("TERM=xterm-tron -o ControlPath="), "{calls:?}");
        let home = fixture.root.join("home/.terminfo");
        assert!(home.join("x/xterm-tron").exists() || home.join("78/xterm-tron").exists());
        assert!(std::fs::read_to_string(&cache).unwrap().ends_with(" u@h:22\n"));

        // Known host: no install connection.
        let calls = fixture.run(&["-p", "2222", "user@host"], true);
        assert_eq!(calls.last().unwrap(), "TERM=xterm-tron -p 2222 user@host");
        assert_eq!(calls.len(), 2, "{calls:?}");

        std::fs::remove_dir_all(&fixture.root).unwrap();
    }

    #[test]
    fn search_path_appends_and_preserves_defaults() {
        let dir = Path::new("/tron/terminfo");
        assert_eq!(search_path_with(dir, None), OsStr::new("/tron/terminfo:"));
        assert_eq!(search_path_with(dir, Some(OsStr::new(""))), OsStr::new("/tron/terminfo:"));
        assert_eq!(search_path_with(dir, Some(OsStr::new("/a:/b"))), OsStr::new("/a:/b:/tron/terminfo:"));
        assert_eq!(search_path_with(dir, Some(OsStr::new("/a:"))), OsStr::new("/a::/tron/terminfo"));
        assert_eq!(search_path_with(dir, Some(OsStr::new(":/a"))), OsStr::new(":/a:/tron/terminfo"));
        assert_eq!(search_path_with(dir, Some(OsStr::new("/a::/b"))), OsStr::new("/a::/b:/tron/terminfo"));
        assert_eq!(search_path_with(dir, Some(OsStr::new("/tron/terminfo:"))), OsStr::new("/tron/terminfo:"));
        assert_eq!(
            search_path_with(dir, Some(OsStr::new("/a:/tron/terminfo:/b"))),
            OsStr::new("/a:/tron/terminfo:/b:")
        );
        assert_eq!(search_path_with(dir, Some(OsStr::new(":/a:/tron/terminfo"))), OsStr::new(":/a:/tron/terminfo"));
    }

    #[test]
    fn tmux_wrapper_overrides_the_cursor_reset_before_attaching() {
        let root = std::env::temp_dir().join(format!("tron-tmux-wrapper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let wrapper_dir = install_wrappers(&root).unwrap();
        let fake_dir = root.join("fake");
        std::fs::create_dir_all(&fake_dir).unwrap();
        let fake = fake_dir.join("tmux");
        std::fs::write(
            &fake,
            "#!/bin/sh\nif [ \"$1\" = -V ]; then\n    if [ -n \"$FAKE_LOG_V\" ]; then printf '%s|' \"$@\" >>\"$FAKE_LOG\"; echo >>\"$FAKE_LOG\"; fi\n    printf '%s\\n' \"${FAKE_TMUX_VERSION:-tmux 3.7c}\"\n    exit 0\nfi\nif [ -n \"$FAKE_LOG_KITTY\" ]; then printf 'KITTY=%s|' \"${KITTY_WINDOW_ID:-}\" >>\"$FAKE_LOG\"; fi\nprintf '%s|' \"$@\" >>\"$FAKE_LOG\"\necho >>\"$FAKE_LOG\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut path = OsString::from(&wrapper_dir);
        path.push(":");
        path.push(&fake_dir);
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let log = root.join("log");
        let run_ver = |term: &str, version: &str, args: &[&str]| {
            let status = Command::new(wrapper_dir.join("tmux"))
                .args(args)
                .env("TERM", term)
                .env("FAKE_TMUX_VERSION", version)
                .env("PATH", &path)
                .env("FAKE_LOG", &log)
                .status()
                .unwrap();
            assert!(status.success());
            let call = std::fs::read_to_string(&log).unwrap();
            std::fs::remove_file(&log).unwrap();
            call.trim_end().to_owned()
        };
        let run = |term: &str, args: &[&str]| run_ver(term, "tmux 3.7c", args);
        let set_override = r"set-option|-s|terminal-overrides[9173]|xterm-tron:Se=\E[0 q|;|";
        let f32 = "xterm-tron:256:RGB:bpaste:ccolour:clipboard:cstyle:extkeys:focus:margins:overline:rectfill:strikethrough:sync:title:usstyle";
        let f32a = format!("{f32}:mouse");
        let f33 = format!("{f32a}:osc7");
        let f34 = format!("{f33}:hyperlinks:sixel");
        let f37 = format!("{f34}:progressbar");
        let with_feat = |f: &str| format!("{set_override}set-option|-s|terminal-features[9173]|{f}|;|");

        // tmux 3.7c gets all features through progressbar.
        let set37 = with_feat(&f37);
        assert_eq!(run("xterm-tron", &[]), format!("{set37}new-session|"));
        assert_eq!(run("xterm-tron", &["-L", "work", "a", "-t", "main"]), format!("-L|work|{set37}a|-t|main|"));
        assert_eq!(run("xterm-tron", &["-2u", "-Lwork", "new", "-s", "x"]), format!("-2u|-Lwork|{set37}new|-s|x|"));
        assert_eq!(run("xterm-tron", &["--", "attach-session"]), format!("--|{set37}attach-session|"));

        // Version-gated features never send an unknown feature that would abort tty_parse_features.
        assert_eq!(run_ver("xterm-tron", "tmux 3.6b", &["attach"]), format!("{}attach|", with_feat(&f34)));
        assert_eq!(run_ver("xterm-tron", "tmux next-3.5", &["attach"]), format!("{}attach|", with_feat(&f34)));
        assert_eq!(run_ver("xterm-tron", "tmux 3.4", &["attach"]), format!("{}attach|", with_feat(&f34)));
        assert_eq!(run_ver("xterm-tron", "tmux 3.3a", &["attach"]), format!("{}attach|", with_feat(&f33)));
        assert_eq!(run_ver("xterm-tron", "tmux 3.2a", &["attach"]), format!("{}attach|", with_feat(&f32a)));
        assert_eq!(run_ver("xterm-tron", "tmux 3.2", &["attach"]), format!("{}attach|", with_feat(f32)));
        assert_eq!(run_ver("xterm-tron", "tmux 3.1c", &["attach"]), format!("{set_override}attach|"));
        assert_eq!(run_ver("xterm-tron", "tmux 2.9a", &["attach"]), format!("{set_override}attach|"));

        // tmux 3.8+ preserves terminfo Se and reads all capabilities natively, without set-option injection.
        assert_eq!(run_ver("xterm-tron", "tmux 3.8a", &[]), "|");
        assert_eq!(run_ver("xterm-tron", "tmux 3.8a", &["attach"]), "attach|");
        assert_eq!(run_ver("xterm-tron", "tmux 3.9", &["new", "-s", "x"]), "new|-s|x|");

        // Control mode (-C/-CC), foreground server (-D), help (-h), detached new (-d),
        // read-only attach (-r), non-attaching commands, and other terminals pass through untouched.
        assert_eq!(run("xterm-tron", &["-CC", "attach"]), "-CC|attach|");
        assert_eq!(run("xterm-tron", &["-C", "new"]), "-C|new|");
        assert_eq!(run("xterm-tron", &["-D"]), "-D|");
        assert_eq!(run("xterm-tron", &["-h"]), "-h|");
        assert_eq!(run("xterm-tron", &["new", "-d", "-s", "bg"]), "new|-d|-s|bg|");
        assert_eq!(run("xterm-tron", &["attach", "-r", "-t", "main"]), "attach|-r|-t|main|");
        assert_eq!(run("xterm-tron", &["ls"]), "ls|");
        assert_eq!(run("xterm-tron", &["new-window"]), "new-window|");
        assert_eq!(run("xterm-tron", &["-c", "echo attach"]), "-c|echo attach|");
        assert_eq!(run("tmux-256color", &["attach"]), "attach|");

        // KITTY_WINDOW_ID is stripped so panes do not inherit it into tmux.
        let status = Command::new(wrapper_dir.join("tmux"))
            .args(["ls"])
            .env("TERM", "xterm-tron")
            .env("KITTY_WINDOW_ID", "1")
            .env("FAKE_LOG_KITTY", "1")
            .env("PATH", &path)
            .env("FAKE_LOG", &log)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(std::fs::read_to_string(&log).unwrap().trim_end(), "KITTY=|ls|");
        std::fs::remove_file(&log).unwrap();

        // `-V` is passed straight through without injecting options.
        let status = Command::new(wrapper_dir.join("tmux"))
            .arg("-V")
            .env("TERM", "xterm-tron")
            .env("FAKE_LOG_V", "1")
            .env("PATH", &path)
            .env("FAKE_LOG", &log)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(std::fs::read_to_string(&log).unwrap().trim_end(), "-V|");
        std::fs::remove_file(&log).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }
}
