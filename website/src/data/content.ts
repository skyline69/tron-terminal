export interface InstallMethod {
  readonly id: string;
  readonly label: string;
  readonly command: string;
  readonly caption: string;
  readonly detail: string;
}

export interface BenchmarkRow {
  readonly workload: string;
  readonly note: string;
  readonly tronMs: number;
  readonly alacrittyMs: number;
  readonly ghosttyMs: number;
}

export interface CapabilityItem {
  readonly title: string;
  readonly body: string;
  readonly detail: string;
}

export interface CodeTab {
  readonly id: string;
  readonly label: string;
  readonly filename: string;
  readonly caption: string;
  readonly lines: readonly CodeLine[];
}

export interface CodeToken {
  readonly kind: "plain" | "kw" | "fn" | "str" | "num" | "comment" | "type";
  readonly text: string;
}

export type CodeLine = readonly CodeToken[];

export interface CrateEntry {
  readonly name: string;
  readonly role: string;
}

export interface VerificationLayer {
  readonly tool: string;
  readonly target: string;
  readonly scope: string;
}

export const SITE = {
  name: "tron",
  version: "0.5.4",
  author: "Ö. Efe D.",
  authorUrl: "https://github.com/skyline69",
  repoUrl: "https://github.com/skyline69/tron-terminal",
  releasesUrl: "https://github.com/skyline69/tron-terminal/releases",
  wikiUrl: "https://github.com/skyline69/tron-terminal/wiki",
  shadersUrl: "https://github.com/skyline69/tron-terminal/wiki/Shaders",
  configUrl: "https://github.com/skyline69/tron-terminal/wiki/Configuration",
  troubleshootingUrl: "https://github.com/skyline69/tron-terminal/wiki/Troubleshooting",
  title: "tron | GPU terminal emulator in Rust",
  description:
    "tron is a GPU-accelerated Rust terminal emulator for Linux and macOS. Starts in 5 ms with wgpu shaders, harfrust shaping, Kitty graphics, and formal proofs.",
  ogImagePath: "/og-card.png",
  ogImageWidth: 1200,
  ogImageHeight: 630,
  ogImageAlt:
    "tron terminal emulator preview showing the Bayer-dithered cyan, magenta, and gold vortex behind the headline Run your shell on the GPU.",
  accentColorHex: "#4fd6ff",
  accentColorInt: 0x4fd6ff,
} as const;

export const HERO = {
  headline: "Run your shell on the GPU",
  subline:
    "tron is a Rust terminal emulator for Linux and macOS. It opens in 5 ms and stays out of your way.",
  ctaLabel: "Install tron",
  ctaHref: "#install",
} as const;

export const INSTALL_METHODS: readonly InstallMethod[] = [
  {
    id: "script",
    label: "Install script",
    command:
      "curl -fsSL https://raw.githubusercontent.com/skyline69/tron-terminal/main/install.sh | bash",
    caption: "Linux and macOS user install command",
    detail:
      "Downloads a SHA-256 verified binary when a release matches your machine, or offers to compile from source. Run tron update later to upgrade in place.",
  },
  {
    id: "homebrew",
    label: "Homebrew",
    command: "brew install --cask skyline69/tap/tron",
    caption: "macOS Homebrew cask install command",
    detail:
      "Installs the universal tron.app bundle for Apple Silicon and Intel into /Applications and links tron onto your PATH.",
  },
  {
    id: "source",
    label: "Build from source",
    command: "cargo build --release\n./target/release/tron",
    caption: "Build tron from a git checkout with Cargo",
    detail:
      "Needs Rust 1.99 or newer. macOS builds with Xcode command line tools and renders through Metal; Linux needs development headers for Wayland, xkbcommon, and fontconfig.",
  },
];

export const BENCHMARKS: readonly BenchmarkRow[] = [
  {
    workload: "Launch until a command runs",
    note: "Cold start to first shell command",
    tronMs: 5,
    alacrittyMs: 134,
    ghosttyMs: 337,
  },
  {
    workload: "Unicode and CJK, 31 MiB",
    note: "Wide glyphs and UTF-8 parsing",
    tronMs: 329,
    alacrittyMs: 462,
    ghosttyMs: 401,
  },
  {
    workload: "True color SGR, 44 MiB",
    note: "24-bit color escape sequences",
    tronMs: 511,
    alacrittyMs: 661,
    ghosttyMs: 1161,
  },
  {
    workload: "Plain ASCII, 54 MiB",
    note: "Bulk throughput at 100x30",
    tronMs: 624,
    alacrittyMs: 844,
    ghosttyMs: 769,
  },
];

