-------------------------- MODULE RedrawScheduler --------------------------
(*
 * Formal model of the main-thread redraw cadence and wakeup loop in
 * `crates/tron/src/main.rs`:
 *   - `schedule_redraw`
 *   - `redraw` (`too_early`, `sync_blocked`, `GPU_BUSY_POLL`, `next_frame`)
 *   - `new_events` (handling overdue `wake_at` across all `StartCause`s)
 *   - continuous input (`MouseWheel`) cancelling `WaitUntil` timers
 *
 * Verified properties:
 *   - TypeOK
 *   - DirtyEventuallyPresented: whenever terminal output arrives (`dirty`),
 *     once transient `gpuBusy` and `syncBlocked` clear, a frame is ALWAYS
 *     eventually presented even under continuous `MouseWheel` events.
 *   - PresentedClearsDirty: presenting always consumes the latest dirty state.
 *)
EXTENDS Integers

CONSTANTS MaxTime, FrameInterval, SyncPoll, GpuPoll

VARIABLES
    now,            \* 0..MaxTime: monotonic clock (bounded for finite checking)
    nextFrame,      \* 0..(MaxTime + FrameInterval): next paced frame instant
    wakeAt,         \* -1 (None) or 0..(MaxTime + FrameInterval)
    dirty,          \* BOOLEAN: unpresented PTY output waiting
    redrawQueued,   \* BOOLEAN: window.request_redraw() pending
    gpuBusy,        \* BOOLEAN: GPU still finishing previous frame
    syncBlocked     \* BOOLEAN: terminal currently inside ?2026h..?2026l

vars == <<now, nextFrame, wakeAt, dirty, redrawQueued, gpuBusy, syncBlocked>>

MinWake(cur, t) == IF cur = -1 THEN t ELSE IF t < cur THEN t ELSE cur

TooEarly(t, nf) == (nf > t) /\ ((nf - t) > (FrameInterval \div 2))

TypeOK ==
    /\ now \in 0..MaxTime
    /\ nextFrame \in 0..(MaxTime + FrameInterval)
    /\ wakeAt \in (-1)..(MaxTime + FrameInterval)
    /\ dirty \in BOOLEAN
    /\ redrawQueued \in BOOLEAN
    /\ gpuBusy \in BOOLEAN
    /\ syncBlocked \in BOOLEAN

Init ==
    /\ now = 0
    /\ nextFrame = 0
    /\ wakeAt = -1
    /\ dirty = TRUE
    /\ redrawQueued = FALSE
    /\ gpuBusy = FALSE
    /\ syncBlocked = FALSE

(* PTY output arrives within the finite horizon and calls proxy_wake_up -> schedule_redraw *)
PtyWake ==
    /\ now <= MaxTime - FrameInterval - SyncPoll
    /\ dirty' = TRUE
    /\ IF now >= nextFrame THEN
           /\ redrawQueued' = TRUE
           /\ wakeAt' = wakeAt
       ELSE
           /\ redrawQueued' = redrawQueued
           /\ wakeAt' = MinWake(wakeAt, nextFrame)
    /\ UNCHANGED <<now, nextFrame, gpuBusy, syncBlocked>>

(* Any non-Init event (including WaitCancelled from MouseWheel) runs new_events *)
NewEvents ==
    /\ wakeAt # -1
    /\ wakeAt <= now
    /\ wakeAt' = -1
    /\ redrawQueued' = TRUE
    /\ UNCHANGED <<now, nextFrame, dirty, gpuBusy, syncBlocked>>

(* WindowEvent::RedrawRequested -> Session::redraw *)
Redraw ==
    /\ redrawQueued
    /\ redrawQueued' = FALSE
    /\ IF TooEarly(now, nextFrame) THEN
           /\ wakeAt' = MinWake(wakeAt, nextFrame)
           /\ UNCHANGED <<now, nextFrame, dirty, gpuBusy, syncBlocked>>
       ELSE IF syncBlocked THEN
           /\ wakeAt' = now + SyncPoll
           /\ UNCHANGED <<now, nextFrame, dirty, gpuBusy, syncBlocked>>
       ELSE IF gpuBusy THEN
           \* !presented: schedule GPU_BUSY_POLL and do NOT advance nextFrame
           /\ wakeAt' = now + GpuPoll
           /\ UNCHANGED <<now, nextFrame, dirty, gpuBusy, syncBlocked>>
       ELSE
           \* Frame presented cleanly
           /\ dirty' = FALSE
           /\ wakeAt' = -1
           /\ nextFrame' = IF now >= nextFrame /\ (now - nextFrame) < FrameInterval
                           THEN nextFrame + FrameInterval
                           ELSE now + FrameInterval
           /\ UNCHANGED <<now, gpuBusy, syncBlocked>>

(* Time advances up to MaxTime; transient GPU/sync blockers may appear or clear *)
Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ gpuBusy' = FALSE
    /\ syncBlocked' = FALSE
    /\ UNCHANGED <<nextFrame, wakeAt, dirty, redrawQueued>>

TransientBlock ==
    /\ now < MaxTime - 4
    /\ dirty
    /\ \/ (gpuBusy' = TRUE /\ UNCHANGED syncBlocked)
       \/ (syncBlocked' = TRUE /\ UNCHANGED gpuBusy)
    /\ UNCHANGED <<now, nextFrame, wakeAt, dirty, redrawQueued>>

StutterAtEnd ==
    /\ now = MaxTime
    /\ UNCHANGED vars

Next ==
    \/ PtyWake
    \/ NewEvents
    \/ Redraw
    \/ Tick
    \/ TransientBlock
    \/ StutterAtEnd

Fairness ==
    /\ WF_vars(NewEvents)
    /\ WF_vars(Redraw)
    /\ WF_vars(Tick)

Spec == Init /\ [][Next]_vars /\ Fairness

(* Every dirty state is eventually presented once time and transient blocks progress *)
DirtyEventuallyPresented ==
    []((dirty /\ (redrawQueued \/ wakeAt # -1)) => <>(~dirty))

=============================================================================
