//! Differential property-based tests for `tron-core`.
//!
//! Verifies:
//! 1. Incremental `Terminal::snapshot` (including `shift` and signed `region_shift`)
//!    is cell-for-cell identical to a fresh full snapshot after arbitrary scroll,
//!    margin, wide-character, erase, alt-screen, and resize sequences.
//! 2. Wide-character (`Flags::WIDE` / `Flags::WIDE_SPACER`) pairing invariants
//!    never break under arbitrary VT operations, partial-width scrolls, rect ops,
//!    or resizes.
//! 3. Parser chunk-splitting invariance: arbitrary byte streams produce identical
//!    terminal state regardless of chunk boundaries.
//! 4. `SixelDecoder` and `parse_color_spec` never panic on arbitrary input.

use proptest::prelude::*;
use tron_core::palette::parse_color_spec;
use tron_core::sixel::SixelDecoder;
use tron_core::{Flags, Params, Parser, Snapshot, Terminal};

#[derive(Clone, Debug)]
enum Op {
    SetMargins(usize, usize),
    ScrollUp(usize),
    ScrollDown(usize),
    InsertLines(usize),
    DeleteLines(usize),
    Move(usize, usize),
    PrintAscii(String),
    PrintWide,
    PrintCombining,
    EraseDisplay(u8),
    EraseLine(u8),
    ScrollDisplay(isize),
    AltScreen(bool),
    Resize(usize, usize),
    Rect(u8, usize, usize, usize, usize),
    InsertChars(usize),
    DeleteChars(usize),
    EraseChars(usize),
    LeftRightMargins(Option<(usize, usize)>),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (1usize..=8, 1usize..=8).prop_map(|(a, b)| Op::SetMargins(a.min(b), a.max(b))),
        (1usize..=6).prop_map(Op::ScrollUp),
        (1usize..=6).prop_map(Op::ScrollDown),
        (1usize..=6).prop_map(Op::InsertLines),
        (1usize..=6).prop_map(Op::DeleteLines),
        (1usize..=8, 1usize..=10).prop_map(|(r, c)| Op::Move(r, c)),
        "[a-zA-Z0-9 ]{1,8}".prop_map(Op::PrintAscii),
        Just(Op::PrintWide),
        Just(Op::PrintCombining),
        (0u8..=2).prop_map(Op::EraseDisplay),
        (0u8..=2).prop_map(Op::EraseLine),
        (-4isize..=4).prop_map(Op::ScrollDisplay),
        any::<bool>().prop_map(Op::AltScreen),
        (3usize..=10, 3usize..=10).prop_map(|(c, r)| Op::Resize(c, r)),
        (0u8..=3, 1usize..=6, 1usize..=6, 1usize..=6, 1usize..=6).prop_map(|(k, t, l, b, r)| Op::Rect(
            k,
            t.min(b),
            l.min(r),
            t.max(b),
            l.max(r)
        )),
        (1usize..=4).prop_map(Op::InsertChars),
        (1usize..=4).prop_map(Op::DeleteChars),
        (1usize..=4).prop_map(Op::EraseChars),
        prop_oneof![
            Just(Op::LeftRightMargins(None)),
            (1usize..=6, 1usize..=8).prop_map(|(a, b)| Op::LeftRightMargins(Some((a.min(b), a.max(b))))),
        ],
    ]
}

fn apply_op(term: &mut Terminal, parser: &mut Parser, op: &Op) {
    match op {
        Op::SetMargins(t, b) => parser.advance(term, format!("\x1b[{t};{b}r").as_bytes()),
        Op::ScrollUp(n) => parser.advance(term, format!("\x1b[{n}S").as_bytes()),
        Op::ScrollDown(n) => parser.advance(term, format!("\x1b[{n}T").as_bytes()),
        Op::InsertLines(n) => parser.advance(term, format!("\x1b[{n}L").as_bytes()),
        Op::DeleteLines(n) => parser.advance(term, format!("\x1b[{n}M").as_bytes()),
        Op::Move(r, c) => parser.advance(term, format!("\x1b[{r};{c}H").as_bytes()),
        Op::PrintAscii(s) => parser.advance(term, s.as_bytes()),
        Op::PrintWide => parser.advance(term, "中".as_bytes()),
        Op::PrintCombining => parser.advance(term, "e\u{0301}".as_bytes()),
        Op::EraseDisplay(m) => parser.advance(term, format!("\x1b[{m}J").as_bytes()),
        Op::EraseLine(m) => parser.advance(term, format!("\x1b[{m}K").as_bytes()),
        Op::ScrollDisplay(d) => term.scroll_display(*d),
        Op::AltScreen(on) => parser.advance(term, if *on { b"\x1b[?1049h" } else { b"\x1b[?1049l" }),
        Op::Resize(c, r) => term.resize(*c, *r),
        Op::Rect(0, t, l, b, r) => parser.advance(term, format!("\x1b[65;{t};{l};{b};{r}$x").as_bytes()),
        Op::Rect(1, t, l, b, r) => parser.advance(term, format!("\x1b[{t};{l};{b};{r}$z").as_bytes()),
        Op::Rect(2, t, l, b, r) => parser.advance(term, format!("\x1b[{t};{l};{b};{r};1;1;1;1$v").as_bytes()),
        Op::Rect(_, t, l, b, r) => parser.advance(term, format!("\x1b[{t};{l};{b};{r};7$r").as_bytes()),
        Op::InsertChars(n) => parser.advance(term, format!("\x1b[{n}@").as_bytes()),
        Op::DeleteChars(n) => parser.advance(term, format!("\x1b[{n}P").as_bytes()),
        Op::EraseChars(n) => parser.advance(term, format!("\x1b[{n}X").as_bytes()),
        Op::LeftRightMargins(None) => parser.advance(term, b"\x1b[?69l"),
        Op::LeftRightMargins(Some((l, r))) => parser.advance(term, format!("\x1b[?69h\x1b[{l};{r}s").as_bytes()),
    }
}

