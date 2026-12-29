<p align="center">
  <img src="dist/dev.tron.Terminal.svg" alt="tron icon" width="128" height="128">
</p>

<h1 align="center">tron</h1>

<p align="center">
  A GPU accelerated terminal emulator written in Rust. Fast first, then beautiful.
</p>

<p align="center">
  <a href="https://github.com/skyline69/tron-terminal/actions/workflows/ci.yml"><img src="https://github.com/skyline69/tron-terminal/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS-4fd6ff" alt="Platforms: Linux and macOS">
  <img src="https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-ff4fd8" alt="License: MIT or Apache-2.0">
</p>

<p align="center">
  <a href="https://github.com/skyline69/tron-terminal/wiki"><b>Documentation</b></a> ·
  <a href="https://github.com/skyline69/tron-terminal/wiki/Installation">Installation</a> ·
  <a href="https://github.com/skyline69/tron-terminal/wiki/Configuration">Configuration</a> ·
  <a href="https://github.com/skyline69/tron-terminal/wiki/Shaders">Shaders</a> ·
  <a href="https://github.com/skyline69/tron-terminal/wiki/Troubleshooting">Troubleshooting</a>
</p>

<img width="1022" height="675" alt="image" src="https://github.com/user-attachments/assets/0d25a6ea-165a-461f-81bd-2afd85ac7cf4" />

- **Fast.** Custom parser and screen model with SIMD friendly fast paths,
  lock-free frame building and frame pacing. Faster than Alacritty and Ghostty
  in the throughput benchmarks below.
- **Good text.** HarfBuzz-grade shaping through `harfrust` with programming
  ligatures, font fallback through fontconfig, color emoji, and box drawing,
  block and Powerline glyphs drawn to fit every cell exactly. Right-to-left
  text (Arabic, Hebrew) is reordered for display, double width and double
  height lines work, and grapheme clusters take their real width (mode 2027).
- **Customizable.** WGSL post-processing shaders, themes, hot reloaded
  configuration and key bindings.
- **Modern protocols.** Kitty graphics (including animation, frame
  composition, relative placements, shared memory and Unicode placeholders),
  kitty keyboard and text sizing protocols, iTerm2 inline images (PNG, JPEG,
  animated GIF), Sixel, synchronized output, OSC 8 hyperlinks, OSC 52
  clipboard, OSC 133 prompt marks, desktop notifications (OSC 9, 99 and 777),
  progress reports (OSC 9;4), styled underlines, true color.
- **Images and video.** `chafa`, `kitten icat`-style tools, `yazi` previews and
  `mpv --vo=kitty` work out of the box.

Linux (Wayland and X11) and macOS are supported. Tabs and splits are out of
scope: use your window manager or a multiplexer.

## Installation

