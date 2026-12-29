/-
  Machine-checked Lean 4 proofs for core algorithmic invariants in tron-terminal.
  Verified with zero `sorry` and zero extra axioms (`#print axioms`).

  1. RegionScroll: exact equivalence of signed incremental `region_scroll`
     (both `scroll_up` and `scroll_down`) + `Snapshot` reconstruction against
     a full grid copy.
  2. RingSlot: bijectivity and bounds safety of `CellPipeline::slot(y)` and
     overflow-free cursor shifting in `CellPipeline::follow_shift`.
  3. BracketedPaste: termination and completeness of iterative delimiter
     sanitization (`sanitize_bracketed_paste`), proving nested breakout payloads
     cannot survive.
  4. MouseWheel: orthogonality of `dominant_scroll_axis` (never emits both
     horizontal and vertical events) and burst cap bound (`<= 1`) preventing
     tmux `TTY_BLOCK` backoff.
  5. ScrollbackSnapshot: exact pointwise equivalence of incremental scrollback
     `Terminal::snapshot` (`viewport_delta` + `live_since`) vs full copy.
  6. GpuRingOptimization: exactness of reverse GPU ring rotation
     `(ring + rows - shift) % rows` on downward scroll and branchless WGSL
     ring wrap `select(raw - rows, raw, raw >= rows) = (y + ring) % rows`.
  7. RowOccupied: preservation of the trailing-blank `Row::occupied` invariant
     across `reset`, `touch`, `copy_from_padded`, and `erase(BLANK)`.
  8. FadeBlinkHold: constancy of `fade_blink_alpha` across both skipped hold
     phases returned by `fade_blink_next_wake`.
  9. DeferredClear: exact pointwise equivalence of deferred bottom-row clearing
     (`scroll_up_one_fast(defer_clear=true)` + `fill_ascii` + `clear_bottom_range`)
     against eager `Row::reset`, plus preservation of `OccupiedInv`.
  10. ScrollbackSlabRing: slab-ID monotonicity, safe front-slab reclamation,
      and disjointness of lines packed into 64 KiB scrollback slabs.
  11. InstanceBitPacking: lossless roundtrip of 32-byte `Instance` `(kind, slot, born)`
      bitfield layout shared between Rust and `cells.wgsl`.
-/

namespace TronProofs

/-! ## 1. Signed `region_scroll` and incremental `Snapshot` soundness -/

section RegionScroll

/-- Modulo-L shift of index `i` by signed `delta` (`delta > 0` means rows moved up,
    so new index `i` came from old index `(i + delta) mod L`). -/
def shiftIdx (L : Nat) (hL : L > 0) (i : Fin L) (delta : Int) : Fin L :=
  ⟨(((i.val : Int) + delta) % (L : Int)).toNat, by
    have hLpos : (0 : Int) < (L : Int) := by omega
    have hmod_nonneg : 0 ≤ ((i.val : Int) + delta) % (L : Int) :=
      Int.emod_nonneg _ (by omega)
    have hmod_lt : ((i.val : Int) + delta) % (L : Int) < (L : Int) :=
      Int.emod_lt_of_pos _ hLpos
    omega⟩

/-- Core invariant maintained by `Grid::record_region_scroll` between snapshots:
    every undamaged row `i` in `cur` equals `old` at `(i + delta) mod L`. -/
def SyncInv {Row : Type} (L : Nat) (hL : L > 0)
    (old cur : Fin L → Row) (damage : Fin L → Bool) (delta : Int) : Prop :=
  ∀ i : Fin L, damage i = false → cur i = old (shiftIdx L hL i delta)

/-- Initial state right after `clear_damage`: `cur = old`, `damage = false`, `delta = 0`. -/
theorem syncInv_init {Row : Type} (L : Nat) (hL : L > 0) (grid : Fin L → Row) :
    SyncInv L hL grid grid (fun _ => false) 0 := by
  intro i _
  have h : shiftIdx L hL i 0 = i := by
    apply Fin.ext
    simp only [shiftIdx, Int.add_zero]
    have hi : (i.val : Int) < (L : Int) := by omega
    have h0 : (0 : Int) ≤ (i.val : Int) := by omega
    rw [Int.emod_eq_of_lt h0 hi]
    omega
  rw [h]

/-- Helper: adding two shifts composes modulo L. -/
theorem shiftIdx_add (L : Nat) (hL : L > 0) (i : Fin L) (a b : Int) :
    shiftIdx L hL (shiftIdx L hL i a) b = shiftIdx L hL i (a + b) := by
  apply Fin.ext
  simp only [shiftIdx]
  have hmod_nonneg : 0 ≤ ((i.val : Int) + a) % (L : Int) :=
    Int.emod_nonneg _ (by omega)
  have htoNat : ((((i.val : Int) + a) % (L : Int)).toNat : Int) = ((i.val : Int) + a) % (L : Int) := by
    omega
  rw [htoNat]
  have h2 : (((i.val : Int) + a) % (L : Int) + b) % (L : Int)
      = ((i.val : Int) + (a + b)) % (L : Int) := by
    rw [Int.add_emod, Int.emod_emod, ← Int.add_emod, Int.add_assoc]
  rw [h2]