export const CAPABILITIES: readonly CapabilityItem[] = [
  {
    title: "Text that fits the cell grid",
    body: "harfrust handles HarfBuzz-grade shaping, programming ligatures, font fallback through fontconfig, and right-to-left Arabic or Hebrew rows. Box drawing, block elements, and Powerline glyphs are drawn geometrically to the exact cell size so seams do not split at fractional scales.",
    detail: "Unicode grapheme mode 2027, double-width and double-height lines, variable font axes.",
  },
  {
    title: "Images, video, and current protocols",
    body: "Kitty graphics work with animation, frame composition, relative placements, shared memory, and Unicode placeholders. Inline iTerm2 images and Sixel work too, so yazi previews, chafa, and mpv --vo=kitty run out of the box.",
    detail: "Synchronized output (?2026), kitty keyboard, OSC 8 links, OSC 52 clipboard, OSC 133 prompt marks, OSC 9;4 progress bars.",
  },
  {
    title: "42 built-in shaders and 460+ themes",
    body: "Post-processing shaders run in wgpu right after cells draw. Pick from built-in files like dither.wgsl, crt.wgsl, bloom.wgsl, and cursor-trail.wgsl, or drop your own .wgsl pass into ~/.config/tron/shaders/ and watch it hot reload.",
    detail: "Built-in tron and tron-light themes plus iTerm2 color schemes, with automatic OS light and dark switching.",
  },
  {
    title: "Live inspector and coding agent support",
    body: "Press Ctrl+Shift+I (Cmd+Option+I on macOS) to open a 5-tab inspector showing frame times, glyph atlases, I/O throughput, raw input bytes, and active palette values. When coding agents like claude, codex, opencode, gemini, or agy run in a window, tron tracks idle turns, sends native notifications, and can switch themes or shaders per agent.",
    detail: "Works inside tmux panes too, and fires exit notices only when the agent process exits.",
  },
  {
    title: "SSH and tmux without dotfile chores",
    body: "Thin wrappers on PATH copy the xterm-tron terminfo to remote hosts on your first interactive SSH session over a shared ControlPath socket, so you authenticate once and ~/.ssh/config never changes. On tmux 3.2+, the wrapper injects true color, hyperlink, Sixel, and cursor overrides before attaching.",
    detail: "Remote OSC 7 paths keep their hostname so remote directories never hijack local new windows.",
  },
  {
    title: "Screen readers and formal verification",
    body: "AccessKit exposes the live terminal buffer to Orca over AT-SPI on Linux and to VoiceOver on macOS. On the safety side, lock-free frame handoff, redraw scheduling, and tmux control mode are model checked in TLA+, while pure grid, ring-buffer, and paste kernels carry machine-checked Lean 4 proofs.",
    detail: "20 Lean 4 theorems (0 sorry), 15 Kani harnesses, Loom thread interleaving tests, Miri checks, and 3 libFuzzer targets.",
  },
];