The install script installs tron for the current user, on Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/skyline69/tron-terminal/main/install.sh | bash
```

When the latest release has a prebuilt tron for your system, the script asks
whether to install it, which takes seconds, or to build from source. It
verifies downloads against their SHA-256 checksums. For a build, it checks for
Rust and the build libraries and offers to install what is missing. When tron
is already installed, it compares versions and asks before upgrading,
reinstalling or downgrading. From a checkout, run `./install.sh`.

- **Linux:** the binary goes to `~/.local/bin`, with a desktop entry, icons,
  AppStream metadata and shell completions under `~/.local/share`, so
  application launchers and desktop search (KRunner, GNOME Shell) find tron.
- **macOS:** `tron.app` goes to `/Applications`, where Spotlight and Launchpad
  find it, and `~/.local/bin/tron` links to it.

On macOS, Homebrew installs the app from the latest release:

```sh
brew install --cask skyline69/tap/tron
```

Each [release](https://github.com/skyline69/tron-terminal/releases) also has
packages you can install by hand:

| Package | For |
|---|---|
| `tron-VERSION-macos.dmg` | macOS: open it and drag tron to Applications. Universal (Apple Silicon and Intel) |
| `tron-VERSION-ARCH.AppImage` | Any Linux distribution: make it executable and run it |
| `tron-VERSION-ARCH.flatpak` | Linux with Flatpak: `flatpak install --user tron-VERSION-ARCH.flatpak`. Shells run on the host |
| `tron-VERSION-ARCH-linux.tar.gz`, `-macos.tar.gz` | The binary with `install.sh`, which installs it without Rust |
| `tron-VERSION-ARCH-linux.tar.zst`, `-macos.tar.zst` | The same archive, smaller; `tron update` downloads it |

Linux packages need glibc 2.34 or newer (2021 and later distributions). The
macOS app is not notarized: the first time, open it with right click > Open, or
allow it under System Settings > Privacy & Security.

Options: `--prebuilt` or `--build` choose without asking, `--system` installs
for all users under `/usr/local`, `--prefix DIR` picks another location,
`--ref vX.Y.Z` installs a release (a branch name builds that branch), `--yes`
answers every question and `--uninstall` removes tron again. See
`./install.sh --help`.

To update later, run `tron update` (see [Updates](#updates)).

## Building

Requires Rust 1.99 or newer. `tic` from ncurses is used at runtime to install
the bundled terminfo entry.

On Linux, install the development files for Wayland, xkbcommon and fontconfig:

```sh
# Fedora
sudo dnf install wayland-devel libxkbcommon-devel fontconfig-devel ncurses
# Debian / Ubuntu
sudo apt install libwayland-dev libxkbcommon-dev libfontconfig-dev ncurses-bin
```

macOS needs nothing beyond the Xcode command line tools; `tic` ships with the
system. Rendering goes through Metal.

```sh
cargo build --release
./target/release/tron
```

A desktop entry and icon live in `dist/`.

## Usage

```
tron [OPTIONS] [COMMAND]

  -e, --command <PROGRAM>...     Run a program instead of the shell
  -d, --working-directory <DIR>  Start in this directory
      --config-dir <DIR>         Use this configuration directory
      --startup                  Show the startup screen: welcome, setup and tour
  tron settings                  Change settings with a live preview
  tron themes | shaders | keys   Preview themes or shaders, show the key bindings
  tron agents                    Configure per-agent themes and shaders with a live preview
  tron tour | credits | about    Take the tour, show credits or the version
  tron completions <SHELL>       Print shell completions (bash, zsh, fish, ...)
