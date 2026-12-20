//! Feeds arbitrary bytes to the parser and terminal, with resizes, snapshots,
//! selections, link lookups and searches mixed in. Any panic or invariant
//! violation (incremental vs fresh snapshot drift, orphaned wide-char halves)
//! is a bug.
#![no_main]

use libfuzzer_sys::fuzz_target;
use tron_core::{Flags, Parser, Point, Selection, SelectionKind, Snapshot, Terminal};

fn check_invariants(term: &Terminal, snap: &Snapshot) {
    let grid = term.grid();
    assert_eq!(snap.rows(), grid.rows());
    assert_eq!(snap.cols, grid.cols());
    for y in 0..grid.rows() {
        let row = grid.visible_row(y);
        assert_eq!(snap.rows[y].cells, row.cells, "incremental snapshot diverged on row {y}");
        let cols = grid.cols();
        for x in 0..cols {
            let flags = row.cells[x].flags;
            assert!(!(flags.contains(Flags::WIDE) && flags.contains(Flags::WIDE_SPACER)));
            if flags.contains(Flags::WIDE) {
                assert!(x + 1 < cols && row.cells[x + 1].flags.contains(Flags::WIDE_SPACER));
            }
            if flags.contains(Flags::WIDE_SPACER) {
                let is_wrap_pad = x + 1 == cols && row.wrapped;
                assert!(is_wrap_pad || (x > 0 && row.cells[x - 1].flags.contains(Flags::WIDE)));
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 4 {
        return;
    }
    let cols = 1 + usize::from(data[0] % 40);
    let rows = 1 + usize::from(data[1] % 20);
    let mut term = Terminal::new(cols, rows, usize::from(data[2]));
    term.set_cell_pixels(8, 16);
    let mut parser = Parser::new();
    let mut snapshot = Snapshot::default();
    for chunk in data[3..].chunks(37) {
        parser.advance(&mut term, chunk);
        let last = chunk[chunk.len() - 1];
        match chunk[0] % 16 {
            0 => term.resize(1 + usize::from(last % 50), 1 + usize::from(chunk[0] % 25)),
            1 => {
                term.snapshot(&mut snapshot);
                check_invariants(&term, &snapshot);
            }
            2 => {
                let grid = term.grid();
                let anchor = Point::new(grid.oldest_line(), usize::from(chunk[0]) % grid.cols());
                let head = Point::new(grid.last_line(), usize::from(last) % grid.cols());
                let kind = [SelectionKind::Simple, SelectionKind::Word, SelectionKind::Line, SelectionKind::Block]
                    [usize::from(chunk[0]) % 4];
                term.set_selection(Some(Selection { kind, anchor, head }));
                let _ = term.selection_text();
            }
            3 => {
                let grid = term.grid();
                let point = term.viewport_point(usize::from(chunk[0]), usize::from(last));
                let _ = term.link_at(point);
                let _ = grid.rows();
                let query = String::from_utf8_lossy(&chunk[1..chunk.len().min(4)]).into_owned();
                let _ = term.search(&query, Some(point), chunk[0] & 1 == 0);
            }
            4 => term.scroll_display(isize::from(chunk[0] as i8)),
            _ => {}
        }
        let _ = term.take_responses();
        let _ = term.take_events();
    }
    term.snapshot(&mut snapshot);
    check_invariants(&term, &snapshot);
});
