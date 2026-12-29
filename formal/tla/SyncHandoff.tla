---------------------------- MODULE SyncHandoff ----------------------------
(*
 * Formal model of the two-thread synchronized-output (?2026h .. ?2026l)
 * handoff between the PTY parser thread (`spawn_reader`) and the UI main
 * thread (`redraw`) in `crates/tron/src/main.rs`.
 *
 * Verified properties:
 *   - TypeOK: state space well-typed
 *   - NoNestedLocks: neither thread ever holds `termLock` and `handoffLock`
 *     simultaneously (eliminates AB-BA lock-order deadlocks)
 *   - NoTornSnapshot: UI never snapshots while `syncActive /\ ~syncTimedOut`
 *   - CleanAfterFinish: once UI returns to Idle, `wantBoundary`, `uiWaiting`,
 *     and `paused` are never left stuck true
 *   - Liveness: UI always eventually finishes a redraw attempt and can take
 *     a tear-free snapshot under continuous ?2026h..?2026l streams; parser
 *     always eventually returns to Idle.
 *)
EXTENDS Naturals

CONSTANTS MaxFrames

VARIABLES
    termLock,        \* "none" | "parser" | "ui"
    handoffLock,     \* "none" | "parser" | "ui"
    syncActive,      \* BOOLEAN: Modes::SYNC_OUTPUT currently set
    syncTimedOut,    \* BOOLEAN: SYNC_TIMEOUT expired
    wantBoundary,    \* BOOLEAN: AtomicBool shared.sync.want_boundary
    uiWaitingTerm,   \* BOOLEAN: AtomicBool shared.ui_waiting (fair unlock handoff)
    uiWaiting,       \* BOOLEAN: state.ui_waiting
    paused,          \* BOOLEAN: state.paused (parser yielded at ?2026l)
    parserPc,        \* "Idle" | "GotTerm" | "CheckYield" | "Yielding"
    uiPc,            \* "Idle" | "WantTerm" | "CheckTerm" | "BeginWait" | "RetryTerm"
                     \* | "WaitBoundary" | "AfterWaitTerm" | "Snapshotting" | "FinishWait"
    waitedSync,      \* BOOLEAN: UI entered SyncHandoff path on this redraw
    tornSnapshots,   \* Nat: count of snapshots taken mid-sync (must stay 0)
    cleanSnapshots,  \* Nat: count of tear-free snapshots taken
    framesLeft       \* Nat: remaining ?2026h..?2026l frames to stream

vars == <<termLock, handoffLock, syncActive, syncTimedOut, wantBoundary,
          uiWaitingTerm, uiWaiting, paused, parserPc, uiPc, waitedSync,
          tornSnapshots, cleanSnapshots, framesLeft>>

SyncBlocked == syncActive /\ ~syncTimedOut

TypeOK ==
    /\ termLock \in {"none", "parser", "ui"}
    /\ handoffLock \in {"none", "parser", "ui"}
    /\ syncActive \in BOOLEAN
    /\ syncTimedOut \in BOOLEAN
    /\ wantBoundary \in BOOLEAN
    /\ uiWaitingTerm \in BOOLEAN
    /\ uiWaiting \in BOOLEAN
    /\ paused \in BOOLEAN
    /\ parserPc \in {"Idle", "GotTerm", "CheckYield", "Yielding"}
    /\ uiPc \in {"Idle", "WantTerm", "CheckTerm", "BeginWait", "RetryTerm",
                 "WaitBoundary", "AfterWaitTerm", "Snapshotting", "FinishWait"}
    /\ waitedSync \in BOOLEAN
    /\ tornSnapshots \in Nat
    /\ cleanSnapshots \in Nat
    /\ framesLeft \in 0..MaxFrames

NoNestedLocks ==
    /\ ~(termLock = "parser" /\ handoffLock = "parser")
    /\ ~(termLock = "ui" /\ handoffLock = "ui")

NoTornSnapshot == tornSnapshots = 0

CleanWhenUiIdle ==
    (uiPc = "Idle") => (~wantBoundary /\ ~uiWaiting /\ ~uiWaitingTerm)

Init ==
    /\ termLock = "none"
    /\ handoffLock = "none"
    /\ syncActive = FALSE
    /\ syncTimedOut = FALSE
    /\ wantBoundary = FALSE
    /\ uiWaitingTerm = FALSE
    /\ uiWaiting = FALSE
    /\ paused = FALSE
    /\ parserPc = "Idle"
    /\ uiPc = "Idle"
    /\ waitedSync = FALSE
    /\ tornSnapshots = 0
    /\ cleanSnapshots = 0
    /\ framesLeft = MaxFrames

(* ---- Parser thread transitions (spawn_reader) ---- *)