```

Run inside a tron window, `tron settings` and the other tab commands open that
tab of the startup screen right in the window; elsewhere they open a new
window. Every tron window has the `tron` command on its `PATH`, whether tron
came from the disk image, an AppImage, a Flatpak or the install script.

The startup screen opens by itself the first time tron starts. Set
`startup = false` to never show it, or `startup = true` to show it every time.

### Default key bindings

| Keys | Action |
|---|---|
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste |
| `Shift+Insert`, middle click | Paste the primary selection |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Font size bigger / smaller / reset |
| `Shift+PageUp` / `Shift+PageDown` | Scroll a page |
| `Shift+Home` / `Shift+End` | Scroll to top / bottom |
| `Ctrl+Shift+F` | Search scrollback (Enter older, Shift+Enter newer, Alt+R/Ctrl+R regex, Alt+C case, Esc close) |
| `Ctrl+Shift+Z` / `Ctrl+Shift+X` | Scroll to the previous / next shell prompt |
| `Ctrl+Shift+G` | Select the output of the last command |
| `Ctrl+Shift+N` | New window in the current directory |
| `Ctrl+Shift+,` | Reload configuration |
| `Ctrl+Shift+Backspace` | Delete the line before the cursor (sends `Ctrl+U`) |
| `Ctrl+Shift+Left` / `Ctrl+Shift+Right` | Go to the beginning / end of the line (sends Home / End) |
| `Ctrl+Shift+I` | Open the [inspector](#inspector) |
| `Ctrl+click` | Open a link |

On macOS the defaults use Command instead: `Cmd+C` / `Cmd+V`, `Cmd+=` /
`Cmd+-` / `Cmd+0`, `Cmd+F` search, `Cmd+K` clear scrollback, `Cmd+Up` /
`Cmd+Down` previous / next prompt, `Cmd+Shift+Up` select command output,
`Cmd+N` new window, `Cmd+Option+I` inspector, `Cmd+,` reload configuration, `Cmd+Backspace` delete the
line, `Cmd+Left` / `Cmd+Right` beginning / end of the line and `Cmd+click` to
open a link. Option types special characters unless `option_as_alt` under `[window]`
is `left`, `right` or `both`. The shell starts as a login shell, like in
Terminal.app, and middle click pastes tron's own selection.

Mouse: drag to select, double click for words, triple click for lines,
`Alt`+drag for a block, `Shift`+click to extend. Hold `Shift` to select text in
applications that use the mouse. Dropping files inserts their shell-quoted
paths.

The kitty keyboard protocol reports alternate and base layout keys, keypad
keys and the Hyper modifier; application keypad mode and SGR-Pixels mouse
reports (mode 1016) work too. The clipboard and primary selection work on
Wayland and X11.

### Environment

Programs in tron see `TERM_PROGRAM=tron` and `KITTY_WINDOW_ID`, so tools that
look for kitty before using the kitty graphics protocol (Codex pets, image
viewers) use it. Variables from a tmux session or another terminal tron was
started from, such as `TMUX`, are removed.

### Accessibility

tron exposes the screen to screen readers such as Orca over AT-SPI, and to
VoiceOver on macOS. Set
`TRON_ACCESSIBILITY=0` to turn it off.

## Configuration

tron reads `~/.config/tron/config.toml` (the XDG config directory, also on
macOS) and applies
changes while running. The first launch writes the documented
[`examples/config.toml`](examples/config.toml) there. Every key is optional.

The startup screen (`tron --startup`) previews and saves themes, shaders and
settings. Run inside a tron window, it opens in that window.

```
~/.config/tron/
  config.toml           configuration
  themes/<name>.toml    color themes, selected with theme = "<name>"
  shaders/<name>.wgsl   post-processing shaders
