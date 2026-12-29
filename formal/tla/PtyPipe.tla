---------------------------- MODULE PtyPipe ----------------------------
(*
  Formal specification of the non-blocking PTY reader <-> parser pipe in
  `crates/tron/src/main.rs` (`spawn_reader`, `Inbox`, `Pipe`).

  Verifies the transition-only condvar wake protocol (`parser_waiting`,
  `reader_waiting`), backpressure (`INBOX_LIMIT`), and EOF drain ordering:
    - No lost wakeups (neither thread can sleep permanently while progress is enabled).
    - Conservation of bytes (every byte read from the PTY is parsed before exit).
    - Clean termination (after PTY EOF, parser parses all bytes and sets `exited`).
*)
EXTENDS Naturals, TLC

CONSTANTS
    MAX_BYTES,      \* Total bytes produced by the PTY before EOF
    INBOX_LIMIT     \* Backpressure threshold on `inbox_bytes`

VARIABLES
    pty_remaining,  \* Bytes still unread in kernel PTY buffer (0..MAX_BYTES)
    pty_eof,        \* Kernel PTY reached EOF after pty_remaining = 0
    inbox_bytes,    \* Bytes currently queued in Inbox.bytes
    inbox_closed,   \* Inbox.closed flag
    parser_waiting, \* Inbox.parser_waiting flag
    reader_waiting, \* Inbox.reader_waiting flag
    reader_pc,      \* "read", "wait_drained", "notify_filled", "eof_notify", "done"
    reader_chunk,   \* Bytes drained in current nonblocking burst (0..2)
    reader_saw_eof, \* Whether EOF was observed in the same burst after reading bytes
    reader_wake,    \* Captured `wake_parser` boolean after unlocking inbox
    parser_pc,      \* "take", "wait_filled", "notify_drained", "parse", "done"
    parser_batch,   \* Bytes currently held in parser's local `batch`
    parser_wake,    \* Captured `wake_reader` boolean after unlocking inbox
    parsed_total,   \* Total bytes parsed by pty-parser
    exited          \* Shared.exited set by pty-parser on clean shutdown

vars == <<pty_remaining, pty_eof, inbox_bytes, inbox_closed, parser_waiting,
          reader_waiting, reader_pc, reader_chunk, reader_saw_eof, reader_wake,
          parser_pc, parser_batch, parser_wake, parsed_total, exited>>

TypeOK ==
    /\ pty_remaining \in 0..MAX_BYTES
    /\ pty_eof \in BOOLEAN
    /\ inbox_bytes \in 0..(INBOX_LIMIT + 2)
    /\ inbox_closed \in BOOLEAN
    /\ parser_waiting \in BOOLEAN
    /\ reader_waiting \in BOOLEAN
    /\ reader_pc \in {"read", "wait_drained", "notify_filled", "eof_notify", "done"}
    /\ reader_chunk \in 0..2
    /\ reader_saw_eof \in BOOLEAN
    /\ reader_wake \in BOOLEAN
    /\ parser_pc \in {"take", "wait_filled", "notify_drained", "parse", "done"}
    /\ parser_batch \in 0..(INBOX_LIMIT + 2)
    /\ parser_wake \in BOOLEAN
    /\ parsed_total \in 0..MAX_BYTES
    /\ exited \in BOOLEAN

Init ==
    /\ pty_remaining = MAX_BYTES
    /\ pty_eof = FALSE
    /\ inbox_bytes = 0
    /\ inbox_closed = FALSE
    /\ parser_waiting = FALSE
    /\ reader_waiting = FALSE
    /\ reader_pc = "read"
    /\ reader_chunk = 0
    /\ reader_saw_eof = FALSE
    /\ reader_wake = FALSE
    /\ parser_pc = "take"
    /\ parser_batch = 0
    /\ parser_wake = FALSE
    /\ parsed_total = 0
    /\ exited = FALSE

\* ---- pty-reader actions ----