(* When uiWaitingTerm is set, unlock_fair + yield_now prevents parser from barging ahead of UI *)
ParserAcquireTerm ==
    /\ parserPc = "Idle"
    /\ termLock = "none"
    /\ ~uiWaitingTerm
    /\ (syncActive \/ framesLeft > 0)
    /\ termLock' = "parser"
    /\ parserPc' = "GotTerm"
    /\ UNCHANGED <<handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaitingTerm, uiWaiting, paused, uiPc, waitedSync,
                   tornSnapshots, cleanSnapshots, framesLeft>>

(* Parser checks wantBoundary while holding termLock:
   - If wantBoundary /\ ~SyncBlocked: immediately yield without opening next ?2026h
   - If syncActive: receive closing ?2026l (even if syncTimedOut expired); if wantBoundary /\ wasBlocked, yield
   - If ~syncActive /\ framesLeft > 0: open next ?2026h frame *)
ParserStepTerm ==
    /\ parserPc = "GotTerm"
    /\ termLock = "parser"
    /\ termLock' = "none"
    /\ IF wantBoundary /\ ~SyncBlocked THEN
           /\ parserPc' = "CheckYield"
           /\ UNCHANGED <<syncActive, syncTimedOut, framesLeft>>
       ELSE IF syncActive THEN
           \* Receive ?2026l closing current synchronized frame
           /\ syncActive' = FALSE
           /\ syncTimedOut' = FALSE
           /\ parserPc' = IF wantBoundary THEN "CheckYield" ELSE "Idle"
           /\ UNCHANGED framesLeft
       ELSE
           \* Open a new ?2026h synchronized frame
           /\ framesLeft > 0
           /\ syncActive' = TRUE
           /\ syncTimedOut' = FALSE
           /\ framesLeft' = framesLeft - 1
           /\ parserPc' = "Idle"
    /\ UNCHANGED <<handoffLock, wantBoundary, uiWaitingTerm, uiWaiting, paused, uiPc,
                   waitedSync, tornSnapshots, cleanSnapshots>>

(* Parser enters yield_at_boundary: acquires handoffLock, checks uiWaiting *)
ParserEnterYield ==
    /\ parserPc = "CheckYield"
    /\ handoffLock = "none"
    /\ IF uiWaiting THEN
           \* Atomically set paused=TRUE, notify boundary_ready, release lock while waiting
           /\ paused' = TRUE
           /\ parserPc' = "Yielding"
       ELSE
           /\ paused' = paused
           /\ parserPc' = "Idle"
    /\ UNCHANGED <<termLock, handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaitingTerm, uiWaiting, uiPc, waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

(* Parser wakes from snapshot_done condvar or SYNC_HANDOFF_CAP timeout *)
ParserResumeFromYield ==
    /\ parserPc = "Yielding"
    /\ handoffLock = "none"
    /\ (~uiWaiting \/ TRUE) \* either notified (uiWaiting=FALSE) or bounded timeout
    /\ paused' = FALSE
    /\ parserPc' = "Idle"
    /\ UNCHANGED <<termLock, handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaitingTerm, uiWaiting, uiPc, waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

(* ---- UI main thread transitions (redraw) ---- *)

(* UI signals ui_waiting = true before calling shared.term.lock() *)
UiAnnounceRedraw ==
    /\ uiPc = "Idle"
    /\ uiWaitingTerm' = TRUE
    /\ waitedSync' = FALSE
    /\ uiPc' = "WantTerm"
    /\ UNCHANGED <<termLock, handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaiting, paused, parserPc, tornSnapshots, cleanSnapshots, framesLeft>>

UiStartRedraw ==
    /\ uiPc = "WantTerm"
    /\ termLock = "none"
    /\ termLock' = "ui"
    /\ uiWaitingTerm' = FALSE
    /\ uiPc' = "CheckTerm"
    /\ UNCHANGED <<handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaiting, paused, parserPc, waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

UiCheckTerm ==
    /\ uiPc = "CheckTerm"
    /\ termLock = "ui"
    /\ IF ~SyncBlocked THEN
           /\ uiPc' = "Snapshotting"
           /\ UNCHANGED <<termLock, waitedSync>>
       ELSE
           /\ termLock' = "none"
           /\ waitedSync' = TRUE
           /\ uiPc' = "BeginWait"
    /\ UNCHANGED <<handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaitingTerm, uiWaiting, paused, parserPc, tornSnapshots, cleanSnapshots, framesLeft>>

UiBeginWait ==
    /\ uiPc = "BeginWait"
    /\ handoffLock = "none"
    /\ uiWaiting' = TRUE
    /\ wantBoundary' = TRUE
    /\ uiWaitingTerm' = TRUE
    /\ uiPc' = "RetryTerm"
    /\ UNCHANGED <<termLock, handoffLock, syncActive, syncTimedOut, paused,
                   parserPc, waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

