---------------------------- MODULE TmuxControl ----------------------------
(*
 * Formal model of the native `tmux -CC` control-mode state machine
 * (`DCS 1000 p` .. `ST`) in `crates/tron/src/tmux_control.rs`.
 *
 * Verified invariants:
 *   - TypeOK
 *   - ActiveWindowValid: when attached and windows non-empty, activeWindow \in windows
 *   - ActivePaneInLayout: when activeWindow has non-empty layout, activePane is
 *     always a member of that layout (never sends input to a closed pane)
 *   - PanesMatchLayout: every pane referenced by any window layout exists in `panes`
 *   - DetachedIsClean: exiting (%exit or unhook/abort) leaves no active control session
 *)
EXTENDS Naturals, FiniteSets

CONSTANTS WinIds, PaneIds

VARIABLES
    attached,       \* BOOLEAN: DCS 1000 p session active
    inBlock,        \* BOOLEAN: currently between %begin and %end/%error
    windows,        \* subset of WinIds
    activeWindow,   \* 0 (None) or element of WinIds
    layout,         \* function WinIds -> SUBSET PaneIds
    activePane,     \* function WinIds -> (0 or PaneIds)
    panes           \* subset of PaneIds currently allocated

vars == <<attached, inBlock, windows, activeWindow, layout, activePane, panes>>

TypeOK ==
    /\ attached \in BOOLEAN
    /\ inBlock \in BOOLEAN
    /\ windows \subseteq WinIds
    /\ activeWindow \in (WinIds \cup {0})
    /\ layout \in [WinIds -> SUBSET PaneIds]
    /\ activePane \in [WinIds -> (PaneIds \cup {0})]
    /\ panes \subseteq PaneIds

ActiveWindowValid ==
    (attached /\ windows # {}) => (activeWindow \in windows)

ActivePaneInLayout ==
    \A w \in windows :
        (layout[w] # {}) => (activePane[w] \in layout[w])

PanesMatchLayout ==
    \A w \in windows : layout[w] \subseteq panes

DetachedIsClean ==
    (~attached) => (inBlock = FALSE /\ windows = {} /\ activeWindow = 0 /\ panes = {})

Init ==
    /\ attached = FALSE
    /\ inBlock = FALSE
    /\ windows = {}
    /\ activeWindow = 0
    /\ layout = [w \in WinIds |-> {}]
    /\ activePane = [w \in WinIds |-> 0]
    /\ panes = {}

EnterControl ==
    /\ ~attached
    /\ attached' = TRUE
    /\ UNCHANGED <<inBlock, windows, activeWindow, layout, activePane, panes>>

BeginBlock ==
    /\ attached
    /\ ~inBlock
    /\ inBlock' = TRUE
    /\ UNCHANGED <<attached, windows, activeWindow, layout, activePane, panes>>

EndOrErrorBlock ==
    /\ attached
    /\ inBlock
    /\ inBlock' = FALSE
    /\ UNCHANGED <<attached, windows, activeWindow, layout, activePane, panes>>

(* %layout-change @w <rects> or ListWindows finishing with new non-empty layout *)
LayoutChange(w, newPanes) ==
    /\ attached
    /\ ~inBlock
    /\ w \in WinIds
    /\ newPanes \subseteq PaneIds
    /\ newPanes # {}
    /\ windows' = windows \cup {w}
    /\ activeWindow' = IF activeWindow = 0 THEN w ELSE activeWindow
    /\ layout' = [layout EXCEPT ![w] = newPanes]
    /\ activePane' = [activePane EXCEPT ![w] =
                        IF @ \in newPanes THEN @ ELSE CHOOSE p \in newPanes : TRUE]
    /\ panes' = UNION { layout'[u] : u \in windows' }
    /\ UNCHANGED <<attached, inBlock>>

(* %window-pane-changed @w %p (only valid when p is in w's layout) *)
WindowPaneChanged(w, p) ==
    /\ attached
    /\ ~inBlock
    /\ w \in windows
    /\ p \in layout[w]
    /\ activePane' = [activePane EXCEPT ![w] = p]
    /\ UNCHANGED <<attached, inBlock, windows, activeWindow, layout, panes>>

(* %window-close @w *)
WindowClose(w) ==
    /\ attached
    /\ ~inBlock
    /\ w \in windows
    /\ windows' = windows \ {w}
    /\ layout' = [layout EXCEPT ![w] = {}]
    /\ activePane' = [activePane EXCEPT ![w] = 0]
    /\ activeWindow' = IF activeWindow = w
                       THEN (IF windows' = {} THEN 0 ELSE CHOOSE u \in windows' : TRUE)
                       ELSE activeWindow
    /\ panes' = UNION { layout'[u] : u \in windows' }
    /\ UNCHANGED <<attached, inBlock>>

(* %exit or DCS unhook / CAN / SUB abort *)
ExitControl ==
    /\ attached
    /\ attached' = FALSE
    /\ inBlock' = FALSE
    /\ windows' = {}
    /\ activeWindow' = 0
    /\ layout' = [w \in WinIds |-> {}]
    /\ activePane' = [w \in WinIds |-> 0]
    /\ panes' = {}

Next ==
    \/ EnterControl
    \/ BeginBlock
    \/ EndOrErrorBlock
    \/ \E w \in WinIds, ps \in SUBSET PaneIds : LayoutChange(w, ps)
    \/ \E w \in WinIds, p \in PaneIds : WindowPaneChanged(w, p)
    \/ \E w \in WinIds : WindowClose(w)
    \/ ExitControl

Spec == Init /\ [][Next]_vars

=============================================================================