\* Nonblocking drain: reads 1 or 2 bytes (or observes EOF right after draining).
ReaderDrainBytes ==
    /\ reader_pc = "read"
    /\ pty_remaining > 0
    /\ \E n \in 1..2 :
        /\ n <= pty_remaining
        /\ \E hit_eof \in (IF pty_remaining - n = 0 THEN {FALSE, TRUE} ELSE {FALSE}) :
            /\ pty_remaining' = pty_remaining - n
            /\ pty_eof' = (pty_eof \/ hit_eof)
            /\ reader_chunk' = n
            /\ reader_saw_eof' = hit_eof
            /\ IF inbox_bytes >= INBOX_LIMIT
               THEN /\ reader_waiting' = TRUE
                    /\ reader_pc' = "wait_drained"
                    /\ UNCHANGED <<inbox_bytes, parser_waiting, reader_wake>>
               ELSE /\ inbox_bytes' = inbox_bytes + n
                    /\ reader_wake' = parser_waiting
                    /\ parser_waiting' = FALSE
                    /\ reader_pc' = "notify_filled"
                    /\ UNCHANGED reader_waiting
            /\ UNCHANGED <<inbox_closed, parser_pc, parser_batch, parser_wake, parsed_total, exited>>

\* Reader observes EOF with 0 bytes left to drain.
ReaderObserveEof ==
    /\ reader_pc = "read"
    /\ pty_remaining = 0
    /\ pty_eof' = TRUE
    /\ inbox_closed' = TRUE
    /\ reader_wake' = parser_waiting
    /\ parser_waiting' = FALSE
    /\ reader_pc' = "eof_notify"
    /\ UNCHANGED <<pty_remaining, inbox_bytes, reader_waiting, reader_chunk, reader_saw_eof,
                   parser_pc, parser_batch, parser_wake, parsed_total, exited>>

\* Spurious wake or re-check while waiting on `drained` when space is available.
ReaderFinishWaitDrained ==
    /\ reader_pc = "wait_drained"
    /\ reader_waiting = FALSE
    /\ IF inbox_bytes >= INBOX_LIMIT
       THEN /\ reader_waiting' = TRUE
            /\ UNCHANGED <<inbox_bytes, parser_waiting, reader_pc, reader_wake>>
       ELSE /\ inbox_bytes' = inbox_bytes + reader_chunk
            /\ reader_wake' = parser_waiting
            /\ parser_waiting' = FALSE
            /\ reader_pc' = "notify_filled"
            /\ UNCHANGED reader_waiting
    /\ UNCHANGED <<pty_remaining, pty_eof, inbox_closed, reader_chunk, reader_saw_eof,
                   parser_pc, parser_batch, parser_wake, parsed_total, exited>>

\* Reader performs transition-only `filled.notify_one()` outside the lock.
ReaderNotifyFilled ==
    /\ reader_pc = "notify_filled"
    /\ IF reader_saw_eof
       THEN /\ inbox_closed' = TRUE
            /\ reader_wake' = parser_waiting
            /\ parser_waiting' = FALSE
            /\ reader_pc' = "eof_notify"
            /\ reader_chunk' = 0
            /\ reader_saw_eof' = FALSE
       ELSE /\ reader_pc' = "read"
            /\ reader_chunk' = 0
            /\ reader_wake' = FALSE
            /\ UNCHANGED <<inbox_closed, parser_waiting, reader_saw_eof>>
    /\ UNCHANGED <<pty_remaining, pty_eof, inbox_bytes, reader_waiting,
                   parser_pc, parser_batch, parser_wake, parsed_total, exited>>

\* Reader finishes EOF notification and exits thread.
ReaderFinishEof ==
    /\ reader_pc = "eof_notify"
    /\ reader_pc' = "done"
    /\ reader_wake' = FALSE
    /\ UNCHANGED <<pty_remaining, pty_eof, inbox_bytes, inbox_closed, parser_waiting,
                   reader_waiting, reader_chunk, reader_saw_eof,
                   parser_pc, parser_batch, parser_wake, parsed_total, exited>>

\* ---- pty-parser actions ----