fn assert_wide_invariants(term: &Terminal) {
    let grid = term.grid();
    let cols = grid.cols();
    for y in 0..grid.rows() {
        let row = grid.visible_row(y);
        assert!(row.cells.len() <= cols);
        for x in 0..row.cells.len() {
            let flags = row.cells[x].flags;
            assert!(
                !(flags.contains(Flags::WIDE) && flags.contains(Flags::WIDE_SPACER)),
                "cell ({y},{x}) has both WIDE and WIDE_SPACER"
            );
            if flags.contains(Flags::WIDE) {
                assert!(
                    x + 1 < row.cells.len() && row.cells[x + 1].flags.contains(Flags::WIDE_SPACER),
                    "orphaned WIDE at ({y},{x}) in row {:?}",
                    row.cells.iter().map(|c| (c.ch, c.flags)).collect::<Vec<_>>()
                );
            }
            if flags.contains(Flags::WIDE_SPACER) {
                // Note: a WIDE_SPACER on the very last column can be an autowrap padding cell
                // when a wide character wrapped onto the next line.
                let is_wrap_pad = x + 1 == cols && row.wrapped;
                assert!(
                    is_wrap_pad || (x > 0 && row.cells[x - 1].flags.contains(Flags::WIDE)),
                    "orphaned WIDE_SPACER at ({y},{x}) wrapped={} in row {:?}",
                    row.wrapped,
                    row.cells.iter().map(|c| (c.ch, c.flags)).collect::<Vec<_>>()
                );
            }
        }
    }
}

fn assert_snapshot_matches_grid(term: &Terminal, snap: &Snapshot) {
    let grid = term.grid();
    assert_eq!(snap.rows(), grid.rows());
    assert_eq!(snap.cols, grid.cols());
    for y in 0..grid.rows() {
        let expected = grid.visible_row(y);
        let actual = &snap.rows[y];
        assert_eq!(actual.cells.len(), grid.cols());
        assert_eq!(
            &actual.cells[..expected.cells.len()],
            &expected.cells[..],
            "snapshot mismatch on row {y} (shift={}, rshift={:?})",
            snap.shift,
            snap.region_shift
        );
        assert!(
            actual.cells[expected.cells.len()..].iter().all(|c| *c == tron_core::Cell::BLANK),
            "non-blank padding on row {y}"
        );
        assert_eq!(actual.line_size, expected.line_size, "line_size mismatch on row {y}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_incremental_snapshot_equals_live_grid(
        cols in 4usize..=10,
        rows in 3usize..=8,
        ops in prop::collection::vec(op_strategy(), 1..40),
        take_every in 1usize..=4,
    ) {
        let mut term = Terminal::new(cols, rows, 50);
        let mut parser = Parser::new();
        let mut snap = Snapshot::default();
        term.snapshot(&mut snap);
        assert_snapshot_matches_grid(&term, &snap);

        for (idx, op) in ops.iter().enumerate() {
            apply_op(&mut term, &mut parser, op);
            assert_wide_invariants(&term);
            if idx % take_every == 0 {
                term.snapshot(&mut snap);
                assert_snapshot_matches_grid(&term, &snap);
            }
        }
        term.snapshot(&mut snap);
        assert_snapshot_matches_grid(&term, &snap);
    }

    #[test]
    fn prop_parser_chunk_invariance(
        data in prop::collection::vec(any::<u8>(), 0..128),
        chunk_size in 1usize..=17,
    ) {
        let mut t1 = Terminal::new(20, 8, 50);
        let mut p1 = Parser::new();
        p1.advance(&mut t1, &data);

        let mut t2 = Terminal::new(20, 8, 50);
        let mut p2 = Parser::new();
        for chunk in data.chunks(chunk_size) {
            p2.advance(&mut t2, chunk);
        }

        assert_eq!(t1.cursor(), t2.cursor());
        assert_eq!(t1.modes(), t2.modes());
        assert_eq!(t1.is_alt_screen(), t2.is_alt_screen());
        for y in 0..t1.rows() {
            assert_eq!(t1.grid().visible_row(y).cells, t2.grid().visible_row(y).cells);
        }
        assert_wide_invariants(&t1);
    }

    #[test]
    fn prop_sixel_and_palette_never_panic(data in prop::collection::vec(any::<u8>(), 0..96)) {
        let _ = parse_color_spec(&data);
        let mut decoder = SixelDecoder::new(&Params::default());
        for &b in &data {
            decoder.put(b);
        }
        let _ = decoder.finish([0, 0, 0]);
    }
}