```

Built-in themes: `tron` (default), `tron-light` and about 460 more from
[iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes),
named in lower case with hyphens (`catppuccin-mocha`, `gruvbox-dark`,
`tokyonight-storm`, ...). Every shader in [`examples/shaders`](examples/shaders)
is built in too, including WGSL ports of Shadertoy and Ghostty shaders and of
[sahaj-b/ghostty-cursor-shaders](https://github.com/sahaj-b/ghostty-cursor-shaders),
so `files = ["crt.wgsl"]` works without copying anything; a file of the same
name in `shaders/` takes precedence. The startup screen's Credits tab and
[`examples/shaders/README.md`](examples/shaders/README.md) list their authors
and licenses.

Scrolling steps by whole lines. Turn on smooth scrolling for pixel-precise
scrolling that eases the view into place:

```toml
[scrollback]
smooth = true
smooth_ms = 80    # 0 follows the input without easing
```

Text fades out at the top and bottom edges while history continues past them,
and the fades ease in and out as you scroll. Full screen programs (vim, tmux,
htop) draw on the alternate screen, which never fades. Turn it off with
`fade_edges = false` under `[scrollback]`.

Key bindings override the defaults:

```toml
[keybindings]
"ctrl+shift+c" = "none"            # remove a default
"alt+enter" = "new_window"
"ctrl+shift+k" = "clear_scrollback"
"super+u" = "text:\u0015"    # send Ctrl+U to the application
"alt+h" = "key:home"         # send the Home key to the application
```

Actions: `copy`, `paste`, `paste_selection`, `increase_font_size`,
`decrease_font_size`, `reset_font_size`, `scroll_line_up`, `scroll_line_down`,
`scroll_page_up`, `scroll_page_down`, `scroll_to_top`, `scroll_to_bottom`,
`clear_scrollback`, `scroll_to_previous_prompt`, `scroll_to_next_prompt`,
`select_command_output`, `copy_command_output`, `search`, `new_window`,
`reload_config`, `inspector`, `text:...`, `key:...` (`home`, `end`, `left`,
`enter`, ...), `none`.

### Inspector

`Ctrl+Shift+I` (`Cmd+Option+I` on macOS) opens the inspector: a second window
that reads the terminal it belongs to, with five tabs.

| Tab | What it shows |
| --- | --- |
| Terminal | Grid and cell size, history and viewport, cursor, the selection, the shell and its directory, and every mode applications have set |
| Renderer | Frame times, the GPU and surface, the quads of a frame, the glyph atlases and caches, and the shader chain |
| I/O | Bytes between the shell and the window with a throughput graph, what the parser made of them, and the sequences tron ignores |
| Input | Keys with the bytes or the action they ran, modifiers, the pointer's cell and mouse reporting |
| Theme | The palette, the named colors, the font and its metrics |

`PAUSE` freezes the readings, `Esc` closes the window. While it is open the
terminal keeps the sequences it ignores, which it otherwise only counts.

### Shaders

Shaders run on the rendered terminal, in the order listed in
`[shader] files`. Each file defines one function:

```wgsl
fn shade(uv: vec2<f32>, frag_coord: vec2<f32>) -> vec4<f32> {
    let color = terminal(uv);            // the rendered terminal
    let scanline = 0.9 + 0.1 * sin(frag_coord.y * 3.14159);
    return vec4<f32>(color.rgb * scanline, color.a);
}
```

`terminal(uv)` samples the rendered terminal. `previous(uv)` samples the
final image of the previous frame, for trails and afterglow effects.
`terminal_blur(uv, radius)` samples the terminal blurred over about `radius`
pixels from smaller copies, so glows need a few samples instead of a loop over
the neighborhood. A shader that defines `fn blur_source(color: vec4<f32>) ->
vec4<f32>` blurs what it returns for each pixel instead, such as only the bright
parts for a bloom.

Available inputs on the `tron` uniform: `resolution`, `time`, `frame`,
`cursor` (x, y, width, height in pixels), `previous_cursor` and
`cursor_change_time` (for cursor trails), `cell_size`, `focused` and
`background`. Shaders that read `tron.time` or `tron.frame` redraw every
frame, and with `[shader] pause_after` pause after that many seconds without
input or output. Shaders that read `tron.cursor_change_time` redraw after the
cursor moves for as long as they declare with
`const TRON_CURSOR_DURATION: f32 = 0.2;`, or for a second without it.
Examples: CRT, bloom, cursor glow, cursor trail and
afterglow in [`examples/shaders`](examples/shaders). Compiled pipelines are
cached in `~/.cache/tron`.

## Shell integration

When the shell marks prompts with OSC 133, tron clears and lets the shell
redraw its prompt on resize, `Ctrl+Shift+Z` and `Ctrl+Shift+X` jump between
prompts, `Ctrl+Shift+G` selects the output of the last command (or of the
command at the top of the view after jumping), and `OSC 133;D;<code>` exit codes
appear as green or red ticks in the left margin (`[scrollback] exit_marks`), with
a subtle tint on the selected command block (`command_highlight`) and optional
horizontal dividers above prompts (`command_dividers`).
fish 4 sends the marks out of the box. For bash and zsh:

```sh
# bash (~/.bashrc)
PS0='\e]133;C\e\\'
PS1='\[\e]133;D\e\\\e]133;A\e\\\]'"$PS1"'\[\e]133;B\e\\\]'