export const CODE_TABS: readonly CodeTab[] = [
  {
    id: "wgsl-basic",
    label: "scanlines.wgsl",
    filename: "~/.config/tron/shaders/scanlines.wgsl",
    caption: "Minimal 5-line WGSL scanline shader for tron",
    lines: [
      [
        { kind: "kw", text: "fn " },
        { kind: "fn", text: "shade" },
        { kind: "plain", text: "(uv: " },
        { kind: "type", text: "vec2<f32>" },
        { kind: "plain", text: ", frag_coord: " },
        { kind: "type", text: "vec2<f32>" },
        { kind: "plain", text: ") -> " },
        { kind: "type", text: "vec4<f32>" },
        { kind: "plain", text: " {" },
      ],
      [
        { kind: "plain", text: "    " },
        { kind: "kw", text: "let " },
        { kind: "plain", text: "color = " },
        { kind: "fn", text: "terminal" },
        { kind: "plain", text: "(uv);" },
      ],
      [
        { kind: "plain", text: "    " },
        { kind: "kw", text: "let " },
        { kind: "plain", text: "scanline = " },
        { kind: "num", text: "0.9" },
        { kind: "plain", text: " + " },
        { kind: "num", text: "0.1" },
        { kind: "plain", text: " * " },
        { kind: "fn", text: "sin" },
        { kind: "plain", text: "(frag_coord.y * " },
        { kind: "num", text: "3.14159" },
        { kind: "plain", text: ");" },
      ],
      [
        { kind: "plain", text: "    " },
        { kind: "kw", text: "return " },
        { kind: "type", text: "vec4<f32>" },
        { kind: "plain", text: "(color.rgb * scanline, color.a);" },
      ],
      [{ kind: "plain", text: "}" }],
    ],
  },
  {
    id: "wgsl-dither",
    label: "dither.wgsl",
    filename: "examples/shaders/dither.wgsl",
    caption: "Built-in 4x4 Bayer ordered dithering shader in WGSL",
    lines: [
      [
        { kind: "comment", text: "// Packed 4x4 Bayer matrix from examples/shaders/dither.wgsl" },
      ],
      [
        { kind: "kw", text: "const " },
        { kind: "plain", text: "bayerPattern = " },
        { kind: "type", text: "array<i32, 4>" },
        { kind: "plain", text: "(" },
        { kind: "num", text: "0x0514" },
        { kind: "plain", text: ", " },
        { kind: "num", text: "0xC4E6" },
        { kind: "plain", text: ", " },
        { kind: "num", text: "0x3B19" },
        { kind: "plain", text: ", " },
        { kind: "num", text: "0xF7D5" },
        { kind: "plain", text: ");" },
      ],
      [{ kind: "plain", text: "" }],
      [
        { kind: "kw", text: "fn " },
        { kind: "fn", text: "getBayer" },
        { kind: "plain", text: "(x: " },
        { kind: "type", text: "i32" },
        { kind: "plain", text: ", y: " },
        { kind: "type", text: "i32" },
        { kind: "plain", text: ") -> " },
        { kind: "type", text: "f32" },
        { kind: "plain", text: " {" },
      ],
      [
        { kind: "plain", text: "    " },
        { kind: "kw", text: "return " },
        { kind: "type", text: "f32" },
        { kind: "plain", text: "((bayerPattern[y & " },
        { kind: "num", text: "3" },
        { kind: "plain", text: "] >> " },
        { kind: "type", text: "u32" },
        { kind: "plain", text: "((x & " },
        { kind: "num", text: "3" },
        { kind: "plain", text: ") << " },
        { kind: "num", text: "2u" },
        { kind: "plain", text: ")) & " },
        { kind: "num", text: "0xF" },
        { kind: "plain", text: ") * (" },
        { kind: "num", text: "1.0" },
        { kind: "plain", text: " / " },
        { kind: "num", text: "16.0" },
        { kind: "plain", text: ");" },
      ],
      [{ kind: "plain", text: "}" }],
      [{ kind: "plain", text: "" }],
      [
        { kind: "kw", text: "fn " },
        { kind: "fn", text: "shade" },
        { kind: "plain", text: "(uv: " },
        { kind: "type", text: "vec2<f32>" },
        { kind: "plain", text: ", frag_coord: " },
        { kind: "type", text: "vec2<f32>" },
        { kind: "plain", text: ") -> " },
        { kind: "type", text: "vec4<f32>" },
        { kind: "plain", text: " {" },
      ],
      [
        { kind: "plain", text: "    " },
        { kind: "kw", text: "let " },
        { kind: "plain", text: "color = " },
        { kind: "fn", text: "terminal" },
        { kind: "plain", text: "(uv).rgb;" },
      ],
      [
        { kind: "plain", text: "    " },
        { kind: "kw", text: "let " },
        { kind: "plain", text: "t = " },
        { kind: "fn", text: "getBayer" },
        { kind: "plain", text: "(" },
        { kind: "type", text: "i32" },
        { kind: "plain", text: "(frag_coord.x), " },
        { kind: "type", text: "i32" },
        { kind: "plain", text: "(frag_coord.y));" },
      ],
      [
        { kind: "plain", text: "    " },
        { kind: "kw", text: "return " },
        { kind: "type", text: "vec4<f32>" },
        { kind: "plain", text: "(" },
        { kind: "fn", text: "floor" },
        { kind: "plain", text: "(color * " },
        { kind: "num", text: "2.0" },
        { kind: "plain", text: " + t) * " },
        { kind: "num", text: "0.5" },
        { kind: "plain", text: ", " },
        { kind: "num", text: "1.0" },
        { kind: "plain", text: ");" },
      ],
      [{ kind: "plain", text: "}" }],
    ],
  },
  {
    id: "toml-config",
    label: "config.toml",
    filename: "~/.config/tron/config.toml",
    caption: "Hot-reloaded tron configuration for shaders, contrast, and agents",
    lines: [
      [{ kind: "kw", text: "theme_dark" }, { kind: "plain", text: " = " }, { kind: "str", text: '"tron"' }],
      [{ kind: "kw", text: "theme_light" }, { kind: "plain", text: " = " }, { kind: "str", text: '"tron-light"' }],
      [{ kind: "plain", text: "" }],
      [{ kind: "type", text: "[colors]" }],
      [{ kind: "kw", text: "minimum_contrast" }, { kind: "plain", text: " = " }, { kind: "num", text: "4.5" }],
      [{ kind: "plain", text: "" }],
      [{ kind: "type", text: "[shader]" }],
      [
        { kind: "kw", text: "files" },
        { kind: "plain", text: " = [" },
        { kind: "str", text: '"dither.wgsl"' },
        { kind: "plain", text: ", " },
        { kind: "str", text: '"cursor-trail.wgsl"' },
        { kind: "plain", text: "]" },
      ],
      [{ kind: "kw", text: "fps" }, { kind: "plain", text: " = " }, { kind: "num", text: "30" }],
      [{ kind: "kw", text: "pause_after" }, { kind: "plain", text: " = " }, { kind: "num", text: "8" }],
      [{ kind: "plain", text: "" }],
      [{ kind: "type", text: "[harness.shaders]" }],
      [
        { kind: "kw", text: "claude" },
        { kind: "plain", text: " = [" },
        { kind: "str", text: '"bloom.wgsl"' },
        { kind: "plain", text: "]" },
      ],
    ],
  },
];