/-- Scrolling UP by `n` (`0 < n < L`): rows `0..L-n` take `cur (i + n)`,
    bottom `n` rows are reset to `blank` and marked damaged, `delta' = delta + n`. -/
theorem scroll_up_preserves {Row : Type} (L : Nat) (hL : L > 0)
    (old cur : Fin L → Row) (damage : Fin L → Bool) (delta : Int)
    (n : Nat) (_hn : n < L) (blank : Row)
    (hinv : SyncInv L hL old cur damage delta) :
    let cur' : Fin L → Row := fun i =>
      if h : i.val + n < L then cur ⟨i.val + n, h⟩ else blank
    let damage' : Fin L → Bool := fun i =>
      if h : i.val + n < L then damage ⟨i.val + n, h⟩ else true
    SyncInv L hL old cur' damage' (delta + (n : Int)) := by
  intro cur' damage' i hclean
  by_cases h : i.val + n < L
  · simp only [damage', h, ↓reduceDIte] at hclean
    simp only [cur', h, ↓reduceDIte]
    rw [hinv ⟨i.val + n, h⟩ hclean]
    congr 1
    apply Fin.ext
    simp only [shiftIdx]
    have hEq : ((i.val + n : Nat) : Int) + delta = (i.val : Int) + (delta + (n : Int)) := by omega
    rw [hEq]
  · simp only [damage', h, ↓reduceDIte] at hclean
    exact absurd hclean (by decide)

/-- Scrolling DOWN by `n` (`0 < n < L`): rows `n..L` take `cur (i - n)`,
    top `n` rows are reset to `blank` and marked damaged, `delta' = delta - n`. -/
theorem scroll_down_preserves {Row : Type} (L : Nat) (hL : L > 0)
    (old cur : Fin L → Row) (damage : Fin L → Bool) (delta : Int)
    (n : Nat) (_hn : n < L) (blank : Row)
    (hinv : SyncInv L hL old cur damage delta) :
    let cur' : Fin L → Row := fun i =>
      if h : n ≤ i.val then cur ⟨i.val - n, by omega⟩ else blank
    let damage' : Fin L → Bool := fun i =>
      if h : n ≤ i.val then damage ⟨i.val - n, by omega⟩ else true
    SyncInv L hL old cur' damage' (delta - (n : Int)) := by
  intro cur' damage' i hclean
  by_cases h : n ≤ i.val
  · simp only [damage', h, ↓reduceDIte] at hclean
    simp only [cur', h, ↓reduceDIte]
    rw [hinv ⟨i.val - n, by omega⟩ hclean]
    congr 1
    apply Fin.ext
    simp only [shiftIdx]
    have hEq : ((i.val - n : Nat) : Int) + delta = (i.val : Int) + (delta - (n : Int)) := by omega
    rw [hEq]
  · simp only [damage', h, ↓reduceDIte] at hclean
    exact absurd hclean (by decide)

/-- Invalidating (`damage' = fun _ => true`, `delta' = 0`) trivially preserves `SyncInv`. -/
theorem invalidate_preserves {Row : Type} (L : Nat) (hL : L > 0)
    (old cur : Fin L → Row) :
    SyncInv L hL old cur (fun _ => true) 0 := by
  intro _ hclean
  cases hclean

/-- Incremental `Snapshot` reconstruction: rotate `old` by `delta`, then overwrite
    ONLY damaged rows from `cur`. Proved pointwise equal to `cur` at every row! -/
theorem snapshot_reconstructs_exact {Row : Type} (L : Nat) (hL : L > 0)
    (old cur : Fin L → Row) (damage : Fin L → Bool) (delta : Int)
    (hinv : SyncInv L hL old cur damage delta) :
    let rotated : Fin L → Row := fun i => old (shiftIdx L hL i delta)
    let snap : Fin L → Row := fun i => if damage i then cur i else rotated i
    ∀ i : Fin L, snap i = cur i := by
  intro rotated snap i
  cases hd : damage i
  · simp only [snap, hd, Bool.false_eq_true, ↓reduceIte, rotated]
    exact (hinv i hd).symm
  · simp only [snap, hd, ↓reduceIte]

end RegionScroll

/-! ## 2. GPU ring-buffer slot mapping and `follow_shift` cursor bounds -/

section RingSlot

/-- `CellPipeline::slot(y) = 1 + (y + ring) % rows`. -/
def slot (rows ring y : Nat) : Nat :=
  1 + (y + ring) % rows

theorem slot_in_bounds (rows ring y : Nat) (hrows : rows > 0) :
    1 ≤ slot rows ring y ∧ slot rows ring y ≤ rows := by
  unfold slot
  have hlt : (y + ring) % rows < rows := Nat.mod_lt _ hrows
  omega

/-- Slot mapping is injective on `0..rows` (no two visible rows collide in GPU buffer). -/
theorem slot_injective (rows ring y1 y2 : Nat)
    (hy1 : y1 < rows) (hy2 : y2 < rows)
    (heq : slot rows ring y1 = slot rows ring y2) :
    y1 = y2 := by
  unfold slot at heq
  have hmod : (y1 + ring) % rows = (y2 + ring) % rows := by omega
  have hr : ring % rows < rows := Nat.mod_lt ring (by omega)
  have h1 : (y1 + ring) % rows = (y1 + ring % rows) % rows := by
    rw [Nat.add_mod, Nat.mod_eq_of_lt hy1]
  have h2 : (y2 + ring) % rows = (y2 + ring % rows) % rows := by
    rw [Nat.add_mod, Nat.mod_eq_of_lt hy2]
  rw [h1, h2] at hmod
  by_cases ha : y1 + ring % rows < rows <;> by_cases hb : y2 + ring % rows < rows
  · rw [Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb] at hmod; omega
  · have hb2 : (y2 + ring % rows) % rows = y2 + ring % rows - rows := by
      rw [Nat.mod_eq_sub_mod (by omega), Nat.mod_eq_of_lt (by omega)]
    rw [Nat.mod_eq_of_lt ha, hb2] at hmod; omega
  · have ha2 : (y1 + ring % rows) % rows = y1 + ring % rows - rows := by
      rw [Nat.mod_eq_sub_mod (by omega), Nat.mod_eq_of_lt (by omega)]
    rw [ha2, Nat.mod_eq_of_lt hb] at hmod; omega
  · have ha2 : (y1 + ring % rows) % rows = y1 + ring % rows - rows := by
      rw [Nat.mod_eq_sub_mod (by omega), Nat.mod_eq_of_lt (by omega)]
    have hb2 : (y2 + ring % rows) % rows = y2 + ring % rows - rows := by
      rw [Nat.mod_eq_sub_mod (by omega), Nat.mod_eq_of_lt (by omega)]
    rw [ha2, hb2] at hmod; omega

/-- Overflow-safe cursor shift in `CellPipeline::follow_shift`. -/
def shiftCursorUp (top bottom rshift row : Nat) : Option Nat :=
  if top ≤ row ∧ row ≤ bottom then
    if row ≥ top + rshift then some (row - rshift) else none
  else
    some row

def shiftCursorDown (top bottom rshift row : Nat) : Option Nat :=
  if top ≤ row ∧ row ≤ bottom then
    if row + rshift ≤ bottom then some (row + rshift) else none
  else
    some row

theorem shiftCursorUp_in_bounds (top bottom rshift row newRow : Nat)
    (hrow : row ≤ bottom) (hres : shiftCursorUp top bottom rshift row = some newRow) :
    newRow ≤ bottom ∧ (top ≤ row → top ≤ newRow) := by
  unfold shiftCursorUp at hres
  split at hres
  · split at hres
    · cases hres
      omega
    · cases hres
  · cases hres
    omega

theorem shiftCursorDown_in_bounds (top bottom rshift row newRow : Nat)
    (hrow : row ≤ bottom) (hres : shiftCursorDown top bottom rshift row = some newRow) :
    newRow ≤ bottom ∧ (top ≤ row → top ≤ newRow) := by
  unfold shiftCursorDown at hres
  split at hres
  · split at hres
    · cases hres
      omega
    · cases hres
  · cases hres
    omega

end RingSlot

/-! ## 3. Iterative bracketed-paste sanitization termination & completeness -/

section BracketedPaste

/-- Abstract model of one sanitization pass that removes a non-empty forbidden pattern
    if present, strictly shrinking the length of the byte sequence. -/
def sanitizeLoop (hasBad : List α → Bool) (stripOnce : List α → List α)
    (hshrink : ∀ xs, hasBad xs = true → (stripOnce xs).length < xs.length)
    (xs : List α) : List α :=
  if h : hasBad xs = true then
    have : (stripOnce xs).length < xs.length := hshrink xs h
    sanitizeLoop hasBad stripOnce hshrink (stripOnce xs)
  else
    xs
termination_by xs.length

/-- When `sanitizeLoop` terminates, no forbidden sequence remains (even after
    nested recombinations like `\x1b[20\x1b[201~1~`). -/
theorem sanitizeLoop_clean (hasBad : List α → Bool) (stripOnce : List α → List α)
    (hshrink : ∀ xs, hasBad xs = true → (stripOnce xs).length < xs.length)
    (xs : List α) :
    hasBad (sanitizeLoop hasBad stripOnce hshrink xs) = false := by
  unfold sanitizeLoop
  split
  · rename_i h
    have : (stripOnce xs).length < xs.length := hshrink xs h
    exact sanitizeLoop_clean hasBad stripOnce hshrink (stripOnce xs)
  · rename_i h
    cases hb : hasBad xs
    · rfl
    · exact absurd hb h
termination_by xs.length

end BracketedPaste

/-! ## 4. Dominant-axis scroll lock & mouse-wheel burst bound -/

section MouseWheel

def dominantAxis (dx dy : Int) : Int × Int :=
  if Int.natAbs dy ≥ Int.natAbs dx then (0, dy) else (dx, 0)

/-- Dominant-axis lock never emits simultaneous horizontal and vertical scroll. -/
theorem dominantAxis_orthogonal (dx dy : Int) :
    (dominantAxis dx dy).1 = 0 ∨ (dominantAxis dx dy).2 = 0 := by
  unfold dominantAxis
  split <;> simp

/-- Pure vertical swipe with smaller horizontal jitter suppresses horizontal axis completely. -/
theorem dominantAxis_suppresses_jitter (dx dy : Int)
    (h : Int.natAbs dy ≥ Int.natAbs dx) :
    dominantAxis dx dy = (0, dy) := by
  unfold dominantAxis
  simp [h]

def capWheelBurst (whole : Nat) (maxBurst : Nat) : Nat :=
  Nat.min whole maxBurst

/-- Mouse-wheel burst is unconditionally bounded by `MAX_MOUSE_WHEEL_BURST = 1`. -/
theorem wheel_burst_bounded (whole : Nat) :
    capWheelBurst whole 1 ≤ 1 :=
  Nat.min_le_right whole 1

end MouseWheel

/-! ## 5. Incremental scrollback `Terminal::snapshot` soundness -/

section ScrollbackSnapshot

/-- Incremental scrollback snapshot reconstruction (`crates/tron-core/src/term.rs`):
    reuses `oldSnap` for viewport rows that were already inside `[oldTop, oldTop + R)`
    and are either frozen history (`line < liveSince`) or undamaged live screen rows,
    and copies `curLine` only for newly exposed or live-damaged rows. -/
def scrollbackSnap {Row : Type} (R : Nat)
    (oldTop newTop liveSince : Int)
    (oldSnap : Fin R → Row)
    (curLine : Int → Row)
    (liveDamaged : Int → Bool) : Fin R → Row :=
  fun y =>
    let line : Int := newTop + (y.val : Int)
    let oldIdx : Int := line - oldTop
    if h : 0 ≤ oldIdx ∧ oldIdx < (R : Int) ∧ (line < liveSince ∨ liveDamaged line = false) then
      oldSnap ⟨oldIdx.toNat, by omega⟩
    else
      curLine line

/-- Under the scrollback immutability and live-damage invariant, incremental
    scrollback reconstruction matches `curLine (newTop + y)` pointwise at every row. -/
theorem scrollbackSnap_exact {Row : Type} (R : Nat)
    (oldTop newTop liveSince : Int)
    (oldLine curLine : Int → Row)
    (oldSnap : Fin R → Row)
    (liveDamaged : Int → Bool)
    (hOldSnap : ∀ k : Fin R, oldSnap k = oldLine (oldTop + (k.val : Int)))
    (hHistoryFrozen : ∀ l : Int, l < liveSince → curLine l = oldLine l)
    (hLiveClean : ∀ l : Int, liveSince ≤ l → liveDamaged l = false → curLine l = oldLine l) :
    ∀ y : Fin R,
      scrollbackSnap R oldTop newTop liveSince oldSnap curLine liveDamaged y =
        curLine (newTop + (y.val : Int)) := by
  intro y
  unfold scrollbackSnap
  dsimp only
  split
  · rename_i h
    obtain ⟨hge, hlt, hclean⟩ := h
    rw [hOldSnap ⟨(newTop + (y.val : Int) - oldTop).toNat, by omega⟩]
    have hidx : oldTop + (((newTop + (y.val : Int) - oldTop).toNat : Nat) : Int) = newTop + (y.val : Int) := by
      omega
    rw [hidx]
    rcases hclean with hhist | hnd
    · exact (hHistoryFrozen _ hhist).symm
    · by_cases hl : newTop + (y.val : Int) < liveSince
      · exact (hHistoryFrozen _ hl).symm
      · exact (hLiveClean _ (by omega) hnd).symm
  · rfl

/-- Stationary scrollback viewing above `liveSince` copies zero rows (`snap y = oldSnap y`). -/
theorem scrollbackSnap_stationary_reuses_all {Row : Type} (R : Nat)
    (top liveSince : Int)
    (oldSnap : Fin R → Row)
    (curLine : Int → Row)
    (liveDamaged : Int → Bool)
    (hAbove : top + (R : Int) ≤ liveSince) :
    ∀ y : Fin R,
      scrollbackSnap R top top liveSince oldSnap curLine liveDamaged y = oldSnap y := by
  intro y
  unfold scrollbackSnap
  dsimp only
  have hcond : 0 ≤ top + (y.val : Int) - top ∧ top + (y.val : Int) - top < (R : Int) ∧
      (top + (y.val : Int) < liveSince ∨ liveDamaged (top + (y.val : Int)) = false) := by
    refine ⟨by omega, by omega, Or.inl (by omega)⟩
  split
  · congr 1
    apply Fin.ext
    dsimp only
    omega
  · rename_i hneg
    exact absurd hcond hneg

end ScrollbackSnapshot

/-! ## 6. Reverse GPU ring rotation & branchless WGSL ring wrap -/

section GpuRingOptimization

/-- Forward GPU ring rotation on full-screen scroll up (`self.ring = (self.ring + shift) % rows`). -/
def ringRotateUp (rows ring shift : Nat) : Nat :=
  (ring + shift) % rows

/-- Reverse GPU ring rotation on full-screen scroll down (`self.ring = (self.ring + rows - shift) % rows`). -/
def ringRotateDown (rows ring shift : Nat) : Nat :=
  (ring + rows - shift) % rows

/-- Branchless WGSL ring wrap in `cells.wgsl`: `select(raw - rows, raw, raw >= rows)`. -/
def wgslRingWrap (rows ring y : Nat) : Nat :=
  let raw := y + ring
  if raw ≥ rows then raw - rows else raw

/-- Branchless WGSL ring wrap equals `(y + ring) % rows` for all valid `y < rows`, `ring < rows`. -/
theorem wgslRingWrap_eq_mod (rows ring y : Nat) (hy : y < rows) (hring : ring < rows) :
    wgslRingWrap rows ring y = (y + ring) % rows := by
  unfold wgslRingWrap
  dsimp only
  split
  · rename_i hge
    rw [Nat.mod_eq_sub_mod hge, Nat.mod_eq_of_lt (by omega)]
  · rename_i hlt
    rw [Nat.mod_eq_of_lt (by omega)]

/-- Forward ring rotation preserves GPU slot indices for all surviving rows `y + shift < rows`. -/
theorem ringRotateUp_preserves_slots (rows ring shift y : Nat)
    (_hrows : rows > 0) (_hy : y + shift < rows) :
    slot rows (ringRotateUp rows ring shift) y = slot rows ring (y + shift) := by
  unfold slot ringRotateUp
  have h1 : (y + (ring + shift) % rows) % rows = (y + (ring + shift)) % rows := by
    rw [Nat.add_mod, Nat.mod_mod, ← Nat.add_mod]
  have h2 : y + (ring + shift) = y + shift + ring := by omega
  rw [h1, h2]

/-- Reverse ring rotation preserves GPU slot indices for all surviving rows `shift ≤ y < rows`,
    proving scrolling down into history requires zero GPU re-uploads for surviving rows. -/
theorem ringRotateDown_preserves_slots (rows ring shift y : Nat)
    (_hrows : rows > 0) (hshift : shift < rows) (hy : shift ≤ y) :
    slot rows (ringRotateDown rows ring shift) y = slot rows ring (y - shift) := by
  unfold slot ringRotateDown
  have h1 : (y + (ring + rows - shift) % rows) % rows = (y + (ring + rows - shift)) % rows := by
    rw [Nat.add_mod, Nat.mod_mod, ← Nat.add_mod]
  have h2 : y + (ring + rows - shift) = (y - shift + ring) + rows := by omega
  rw [h1, h2, Nat.add_mod_right]

/-- Rotating up then down by `shift < rows` is an exact identity on `ring < rows`. -/
theorem ringRotate_roundtrip (rows ring shift : Nat)
    (hring : ring < rows) (hshift : shift < rows) :
    ringRotateDown rows (ringRotateUp rows ring shift) shift = ring := by
  unfold ringRotateDown ringRotateUp
  have hadd : (ring + shift) % rows + rows - shift = (ring + shift) % rows + (rows - shift) := by omega
  rw [hadd, Nat.add_mod, Nat.mod_mod, ← Nat.add_mod]
  have heq : ring + shift + (rows - shift) = ring + rows := by omega
  rw [heq, Nat.add_mod_right, Nat.mod_eq_of_lt hring]

end GpuRingOptimization

/-! ## 7. `Row::occupied` trailing-blank invariant -/

section RowOccupied

/-- Invariant maintained by `Row::occupied`: every cell at or past `occ` is `blank`. -/
def OccupiedInv {Cell : Type} (cols : Nat) (blank : Cell) (cells : Fin cols → Cell) (occ : Nat) : Prop :=
  occ ≤ cols ∧ ∀ c : Fin cols, occ ≤ c.val → cells c = blank

theorem occupied_reset {Cell : Type} (cols : Nat) (blank : Cell) :
    OccupiedInv cols blank (fun _ => blank) 0 :=
  ⟨Nat.zero_le cols, fun _ _ => rfl⟩

theorem occupied_write {Cell : Type} (cols : Nat) (blank : Cell)
    (cells : Fin cols → Cell) (occ : Nat) (col : Fin cols) (val : Cell)
    (hinv : OccupiedInv cols blank cells occ) :
    OccupiedInv cols blank (fun c => if c = col then val else cells c) (max occ (col.val + 1)) := by
  refine ⟨by have := hinv.1; have := col.isLt; omega, ?_⟩
  intro c hc
  have hne : c ≠ col := by
    intro heq
    subst heq
    omega
  simp only [hne, ↓reduceIte]
  exact hinv.2 c (by omega)

/-- `Row::copy_from_padded` copies `0..min(otherOcc, cols)` and blanks only `copyLen..prevOcc`,
    producing a row pointwise identical to copying the full padded source row while maintaining
    `OccupiedInv` with `occ' = min(otherOcc, cols)`. -/
theorem occupied_copy_from_padded {Cell : Type} (cols otherCols : Nat) (blank : Cell)
    (dst : Fin cols → Cell) (prevOcc : Nat)
    (src : Fin otherCols → Cell) (otherOcc : Nat)
    (hdst : OccupiedInv cols blank dst prevOcc)
    (hsrc : OccupiedInv otherCols blank src otherOcc) :
    let copyLen := min otherOcc cols
    let dst' : Fin cols → Cell := fun c =>
      if h : c.val < copyLen then src ⟨c.val, by have := hsrc.1; omega⟩
      else if c.val < prevOcc then blank
      else dst c
    let fullPadded : Fin cols → Cell := fun c =>
      if h : c.val < otherCols then src ⟨c.val, h⟩ else blank
    (∀ c : Fin cols, dst' c = fullPadded c) ∧ OccupiedInv cols blank dst' copyLen := by
  intro copyLen dst' fullPadded
  have hpoint : ∀ c : Fin cols, dst' c = fullPadded c := by
    intro c
    by_cases h1 : c.val < copyLen
    · have hlt : c.val < otherCols := by have := hsrc.1; omega
      simp only [dst', fullPadded, h1, hlt, ↓reduceDIte]
    · simp only [dst', h1, ↓reduceDIte]
      by_cases h2 : c.val < prevOcc
      · simp only [h2, ↓reduceIte]
        by_cases h3 : c.val < otherCols
        · simp only [fullPadded, h3, ↓reduceDIte]
          exact (hsrc.2 ⟨c.val, h3⟩ (by dsimp only; have := c.isLt; simp only [copyLen] at h1; omega)).symm
        · simp only [fullPadded, h3, ↓reduceDIte]
      · simp only [h2, ↓reduceIte]
        have hdb : dst c = blank := hdst.2 c (by omega)
        rw [hdb]
        by_cases h3 : c.val < otherCols
        · simp only [fullPadded, h3, ↓reduceDIte]
          exact (hsrc.2 ⟨c.val, h3⟩ (by dsimp only; have := c.isLt; simp only [copyLen] at h1; omega)).symm
        · simp only [fullPadded, h3, ↓reduceDIte]
  refine ⟨hpoint, ⟨Nat.min_le_right _ _, ?_⟩⟩
  intro c hc
  rw [hpoint c]
  by_cases h3 : c.val < otherCols
  · simp only [fullPadded, h3, ↓reduceDIte]
    exact hsrc.2 ⟨c.val, h3⟩ (by dsimp only; have := c.isLt; simp only [copyLen] at hc; omega)
  · simp only [fullPadded, h3, ↓reduceDIte]

/-- Erasing `start..stop` with `blank` and shrinking `occupied` when `stop ≥ occ`
    preserves `OccupiedInv`. -/
theorem occupied_erase_blank {Cell : Type} (cols : Nat) (blank : Cell)
    (cells : Fin cols → Cell) (occ start stop : Nat)
    (hinv : OccupiedInv cols blank cells occ) :
    let cells' : Fin cols → Cell := fun c =>
      if start ≤ c.val ∧ c.val < stop then blank else cells c
    let occ' := if stop ≥ occ then min occ start else occ
    OccupiedInv cols blank cells' occ' := by
  intro cells' occ'
  refine ⟨by have := hinv.1; simp only [occ']; split <;> omega, ?_⟩
  intro c hc
  dsimp only [cells']
  split
  · rfl
  · rename_i hnot
    by_cases hge : occ ≤ c.val
    · exact hinv.2 c hge
    · exfalso
      by_cases hstop : stop ≥ occ
      · simp only [occ', hstop, ↓reduceIte] at hc
        omega
      · simp only [occ', hstop, ↓reduceIte] at hc
        omega

end RowOccupied

/-! ## 8. `fade_blink_next_wake` hold-phase constancy -/

section FadeBlinkHold

inductive BlinkPhase where
  | Solid
  | FadeDown
  | Hidden
  | FadeUp
  deriving DecidableEq

/-- Exact phase classification over a cycle of length `10 * k` (`k > 0`):
    `[0, 4k)` Solid (`alpha = 1.0`), `[4k, 7k)` FadeDown,
    `[7k, 8k)` Hidden (`alpha = 0.0`), `[8k, 10k)` FadeUp. -/
def blinkPhase (k pos : Nat) : BlinkPhase :=
  let p := pos % (10 * k)
  if p < 4 * k then BlinkPhase.Solid
  else if p < 7 * k then BlinkPhase.FadeDown
  else if p < 8 * k then BlinkPhase.Hidden
  else BlinkPhase.FadeUp

/-- Sleep duration until the next opacity change (matching `fade_blink_next_wake`). -/
def blinkNextWake (k frame pos : Nat) : Nat :=
  let p := pos % (10 * k)
  if p < 4 * k then max (4 * k - p) frame
  else if p < 7 * k then frame
  else if p < 8 * k then max (8 * k - p) frame
  else frame

/-- During the solid hold (`p < 4k`), every intermediate instant before `4k` has `Solid` phase. -/
theorem blink_solid_hold_constant (k pos dt : Nat) (_hk : k > 0)
    (hsolid : pos % (10 * k) < 4 * k)
    (hdt : dt < 4 * k - pos % (10 * k)) :
    blinkPhase k (pos + dt) = BlinkPhase.Solid := by
  unfold blinkPhase
  have hdt_lt : dt < 10 * k := by omega
  have hsum_lt : pos % (10 * k) + dt < 10 * k := by omega
  have hmod : (pos + dt) % (10 * k) = pos % (10 * k) + dt := by
    rw [Nat.add_mod, Nat.mod_eq_of_lt hdt_lt, Nat.mod_eq_of_lt hsum_lt]
  dsimp only
  rw [hmod]
  have hlt : pos % (10 * k) + dt < 4 * k := by omega
  simp [hlt]

/-- During the hidden hold (`7k ≤ p < 8k`), every intermediate instant before `8k` has `Hidden` phase. -/
theorem blink_hidden_hold_constant (k pos dt : Nat) (_hk : k > 0)
    (hge : 7 * k ≤ pos % (10 * k))
    (hlt : pos % (10 * k) < 8 * k)
    (hdt : dt < 8 * k - pos % (10 * k)) :
    blinkPhase k (pos + dt) = BlinkPhase.Hidden := by
  unfold blinkPhase
  have hdt_lt : dt < 10 * k := by omega
  have hsum_lt : pos % (10 * k) + dt < 10 * k := by omega
  have hmod : (pos + dt) % (10 * k) = pos % (10 * k) + dt := by
    rw [Nat.add_mod, Nat.mod_eq_of_lt hdt_lt, Nat.mod_eq_of_lt hsum_lt]
  dsimp only
  rw [hmod]
  have h1 : ¬ (pos % (10 * k) + dt < 4 * k) := by omega
  have h2 : ¬ (pos % (10 * k) + dt < 7 * k) := by omega
  have h3 : pos % (10 * k) + dt < 8 * k := by omega
  simp [h1, h2, h3]

/-- `blinkNextWake` always makes positive forward progress of at least `frame`. -/
theorem blink_next_wake_ge_frame (k frame pos : Nat) :
    frame ≤ blinkNextWake k frame pos := by
  unfold blinkNextWake
  dsimp only
  split
  · omega
  · split
    · exact Nat.le_refl _
    · split
      · omega
      · exact Nat.le_refl _

end FadeBlinkHold

/-! ## 9. Deferred bottom-row clearing soundness (`Term::linefeed_inner` / `finish_advance`) -/

section DeferredClear

/-- Deferred bottom-row clear followed by writing prefix `0..w` and flushing the
    remaining suffix `w..oldOcc` produces a row pointwise identical to eagerly
    resetting to `blank` and writing `0..w`, while maintaining `OccupiedInv` at `w`. -/
theorem deferred_clear_overwrite_then_flush {Cell : Type} (cols : Nat) (blank : Cell)
    (old newVal : Fin cols → Cell) (oldOcc w : Nat)
    (hold : OccupiedInv cols blank old oldOcc)
    (hw : w ≤ cols) :
    let afterWrite : Fin cols → Cell := fun c =>
      if c.val < w then newVal c else old c
    let afterFlush : Fin cols → Cell := fun c =>
      if w ≤ c.val ∧ c.val < oldOcc then blank else afterWrite c
    let eager : Fin cols → Cell := fun c =>
      if c.val < w then newVal c else blank
    (∀ c : Fin cols, afterFlush c = eager c) ∧ OccupiedInv cols blank afterFlush w := by
  intro afterWrite afterFlush eager
  have hpoint : ∀ c : Fin cols, afterFlush c = eager c := by
    intro c
    by_cases hlt : c.val < w
    · have hnot : ¬ (w ≤ c.val ∧ c.val < oldOcc) := by omega
      simp only [afterFlush, afterWrite, eager, hnot, hlt, ↓reduceIte]
    · by_cases hocc : c.val < oldOcc
      · have hin : w ≤ c.val ∧ c.val < oldOcc := ⟨by omega, hocc⟩
        simp [afterFlush, eager, hin, hlt]
      · have hnot : ¬ (w ≤ c.val ∧ c.val < oldOcc) := by omega
        simp only [afterFlush, afterWrite, eager, hnot, hlt, ↓reduceIte]
        exact hold.2 c (by omega)
  refine ⟨hpoint, ⟨hw, ?_⟩⟩
  intro c hc
  rw [hpoint c]
  have hnot : ¬ (c.val < w) := by omega
  simp only [eager, hnot, ↓reduceIte]

/-- Flushing an untouched deferred range `0..oldOcc` produces an all-blank row
    satisfying `OccupiedInv cols blank _ 0`. -/
theorem deferred_clear_flush_only {Cell : Type} (cols : Nat) (blank : Cell)
    (old : Fin cols → Cell) (oldOcc : Nat)
    (hold : OccupiedInv cols blank old oldOcc) :
    let afterFlush : Fin cols → Cell := fun c =>
      if c.val < oldOcc then blank else old c
    (∀ c : Fin cols, afterFlush c = blank) ∧ OccupiedInv cols blank afterFlush 0 := by
  intro afterFlush
  have hall : ∀ c : Fin cols, afterFlush c = blank := by
    intro c
    by_cases h : c.val < oldOcc
    · simp only [afterFlush, h, ↓reduceIte]
    · simp only [afterFlush, h, ↓reduceIte]
      exact hold.2 c (by omega)
  exact ⟨hall, ⟨Nat.zero_le cols, fun c _ => hall c⟩⟩

end DeferredClear

/-! ## 10. Contiguous scrollback slab ring monotonicity & reclamation -/

section ScrollbackSlabRing

/-- A slab-allocated line descriptor: `(slabId, offset, len)`. -/
structure SlabLine where
  slabId : Nat
  offset : Nat
  len : Nat

/-- Monotonicity invariant on the deque of active scrollback lines: slab IDs are
    non-decreasing from oldest (`0`) to newest, and all live lines reference slabs
    at or above `frontSlabId`. -/
def SlabMono (frontSlabId : Nat) (lines : List SlabLine) : Prop :=
  lines.Pairwise (fun a b => a.slabId ≤ b.slabId) ∧
  ∀ l ∈ lines, frontSlabId ≤ l.slabId

/-- When the oldest live line has `slabId > frontSlabId`, NO live line references
    `frontSlabId`, so reclaiming the front slab to the spare pool is memory-safe
    and preserves `SlabMono (frontSlabId + 1)`. -/
theorem slab_reclaim_front_safe (frontSlabId : Nat) (head : SlabLine) (tail : List SlabLine)
    (hmono : SlabMono frontSlabId (head :: tail))
    (hpast : frontSlabId < head.slabId) :
    (∀ l ∈ head :: tail, l.slabId ≠ frontSlabId) ∧
    SlabMono (frontSlabId + 1) (head :: tail) := by
  obtain ⟨hpw, _⟩ := hmono
  have htail : ∀ l ∈ tail, head.slabId ≤ l.slabId :=
    (List.pairwise_cons.mp hpw).1
  have hge : ∀ l ∈ head :: tail, frontSlabId + 1 ≤ l.slabId := by
    intro l hl
    rcases List.mem_cons.mp hl with rfl | hmem
    · omega
    · have := htail l hmem; omega
  refine ⟨fun l hl => by have := hge l hl; omega, ⟨hpw, hge⟩⟩

/-- Sequential bump allocation inside a slab of capacity `slabCap` yields non-overlapping
    slices `[used, used + len)` disjoint from every previously allocated slice in `[0, used)`. -/
theorem slab_bump_alloc_disjoint (used len prevOff prevLen slabCap : Nat)
    (hprev : prevOff + prevLen ≤ used)
    (hfit : used + len ≤ slabCap) :
    (prevOff + prevLen ≤ used) ∧ (used + len ≤ slabCap) ∧
    ∀ idx : Nat, prevOff ≤ idx ∧ idx < prevOff + prevLen → ¬ (used ≤ idx ∧ idx < used + len) := by
  refine ⟨hprev, hfit, ?_⟩
  intro idx h1 h2
  omega

end ScrollbackSlabRing

/-! ## 11. 32-byte `Instance` `(kind, slot, born)` bitfield packing -/

section InstanceBitPacking

/-- Matches `pack_kind_slot_born(kind, slot, born)` in `cells.rs` and `cells.wgsl`:
    bits `0..4` = `kind`, bits `4..16` = `slot`, bits `16..32` = `born`. -/
def packKindSlotBorn (kind slot born : Nat) : Nat :=
  kind + slot * 16 + born * 65536

theorem packKindSlotBorn_roundtrip (kind slot born : Nat)
    (hkind : kind < 16) (hslot : slot < 4096) (hborn : born < 65536) :
    let packed := packKindSlotBorn kind slot born
    packed < 2 ^ 32 ∧
    packed % 16 = kind ∧
    (packed / 16) % 4096 = slot ∧
    packed / 65536 = born := by
  unfold packKindSlotBorn
  omega

end InstanceBitPacking

end TronProofs

#print axioms TronProofs.scroll_up_preserves
#print axioms TronProofs.scroll_down_preserves
#print axioms TronProofs.snapshot_reconstructs_exact
#print axioms TronProofs.slot_injective
#print axioms TronProofs.shiftCursorUp_in_bounds
#print axioms TronProofs.shiftCursorDown_in_bounds
#print axioms TronProofs.sanitizeLoop_clean
#print axioms TronProofs.dominantAxis_orthogonal
#print axioms TronProofs.wheel_burst_bounded
#print axioms TronProofs.scrollbackSnap_exact
#print axioms TronProofs.scrollbackSnap_stationary_reuses_all
#print axioms TronProofs.wgslRingWrap_eq_mod
#print axioms TronProofs.ringRotateUp_preserves_slots
#print axioms TronProofs.ringRotateDown_preserves_slots
#print axioms TronProofs.ringRotate_roundtrip
#print axioms TronProofs.occupied_copy_from_padded
#print axioms TronProofs.occupied_erase_blank
#print axioms TronProofs.blink_solid_hold_constant
#print axioms TronProofs.blink_hidden_hold_constant
#print axioms TronProofs.blink_next_wake_ge_frame
#print axioms TronProofs.deferred_clear_overwrite_then_flush
#print axioms TronProofs.deferred_clear_flush_only
#print axioms TronProofs.slab_reclaim_front_safe
#print axioms TronProofs.slab_bump_alloc_disjoint
#print axioms TronProofs.packKindSlotBorn_roundtrip