# zsh (~/.zshrc)
precmd() { print -n '\e]133;D\e\\\e]133;A\e\\' }
preexec() { print -n '\e]133;C\e\\' }
```

## Notifications

Applications can show desktop notifications with OSC 9, OSC 777 (`notify`)
and kitty's OSC 99. On Linux, tron runs `notify-send`. On macOS, `tron.app`
sends native `UNUserNotificationCenter` banners (with tron's icon and
click-to-focus for the originating window); bare binaries outside a `.app`
bundle (such as `target/debug/tron`) fall back to `osascript`. Use
`cargo xtask macos-bundle --run` to test native banners from a dev build.

By default, notifications show only while the window is unfocused. Coding
agent harnesses also notify once per turn via explicit OSC notifications,
OSC 9;4 progress completion, unfocused bells, or output going quiet after
working (`[harness] idle_notify`, `idle_seconds`, and `notify_on`). Exit
notices fire only when the harness process group actually exits, never on
tmux pane switches or detaches.

```sh
printf '\e]777;notify;Build;finished\e\\'
```

See `[notifications]` and `[harness]` in the example config.

## Updates

Once a day at most, tron asks GitHub for the latest release, with `curl`.
When a newer one is out, a notice in the bottom right corner of each window
offers to open its release page, to close the notice until tron starts
again, or to not show it again for that release. Set `check = false` under
`[updates]` to never ask.

`tron update` installs the latest release in place of a tron that
`install.sh` installed, or of the AppImage it runs from. It reads the release's
version and checksums from its `SHA256SUMS`, without the GitHub API and its
rate limit, downloads the archive over several connections at once, verifies
it and unpacks it in memory. It checks that the new binary runs before it
replaces anything, writes only the files whose contents changed, renders icons
and refreshes the desktop caches only when they changed, and then shows what
changed since your version. Windows that are open keep running the old version
until you restart tron. An installation under `/usr/local` is installed through
`sudo`.

```sh
tron update             # install the latest release
tron update --check     # only tell whether one is out
tron update --to 0.4.6  # install that release, also to go back
tron update --force     # install again, as when files were deleted
```

Flatpak, Homebrew and cargo installs are updated the way they were installed.

## Remote hosts

tron sets `TERM=xterm-tron`. Remote hosts rarely have that terminfo entry,
so tron puts an `ssh` wrapper first in the shell's `PATH`. Before the first
interactive session (or `ssh -t host command`), the wrapper copies the entry
to `~/.terminfo` there with `tic` over a short, user-owned `ControlPath`
socket, then opens the session over the same connection so you authenticate
once. Hosts that have the entry are remembered in `ssh-terminfo-hosts` in the
data directory; stale per-user entries are refreshed when the terminfo hash
changes without shadowing system-wide entries. Forwarding flags (`-L`, `-R`,
`-D`) are omitted from the probe connection, and `RemoteCommand` /
`RequestTTY no` sessions, hosts without `tic`, and non-interactive uses like
`scp` or `ssh host command` get `TERM=xterm-256color`. Nothing in
`~/.ssh/config` changes.

Remote `OSC 7` directory reports keep their hostname so remote paths never
hijack local `New Window`, the macOS proxy icon, or relative `file:line` links,
and stale remote paths clear when returning to the local shell.

Other tools that carry `TERM` elsewhere, like `docker exec` or `sudo` into a
minimal system, still need the entry copied, or `term = "xterm-256color"`
under `[shell]`:

```sh
infocmp -x xterm-tron | ssh host 'mkdir -p ~/.terminfo && tic -x -o ~/.terminfo /dev/stdin'
```

## tmux

tron's `xterm-tron` terminfo entry and `XTGETTCAP` replies advertise true
color, Sixel, styled and colored underlines, strikethrough, overline, OSC 8
hyperlinks, OSC 9;4 progress bars, OSC 12 cursor color, OSC 52 clipboard
(up to 4 MiB, unpadded or wrapped base64), synchronized output, `DECSLRM`
margins (`mode 69`), `DECFRA` rectangle fill, and `modifyOtherKeys`.

A `tmux` wrapper in the shell's `PATH` injects both the cursor reset override
and `terminal-features` (on tmux 3.2+) before tmux attaches the window:

```tmux
set -as terminal-overrides ',xterm-tron:Se=\E[0 q'
set -as terminal-features ',xterm-tron:256:RGB:bpaste:ccolour:clipboard:cstyle:extkeys:focus:hyperlinks:margins:osc7:overline:progressbar:rectfill:sixel:strikethrough:sync:title:usstyle'
```

tmux reads these options only when a client attaches, so clients attached
before this, or started outside tron's shell, need the lines in `~/.tmux.conf`,
then a new attach. For `OSC 9`, `OSC 99`, and `OSC 777` notifications from
inside tmux panes, enable `set -g allow-passthrough on` in `~/.tmux.conf`.

## Performance

`cat` of large files at 100x30 on Fedora, Wayland, Ryzen 7 3700X, RTX 2070
SUPER, each terminal with its default settings. Median of nine runs with
`cargo xtask bench e2e --cpus 0-7` and `startup --cpus 0-7`, lower is better.

| Workload | tron | Alacritty 0.17 | Ghostty 1.4 |
|---|---|---|---|
| Plain ASCII, 54 MiB | 690 ms | 752 ms | 730 ms |
| True color SGR, 44 MiB | 562 ms | 589 ms | 1157 ms |
| Unicode and CJK, 31 MiB | 340 ms | 403 ms | 379 ms |
| Launch until a command runs | 36 ms | 119 ms | 385 ms |

Headless parser throughput (about 520 MiB/s plain ASCII, 278 MiB/s true
color SGR, 187 MiB/s Unicode on the same machine):
`cargo run --release -p tron-core --example throughput`. Per-frame cell
snapshot, shaping, and GPU staging (`cargo xtask bench cells`) runs in
394 ns idle / 18 µs per 1-line scroll at 100x30 (609 ns idle / 18.5 µs
per 1-line scroll at 240x70).

Measuring:

```sh
cargo xtask bench e2e        # the `cat` workloads above, in each installed terminal
cargo xtask bench startup    # launch until a command in the terminal runs
cargo xtask bench headless   # parser throughput, no window
cargo xtask bench cells      # snapshot, cell build and upload per frame (criterion)
```

`e2e` and `startup` run every terminal with its default settings, check the
grid is 100x30 and append results to `target/bench/history.csv`. `--tron PATH`
measures another tron build, `--runs`, `--terminals` and `--cases` narrow a run.
Timings fall into two clusters depending on which cores the scheduler picks;
`--cpus 0-7` (physical cores, no SMT siblings, on an 8-core CPU) keeps them in one
for comparing builds.

## Architecture

| Crate | Purpose |
|---|---|
| `tron-core` | Parser, grid, scrollback, reflow, selection, search, images, terminal state. No GPU or window code. |
| `tron-font` | Font discovery and fallback, shaping, rasterization, generated box drawing glyphs. |
| `tron-render` | wgpu renderer: instanced cells, glyph atlases, images, post-processing. |
| `tron-pty` | Pseudo terminal and child process. |
| `tron-config` | Configuration, themes, key bindings, hot reload. |
| `tron` | The application: window, input, clipboard, terminfo. |

Development: `cargo nextest run --workspace` and
`cargo clippy --workspace --all-targets`.

Releasing: bump `version` in `Cargo.toml` and push to the `release` branch. The
release workflow builds the archives, tags `vX.Y.Z` and publishes a GitHub
release with notes and a `CHANGELOG.md` generated by
[git-cliff](https://git-cliff.org) from `cliff.toml`.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Third-party works keep their own licenses:

- Shaders in [`examples/shaders`](examples/shaders) that are ported from other
  authors carry the license stated in each file and listed in
  [`examples/shaders/README.md`](examples/shaders/README.md). Several are
  CC BY-NC-SA, which allows non-commercial use only and requires derivatives
  to use the same license, and some come from sources that state no license.
  They are built into the tron binary.
- The built-in color themes come from
  [iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes)
  (MIT); each theme's copyright belongs to its author.