export const CRATES: readonly CrateEntry[] = [
  {
    name: "tron-core",
    role: "VT parser, grid, scrollback, reflow, selection, search, Kitty/Sixel images, and terminal state. Zero GPU or window dependencies.",
  },
  {
    name: "tron-font",
    role: "Font discovery and fallback, harfrust shaping, swash rasterization, and pixel-aligned box drawing glyphs.",
  },
  {
    name: "tron-render",
    role: "wgpu renderer: instanced cells, glyph atlases, inline images, and WGSL post-processing chain.",
  },
  {
    name: "tron-pty",
    role: "Pseudo-terminal allocation and child shell process management.",
  },
  {
    name: "tron-config",
    role: "TOML parsing, 460+ built-in themes, key bindings, and live file watching.",
  },
  {
    name: "tron-inspect",
    role: "Live 5-tab inspector window powered by egui over wgpu.",
  },
  {
    name: "tron-startup",
    role: "First-run welcome screen, interactive theme and shader previews, and guided tour.",
  },
  {
    name: "tron",
    role: "Application binary: windowing, input, clipboard, accessibility, ssh/tmux wrappers, and terminfo.",
  },
];

export const VERIFICATION_LAYERS: readonly VerificationLayer[] = [
  {
    tool: "TLA+",
    target: "4 models",
    scope: "Lock-ordering, fair-unlock snapshot handoff, PTY pipe handoff, per-session redraw liveness, and tmux -CC invariants.",
  },
  {
    tool: "Lean 4",
    target: "25 theorems, 0 sorry",
    scope: "Scroll/scrollback snapshots, slab-ring reclamation, deferred clear, GPU ring rotation & bit-packing, Row::occupied, paste sanitization, and blink holds.",
  },
  {
    tool: "Kani",
    target: "18 harnesses",
    scope: "Bounded model checking across tron-core, tron-render, and tron.",
  },
  {
    tool: "Loom + Miri",
    target: "Concurrency & UB",
    scope: "Exhaustive SyncHandoff and PtyPipe thread interleavings and stacked-borrows checks on unsafe paths.",
  },
  {
    tool: "libFuzzer",
    target: "3 targets",
    scope: "Continuous fuzzing of VT terminal bytes, Sixel streams, and graphics protocol payloads.",
  },
];
