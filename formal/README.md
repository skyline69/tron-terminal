# Formal Verification and Safety Suite

This directory holds the formal specifications and proofs backing `tron-terminal`, alongside the Rust-level Kani, Loom, proptest, Miri, and libFuzzer suites in the workspace crates.

## Layers

1. **TLA+ (`formal/tla/`)** — Exhaustive state-space model checking (safety + liveness) with TLC:
   - `SyncHandoff.tla` / `SyncHandoff.cfg`: Lock-ordering, fair-unlock `ui_waiting` handoff, no-torn-snapshot, and progress properties of the `pty-parser` <-> UI `SyncHandoff` protocol in `crates/tron/src/main.rs`.
   - `RedrawScheduler.tla` / `RedrawScheduler.cfg`: Bounded-liveness proof that dirty frames are always eventually presented under per-session `proxy_wake_up` gating, frame pacing, early `is_gpu_busy()` bail, overdue `wake_at`, and `?2026` sync deferral.
   - `TmuxControl.tla` / `TmuxControl.cfg`: State-machine invariants for tmux `-CC` control mode (block framing, active window/pane validity, closed-pane pruning, clean detach).
   - `PtyPipe.tla` / `PtyPipe.cfg`: Byte conservation, zero lost wakeups, and eventual clean exit for the `pty-reader` <-> `pty-parser` transition-only condvar handoff (`parser_waiting` / `reader_waiting`) in `crates/tron/src/main.rs`.

   Run with TLC (`tla2tools.jar` + Java 17+):
   ```sh
   java -XX:+UseParallelGC -cp /path/to/tla2tools.jar tlc2.TLC -workers auto -metadir /tmp/tlc-sync -config formal/tla/SyncHandoff.cfg formal/tla/SyncHandoff.tla
   java -XX:+UseParallelGC -cp /path/to/tla2tools.jar tlc2.TLC -workers auto -metadir /tmp/tlc-redraw -config formal/tla/RedrawScheduler.cfg formal/tla/RedrawScheduler.tla
   java -XX:+UseParallelGC -cp /path/to/tla2tools.jar tlc2.TLC -workers auto -metadir /tmp/tlc-tmux -config formal/tla/TmuxControl.cfg formal/tla/TmuxControl.tla
   java -XX:+UseParallelGC -cp /path/to/tla2tools.jar tlc2.TLC -workers auto -metadir /tmp/tlc-pipe -config formal/tla/PtyPipe.cfg formal/tla/PtyPipe.tla
   ```

2. **Lean 4 (`formal/lean/TronProofs.lean`)** — 25 machine-checked theorems (zero `sorry`, standard axioms only) covering pure algorithmic kernels:
   - Exact pointwise equivalence of signed incremental `region_scroll` + `Snapshot` reconstruction against the live grid.
   - Exact pointwise equivalence of incremental scrollback `Terminal::snapshot` (`viewport_delta` + `live_since`) and zero-copy stationary scrollback reuse.
   - Ring-buffer slot bijectivity/bounds, forward & reverse GPU ring rotation slot preservation, branchless WGSL ring wrap equivalence, signed `shiftCursorUp` / `shiftCursorDown` bounds, and 32-bit `packKindSlotBorn` (`kind`/`slot`/`born`) bit-packing roundtrip (`crates/tron-render/src/cells.rs`).
   - `Row::occupied` trailing-blank invariant across `reset`, `touch`, `copy_from_padded`, and `erase(BLANK)`, deferred bottom-row clear equivalence, and slab-ring scrollback bump allocation & front-slab reclamation safety (`crates/tron-core/src/grid.rs`).
   - Termination and completeness of iterative bracketed-paste sanitization.
   - Orthogonality, jitter suppression, and per-burst boundedness of mouse-wheel scroll accumulation, plus `fade_blink_next_wake` hold-phase constancy (`crates/tron/src/helpers.rs`).

   Run:
   ```sh
   lean formal/lean/TronProofs.lean
   ```

3. **Kani (bounded model checking on Rust)** — 18 `#[kani::proof]` harnesses across `tron-core` (8), `tron-render` (5), and `tron` (5):
   ```sh
   cargo kani -p tron-core
   cargo kani -p tron-render
   cargo kani -p tron
   ```

4. **Loom (exhaustive thread interleaving)** — Verifies `SyncHandoff` and `PtyPipe` atomic/mutex/condvar interleavings in `crates/tron/tests/sync_loom.rs`:
   ```sh
   cargo test -p tron --test sync_loom
   ```

5. **Differential `proptest`** — Randomized VT/scroll/margin/rect/resize/wide-char differential tests in `crates/tron-core/tests/properties.rs`:
   ```sh
   cargo test -p tron-core --test properties
   ```

6. **Miri (undefined behavior detection)** — Checks `unsafe` code (`Cell` zeroing / `write_bytes`, `fill_ascii` transmute, `row_key` slice reinterpretation) under stacked/tree borrows:
   ```sh
   cargo +nightly miri test -p tron-core --lib -- --skip graphics::tests::inline_images_are_sized_like_iterm2 --skip graphics::tests::shared_memory --skip graphics::tests::zlib_compressed_payload
   cargo +nightly miri test -p tron-render --lib cells::tests
   ```

7. **libFuzzer (`fuzz/`)** — Continuous fuzzing targets `terminal`, `sixel`, and `graphics`:
   ```sh
   cargo +nightly fuzz run terminal
   cargo +nightly fuzz run sixel
   cargo +nightly fuzz run graphics
   ```
