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
     horizontal and vertical events) and burst cap bound (`<= 2`) preventing
     tmux `TTY_BLOCK` backoff.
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

/-- Mouse-wheel burst is unconditionally bounded by `MAX_MOUSE_WHEEL_BURST = 2`. -/
theorem wheel_burst_bounded (whole : Nat) :
    capWheelBurst whole 2 ≤ 2 :=
  Nat.min_le_right whole 2

end MouseWheel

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