\* Parser locks inbox: takes batch, sleeps on `filled`, or exits on closed+empty.
ParserTake ==
    /\ parser_pc = "take"
    /\ IF inbox_bytes > 0
       THEN /\ parser_batch' = inbox_bytes
            /\ inbox_bytes' = 0
            /\ parser_wake' = reader_waiting
            /\ reader_waiting' = FALSE
            /\ parser_pc' = "notify_drained"
            /\ UNCHANGED <<parser_waiting, exited>>
       ELSE IF inbox_closed
       THEN /\ parser_pc' = "done"
            /\ exited' = TRUE
            /\ UNCHANGED <<inbox_bytes, parser_waiting, reader_waiting, parser_batch, parser_wake>>
       ELSE /\ parser_waiting' = TRUE
            /\ parser_pc' = "wait_filled"
            /\ UNCHANGED <<inbox_bytes, reader_waiting, parser_batch, parser_wake, exited>>
    /\ UNCHANGED <<pty_remaining, pty_eof, inbox_closed, reader_pc, reader_chunk,
                   reader_saw_eof, reader_wake, parsed_total>>

\* Parser wakes from `filled.wait` only after reader cleared `parser_waiting` (notified it).
ParserWakeFilled ==
    /\ parser_pc = "wait_filled"
    /\ parser_waiting = FALSE
    /\ parser_pc' = "take"
    /\ UNCHANGED <<pty_remaining, pty_eof, inbox_bytes, inbox_closed, parser_waiting,
                   reader_waiting, reader_pc, reader_chunk, reader_saw_eof, reader_wake,
                   parser_batch, parser_wake, parsed_total, exited>>

\* Parser performs transition-only `drained.notify_one()` outside the lock.
ParserNotifyDrained ==
    /\ parser_pc = "notify_drained"
    /\ parser_wake' = FALSE
    /\ parser_pc' = "parse"
    /\ UNCHANGED <<pty_remaining, pty_eof, inbox_bytes, inbox_closed, parser_waiting,
                   reader_waiting, reader_pc, reader_chunk, reader_saw_eof, reader_wake,
                   parser_batch, parsed_total, exited>>

\* Parser advances terminal state with its local batch.
ParserParse ==
    /\ parser_pc = "parse"
    /\ parsed_total' = parsed_total + parser_batch
    /\ parser_batch' = 0
    /\ parser_pc' = "take"
    /\ UNCHANGED <<pty_remaining, pty_eof, inbox_bytes, inbox_closed, parser_waiting,
                   reader_waiting, reader_pc, reader_chunk, reader_saw_eof, reader_wake,
                   parser_wake, exited>>

Done ==
    /\ reader_pc = "done"
    /\ parser_pc = "done"
    /\ UNCHANGED vars

Next ==
    \/ ReaderDrainBytes
    \/ ReaderObserveEof
    \/ ReaderFinishWaitDrained
    \/ ReaderNotifyFilled
    \/ ReaderFinishEof
    \/ ParserTake
    \/ ParserWakeFilled
    \/ ParserNotifyDrained
    \/ ParserParse
    \/ Done

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* ---- Safety invariants ----

\* Exact byte conservation at every instant across kernel, reader burst, inbox, parser batch, and parsed total.
BytesConserved ==
    pty_remaining + (IF reader_pc = "wait_drained" THEN reader_chunk ELSE 0)
        + inbox_bytes + parser_batch + parsed_total = MAX_BYTES

\* Never enter a lost-wakeup state where a thread sleeps while its wake condition is already true.
NoLostWakeup ==
    /\ ~(parser_waiting /\ (inbox_bytes > 0 \/ inbox_closed))
    /\ ~(reader_waiting /\ inbox_bytes < INBOX_LIMIT)

\* Parser never sets `exited` until every byte produced by the PTY has been parsed.
CleanExit ==
    exited => (parsed_total = MAX_BYTES /\ inbox_bytes = 0 /\ inbox_closed)

\* ---- Liveness properties ----

EventualCleanExit == <>(exited /\ parsed_total = MAX_BYTES /\ reader_pc = "done" /\ parser_pc = "done")

=============================================================================