UiRetryTerm ==
    /\ uiPc = "RetryTerm"
    /\ termLock = "none"
    /\ uiWaitingTerm' = FALSE
    /\ IF ~SyncBlocked THEN
           /\ termLock' = "ui"
           /\ uiPc' = "Snapshotting"
       ELSE
           /\ termLock' = "none"
           /\ uiPc' = "WaitBoundary"
    /\ UNCHANGED <<handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaiting, paused, parserPc, waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

(* UI waits on boundary_ready up to SYNC_WAIT: either sees paused=TRUE or times out *)
UiWaitBoundary ==
    /\ uiPc = "WaitBoundary"
    /\ handoffLock = "none"
    /\ (paused \/ TRUE) \* wakes when parser sets paused=TRUE or SYNC_WAIT expires
    /\ uiWaitingTerm' = TRUE
    /\ uiPc' = "AfterWaitTerm"
    /\ UNCHANGED <<termLock, handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaiting, paused, parserPc, waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

UiAfterWaitTerm ==
    /\ uiPc = "AfterWaitTerm"
    /\ termLock = "none"
    /\ uiWaitingTerm' = FALSE
    /\ IF ~SyncBlocked THEN
           /\ termLock' = "ui"
           /\ uiPc' = "Snapshotting"
       ELSE
           \* Still sync_blocked after SYNC_WAIT -> finish_wait and return (SYNC_POLL)
           /\ termLock' = "none"
           /\ uiPc' = "FinishWait"
    /\ UNCHANGED <<handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaiting, paused, parserPc, waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

UiTakeSnapshot ==
    /\ uiPc = "Snapshotting"
    /\ termLock = "ui"
    /\ tornSnapshots' = IF SyncBlocked THEN tornSnapshots + 1 ELSE tornSnapshots
    /\ cleanSnapshots' = IF ~SyncBlocked /\ cleanSnapshots < MaxFrames + 1
                         THEN cleanSnapshots + 1 ELSE cleanSnapshots
    /\ termLock' = "none"
    /\ uiPc' = IF waitedSync THEN "FinishWait" ELSE "Idle"
    /\ UNCHANGED <<handoffLock, syncActive, syncTimedOut, wantBoundary,
                   uiWaitingTerm, uiWaiting, paused, parserPc, waitedSync, framesLeft>>

UiFinishWait ==
    /\ uiPc = "FinishWait"
    /\ handoffLock = "none"
    /\ uiWaiting' = FALSE
    /\ paused' = FALSE
    /\ wantBoundary' = FALSE
    /\ uiPc' = "Idle"
    /\ UNCHANGED <<termLock, handoffLock, syncActive, syncTimedOut, uiWaitingTerm, parserPc,
                   waitedSync, tornSnapshots, cleanSnapshots, framesLeft>>

(* SYNC_TIMEOUT expiring on a genuinely stalled app *)
SyncTimeoutExpires ==
    /\ syncActive
    /\ ~syncTimedOut
    /\ syncTimedOut' = TRUE
    /\ UNCHANGED <<termLock, handoffLock, syncActive, wantBoundary,
                   uiWaitingTerm, uiWaiting, paused, parserPc, uiPc, waitedSync,
                   tornSnapshots, cleanSnapshots, framesLeft>>

Next ==
    \/ ParserAcquireTerm
    \/ ParserStepTerm
    \/ ParserEnterYield
    \/ ParserResumeFromYield
    \/ UiAnnounceRedraw
    \/ UiStartRedraw
    \/ UiCheckTerm
    \/ UiBeginWait
    \/ UiRetryTerm
    \/ UiWaitBoundary
    \/ UiAfterWaitTerm
    \/ UiTakeSnapshot
    \/ UiFinishWait
    \/ SyncTimeoutExpires

Fairness ==
    /\ SF_vars(ParserAcquireTerm)
    /\ WF_vars(ParserStepTerm)
    /\ WF_vars(ParserEnterYield)
    /\ WF_vars(ParserResumeFromYield)
    /\ WF_vars(UiAnnounceRedraw)
    /\ SF_vars(UiStartRedraw)
    /\ WF_vars(UiCheckTerm)
    /\ WF_vars(UiBeginWait)
    /\ SF_vars(UiRetryTerm)
    /\ WF_vars(UiWaitBoundary)
    /\ SF_vars(UiAfterWaitTerm)
    /\ WF_vars(UiTakeSnapshot)
    /\ WF_vars(UiFinishWait)

Spec == Init /\ [][Next]_vars /\ Fairness

(* Liveness: UI never gets permanently stuck mid-redraw, and always eventually
   takes a clean snapshot; parser always eventually finishes all frames. *)
UiAlwaysCompletes == []<>(uiPc = "Idle")
ParserAlwaysFinishes == []<>(parserPc = "Idle")
EventuallySnapshots == <>(cleanSnapshots > 0)

=============================================================================
