use super::*;
use crate::cell::ColorKind;
use crate::parser::Parser;

fn term(cols: usize, rows: usize, input: &[u8]) -> Terminal {
    let mut t = Terminal::new(cols, rows, 100);
    Parser::new().advance(&mut t, input);
    t
}

fn line(t: &Terminal, row: usize) -> String {
    let mut out = String::new();
    let r = t.grid().row(row);
    for col in 0..r.cells.len() {
        r.push_cell_text(col, &mut out);
    }
    out.trim_end().to_string()
}

#[test]
fn fast_width_ranges_match_unicode_width() {
    // The soft hyphen takes a cell, as in glibc's wcwidth and other terminals.
    let mismatches: Vec<String> = (0..0x1_0000u32)
        .filter_map(char::from_u32)
        .filter(|&c| {
            c != '\u{AD}'
                && c != '\u{3164}'
                && !('\u{E0020}'..='\u{E007F}').contains(&c)
                && char_width(c, 1) != c.width()
        })
        .map(|c| format!("U+{:04X}", u32::from(c)))
        .collect();
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

#[test]
fn sgr_semicolon_colors_consume_their_values() {
    let t = term(10, 1, b"\x1b[38;5;196;1;48;2;1;2;3;4mX\x1b[38;5mY");
    let row = t.grid().row(0);
    assert_eq!(row.cells[0].fg.kind(), ColorKind::Indexed(196));
    assert_eq!(row.cells[0].bg.kind(), ColorKind::Rgb(1, 2, 3));
    assert!(row.cells[0].flags.contains(Flags::BOLD | Flags::UNDERLINE));
    // Truncated `38;5` consumes the `5` discriminator and does not bleed into SGR 5 (BLINK).
    assert!(!row.cells[1].flags.contains(Flags::BLINK));
}

#[test]
fn prints_and_wraps() {
    let t = term(5, 3, b"hello world");
    assert_eq!(line(&t, 0), "hello");
    assert_eq!(line(&t, 1), " worl");
    assert_eq!(line(&t, 2), "d");
    assert!(t.grid().row(0).wrapped);
}

#[test]
fn pending_wrap_does_not_scroll_early() {
    let t = term(5, 2, b"abcde");
    assert_eq!(t.cursor().row, 0);
    assert_eq!(t.cursor().col, 4);
}

#[test]
fn newline_scrolls_into_scrollback() {
    let t = term(10, 2, b"one\r\ntwo\r\nthree");
    assert_eq!(line(&t, 0), "two");
    assert_eq!(line(&t, 1), "three");
    assert_eq!(t.grid().scrollback_len(), 1);
}

#[test]
fn cursor_position_and_erase() {
    let t = term(10, 3, b"aaaaaaaaaa\x1b[1;4H\x1b[K");
    assert_eq!(line(&t, 0), "aaa");
    let t = term(10, 3, b"xxxxx\r\nyyyyy\x1b[2J");
    assert_eq!(line(&t, 0), "");
    assert_eq!(line(&t, 1), "");
}

#[test]
fn sgr_truecolor_both_forms() {
    let t = term(10, 1, b"\x1b[38;2;1;2;3;48:2::4:5:6;4:3mX");
    let cell = t.grid().row(0).cells[0];
    assert_eq!(cell.fg.kind(), ColorKind::Rgb(1, 2, 3));
    assert_eq!(cell.bg.kind(), ColorKind::Rgb(4, 5, 6));
    assert!(cell.flags.contains(Flags::CURLY_UNDERLINE));
}

#[test]
fn wide_characters_take_two_cells() {
    let t = term(4, 2, "a中b".as_bytes());
    let row = t.grid().row(0);
    assert!(row.cells[1].flags.contains(Flags::WIDE));
    assert!(row.cells[2].flags.contains(Flags::WIDE_SPACER));
    assert_eq!(row.cells[3].ch, 'b');
}

#[test]
fn wide_character_wraps_at_last_column() {
    let t = term(3, 2, "ab中".as_bytes());
    assert_eq!(line(&t, 0), "ab");
    assert!(t.grid().row(1).cells[0].flags.contains(Flags::WIDE));
}

#[test]
fn alternate_screen_preserves_primary() {
    let t = term(10, 2, b"primary\x1b[?1049hALT\x1b[?1049l");
    assert!(!t.is_alt_screen());
    assert_eq!(line(&t, 0), "primary");
    assert_eq!(t.cursor().col, 7);
}

#[test]
fn scroll_region_insert_delete_lines() {
    let t = term(5, 4, b"1\r\n2\r\n3\r\n4\x1b[2;3r\x1b[2;1H\x1b[M");
    assert_eq!(line(&t, 0), "1");
    assert_eq!(line(&t, 1), "3");
    assert_eq!(line(&t, 2), "");
    assert_eq!(line(&t, 3), "4");
}

#[test]
fn device_status_report() {
    let mut t = term(10, 5, b"\x1b[3;4H\x1b[6n\x1b[c");
    assert_eq!(t.take_responses().unwrap(), b"\x1b[3;4R\x1b[?64;4;21;22;28;52c");
}

#[test]
fn title_and_mode_query() {
    let mut t = term(10, 2, b"\x1b]2;my;title\x07\x1b[?2026h\x1b[?2026$p");
    assert_eq!(t.take_title().as_deref(), Some("my;title"));
    assert_eq!(t.take_responses().unwrap(), b"\x1b[?2026;1$y");
    assert!(t.sync_blocked());
}

#[test]
fn dec_special_graphics() {
    let t = term(5, 1, b"\x1b(0lqk\x1b(Bq");
    assert_eq!(line(&t, 0), "┌─┐q");
}

#[test]
fn combining_marks_and_emoji_sequences() {
    let t = term(10, 1, "e\u{301}x 👨\u{200D}👩 🇩🇪".as_bytes());
    let row = t.grid().row(0);
    assert_eq!(row.combining(0), Some("\u{301}"));
    assert_eq!(row.cells[1].ch, 'x');
    assert!(row.cells[3].flags.contains(Flags::WIDE));
    assert_eq!(row.combining(3), Some("\u{200D}👩"));
    assert!(row.cells[6].flags.contains(Flags::WIDE));
    assert_eq!(row.combining(6), Some("🇪"));
    assert_eq!(t.cursor().col, 8);
}

#[test]
fn variation_selector_widens() {
    let t = term(10, 1, "❤\u{FE0F}a".as_bytes());
    let row = t.grid().row(0);
    assert!(row.cells[0].flags.contains(Flags::WIDE));
    assert_eq!(row.cells[2].ch, 'a');
}

#[test]
fn osc_colors_and_clipboard() {
    let mut t = term(10, 1, b"\x1b]11;?\x07\x1b]4;1;#ff0000\x1b\\\x1b]52;c;aGVsbG8=\x07");
    assert_eq!(t.take_responses().unwrap(), b"\x1b]11;rgb:0000/0000/0000\x07");
    assert_eq!(t.palette().colors[1], [255, 0, 0]);
    assert_eq!(t.take_events(), vec![TermEvent::ClipboardStore { primary: false, text: "hello".into() }]);
}

#[test]
fn word_at_finds_the_word_under_a_cell() {
    let t = term(24, 1, b"echo Discharging now");
    assert_eq!(t.word_at(0, 7), Some(("Discharging".to_owned(), 5)));
    assert_eq!(t.word_at(0, 0), Some(("echo".to_owned(), 0)));
    assert_eq!(t.word_at(0, 4), None);
    assert_eq!(t.word_at(0, 22), None);
}

#[test]
fn selection_text_joins_wrapped_lines() {
    let mut t = term(5, 4, b"hello world\r\nnext");
    let start = t.viewport_point(0, 0);
    let end = t.viewport_point(3, 4);
    t.set_selection(Some(Selection { kind: crate::SelectionKind::Simple, anchor: start, head: end }));
    assert_eq!(t.selection_text().unwrap(), "hello world\nnext");
    let word = t.viewport_point(1, 2);
    t.set_selection(Some(Selection::new(crate::SelectionKind::Word, word)));
    assert_eq!(t.selection_text().unwrap(), "world");
}

#[test]
fn reflow_on_resize() {
    let mut t = term(10, 3, b"0123456789abc");
    t.resize(20, 3);
    assert_eq!(line(&t, 0), "0123456789abc");
    assert_eq!((t.cursor().row, t.cursor().col), (0, 13));
}

#[test]
fn kitty_image_is_placed_at_cursor() {
    let mut t = term(10, 5, b"\x1b[2;3H\x1b_Ga=T,f=24,s=1,v=1,i=5;AAAA\x1b\\");
    assert_eq!(t.take_responses().unwrap(), b"\x1b_Gi=5;OK\x1b\\");
    let p = &t.graphics().placements()[0];
    assert_eq!((p.line, p.col), (1, 2));
    assert_eq!(t.cursor().col, 3);
}

#[test]
fn the_overscan_row_is_copied_only_when_it_is_wanted() {
    let mut t = term(4, 2, b"a\r\nb\r\nc\r\nd");
    let mut snapshot = crate::Snapshot::default();
    t.snapshot(&mut snapshot);
    assert!(snapshot.overscan.is_none(), "not wanted, not copied");

    snapshot.want_overscan = true;
    t.snapshot(&mut snapshot);
    let overscan = snapshot.overscan.as_ref().expect("the newest scrollback line sits above the viewport");
    assert_eq!(overscan.cells[0].ch, 'b');

    t.scroll_display(1);
    t.snapshot(&mut snapshot);
    let overscan = snapshot.overscan.as_ref().expect("history holds a row above the viewport");
    assert_eq!(snapshot.rows[0].cells[0].ch, 'b', "the viewport moved one line up");
    assert_eq!(overscan.cells[0].ch, 'a', "the row above it");
    assert_eq!(snapshot.overscan_line(), snapshot.top_line - 1);
}

#[test]
fn snapshot_copies_only_damaged_rows() {
    let mut t = term(10, 3, b"a\r\nb");
    let mut snapshot = crate::Snapshot::default();
    t.snapshot(&mut snapshot);
    assert!(snapshot.damaged.iter().all(|&d| d));
    assert_eq!(snapshot.rows[1].cells[0].ch, 'b');
    Parser::new().advance(&mut t, b"c");
    t.snapshot(&mut snapshot);
    assert_eq!(snapshot.damaged, vec![false, true, false]);
    assert_eq!(snapshot.rows[1].cells[1].ch, 'c');
    assert_eq!(snapshot.cursor().col, 2);
}

/// Feeds every character through `print`, bypassing the batched fast paths.
struct CharByChar<'a>(&'a mut Terminal);

impl Perform for CharByChar<'_> {
    fn print(&mut self, c: char) {
        self.0.print(c);
    }
    fn print_ascii(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0.print(b as char);
        }
    }
    fn execute(&mut self, byte: u8) {
        self.0.execute(byte);
    }
    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: u8) {
        self.0.csi_dispatch(params, intermediates, ignore, action);
    }
    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        self.0.esc_dispatch(intermediates, ignore, byte);
    }
}

#[test]
fn fast_paths_match_character_by_character_printing() {
    const PIECES: &[&str] = &[
        "a",
        "bc",
        " ",
        "中",
        "文字",
        "é",
        "e\u{301}",
        "\u{200D}",
        "👨",
        "🇩",
        "🇪",
        "❤",
        "\u{FE0F}",
        "→",
        "✓",
        "\r\n",
        "\n",
        "\x1b[2D",
        "\x1b[H",
        "\x1b[1;31m",
        "\x1b[K",
        "\t",
        "\x1b[3@",
        "λ",
    ];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let rounds = if cfg!(miri) { 3 } else { 300 };
    for round in 0..rounds {
        let cols = 3 + round % 9;
        let mut fast = Terminal::new(cols, 4, 50);
        let mut slow = Terminal::new(cols, 4, 50);
        let (mut fast_parser, mut slow_parser) = (Parser::new(), Parser::new());
        let mut input = String::new();
        for _ in 0..60 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let piece = PIECES[(seed % PIECES.len() as u64) as usize];
            input.push_str(piece);
            fast_parser.advance(&mut fast, piece.as_bytes());
            slow_parser.advance(&mut CharByChar(&mut slow), piece.as_bytes());
            for row in 0..4 {
                assert_eq!(
                    fast.grid().row(row).cells,
                    slow.grid().row(row).cells,
                    "cols {cols}, row {row} after {input:?}"
                );
                for col in 0..cols {
                    assert_eq!(fast.grid().row(row).combining(col), slow.grid().row(row).combining(col), "{input:?}");
                }
            }
            assert_eq!(fast.cursor(), slow.cursor(), "cols {cols}, cursor after {input:?}");
        }
    }
}

/// Random mixes of the newer sequences, resizes and selections must never panic.
#[test]
fn random_sequences_and_resizes_do_not_panic() {
    const PIECES: &[&str] = &[
        "text ",
        "中文",
        "\u{5D0}\u{5D1}",
        "e\u{301}",
        "👨\u{200D}👩",
        "\r\n",
        "\x1b[H",
        "\x1b[5;30H",
        "\x1b[2J",
        "\x1b[K",
        "\x1b[3L",
        "\x1b[2M",
        "\x1b[4@",
        "\x1b[3P",
        "\x1b[2;4r",
        "\x1b[r",
        "\x1b#3",
        "\x1b#4",
        "\x1b#6",
        "\x1b#8",
        "\x1b]66;s=3;Big\x07",
        "\x1b]66;s=7:w=7;x\x07",
        "\x1b]66;n=1:d=2:w=1;half\x07",
        "\x1b]133;A\x07$ \x1b]133;B\x07",
        "\x1b]133;C\x07",
        "\x1b]133;D\x07",
        "\x1b]99;i=1:d=0;t\x1b\\",
        "\x1b]1337;File=inline=1:iVBORw0KGgo=\x07",
        "\x1b[?40h\x1b[?3h",
        "\x1b[?3l",
        "\x1b[?2027l",
        "\x1b[?1049h",
        "\x1b[?1049l",
        "\x1bc",
    ];
    let mut seed: u64 = 0x1234_5678_9abc_def1;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let rounds = if cfg!(miri) { 3 } else { 200 };
    for _ in 0..rounds {
        let mut t = Terminal::new(10 + (next() % 30) as usize, 3 + (next() % 8) as usize, 20);
        let mut parser = Parser::new();
        for _ in 0..80 {
            match next() % 12 {
                0 => t.resize(1 + (next() % 40) as usize, 1 + (next() % 12) as usize),
                1 => {
                    let (rows, cols) = (t.rows(), t.cols());
                    let start = t.viewport_point((next() % rows as u64) as usize, (next() % cols as u64) as usize);
                    let end = t.viewport_point(rows - 1, cols - 1);
                    t.set_selection(Some(Selection { kind: crate::SelectionKind::Simple, anchor: start, head: end }));
                    let _ = t.selection_text();
                }
                2 => {
                    t.scroll_to_prompt(next() % 2 == 0);
                    let _ = t.command_output(None);
                }
                _ => parser.advance(&mut t, PIECES[(next() % PIECES.len() as u64) as usize].as_bytes()),
            }
            let mut snapshot = crate::Snapshot::default();
            t.snapshot(&mut snapshot);
        }
    }
}

/// Mimics how fish 4 repaints its prompt after SIGWINCH: carriage return,
/// a cursor up when its last paint ended with a newline, then the prompt,
/// truncated with an ellipsis when it does not fit.
#[test]
fn shell_prompt_redraw_survives_repeated_resizes() {
    const PROMPT: &str = "skyline@fedora ~/P/tron-terminal (main)> ";
    let paint = |cols: usize, below: usize| -> (String, usize) {
        let mut out = String::from("\r");
        out.push_str(&"\x1b[A".repeat(below));
        out.push_str("\x1b]133;A;click_events=1\x07");
        let len = PROMPT.chars().count();
        if len < cols {
            out.push_str(PROMPT);
            out.push_str(&format!("\x1b]133;B\x07\x1b[J\r\x1b[{len}C"));
            (out, 0)
        } else {
            let tail: String = PROMPT.chars().skip(len - (cols - 1)).collect();
            out.push('…');
            out.push_str(&tail);
            out.push_str("\x1b]133;B\x07\r\n\x1b[J");
            (out, 1)
        }
    };
    let mut t = Terminal::new(80, 6, 100);
    let mut parser = Parser::new();
    let (first, mut below) = paint(80, 0);
    parser.advance(&mut t, format!("line one\r\n{first}").as_bytes());
    for cols in [50, 80, 35, 90, 40, 85, 30, 100, 38, 80] {
        t.resize(cols, 6);
        let (repaint, next_below) = paint(cols, below);
        parser.advance(&mut t, repaint.as_bytes());
        below = next_below;
        let lines: Vec<String> = (0..6).map(|row| line(&t, row)).collect();
        assert_eq!(lines[0], "line one", "cols {cols}: {lines:?}");
        let prompts = lines.iter().filter(|l| l.contains("(main)>")).count();
        assert_eq!(prompts, 1, "cols {cols}: {lines:?}");
        assert!(lines[1].ends_with("(main)>"), "cols {cols}: {lines:?}");
        assert!(lines[2..].iter().all(String::is_empty), "cols {cols}: {lines:?}");
    }
}

#[test]
fn images_follow_their_text_through_reflow() {
    let mut t = Terminal::new(10, 6, 100);
    t.set_cell_pixels(10, 20);
    // Two wrapped rows of text, then a one cell image on the next row.
    Parser::new().advance(&mut t, b"0123456789abc\r\n\x1b_Ga=T,f=24,s=1,v=1,q=2;AAAA\x1b\\\r\n");
    let image_row = |t: &Terminal| t.graphics().placements()[0].line - t.grid().screen_line(0);
    assert_eq!(image_row(&t), 2);
    t.resize(20, 6);
    assert_eq!(line(&t, 0), "0123456789abc");
    assert_eq!(image_row(&t), 1);
    t.resize(5, 6);
    assert_eq!(image_row(&t), 3);
}

#[test]
fn height_only_resize_keeps_the_prompt() {
    let mut t = term(20, 4, b"out\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
    t.resize(20, 8);
    assert_eq!(line(&t, 0), "out");
    assert_eq!(line(&t, 1), "$");
    assert_eq!((t.cursor().row, t.cursor().col), (1, 2));
    t.resize(20, 3);
    assert_eq!(line(&t, 1), "$");
}

#[test]
fn resize_during_command_output_still_reflows() {
    let mut t = term(10, 4, b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]133;C\x07\r\n0123456789abc");
    t.resize(20, 4);
    assert_eq!(line(&t, 0), "$");
    assert_eq!(line(&t, 1), "0123456789abc");
}

#[test]
fn command_marks_jump_between_prompts_and_select_output() {
    let mut t = Terminal::new(20, 4, 100);
    let mut parser = Parser::new();
    for command in ["one", "two", "three"] {
        let bytes = format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07out {command}\r\n\x1b]133;D\x07");
        parser.advance(&mut t, bytes.as_bytes());
    }
    parser.advance(&mut t, b"\x1b]133;A\x07$ ");
    assert_eq!(t.command_marks().count(), 4);
    let (start, end) = t.command_output(None).unwrap();
    // Prompts are on lines 0, 2, 4 and 6, output on 1, 3 and 5.
    assert_eq!((start.line, end.line), (5, 5));
    t.set_selection(Some(Selection { kind: crate::SelectionKind::Simple, anchor: start, head: end }));
    assert_eq!(t.selection_text().unwrap(), "out three");
    assert_eq!(t.grid().viewport_line(0), 3);
    assert!(t.scroll_to_prompt(true));
    assert_eq!(t.grid().viewport_line(0), 2);
    assert!(t.scroll_to_prompt(true));
    assert_eq!(t.grid().viewport_line(0), 0);
    assert!(!t.scroll_to_prompt(true));
    assert_eq!(t.command_output(Some(3)).map(|(s, _)| s.line), Some(3));
    assert!(t.scroll_to_prompt(false));
    assert_eq!(t.grid().viewport_line(0), 2);
}

#[test]
fn notifications_from_osc_9_777_and_99() {
    let mut t = term(
        10,
        2,
        b"\x1b]9;build done\x07\x1b]9;4;1;50\x07\x1b]777;notify;Title;Body\x07\
          \x1b]99;i=a:d=0;Hello\x1b\\\x1b]99;i=a:p=body:e=1:o=unfocused;V29ybGQ=\x1b\\\x1b]99;i=q:p=?;\x1b\\",
    );
    assert_eq!(
        t.take_events(),
        vec![
            TermEvent::Notification { title: "build done".into(), body: String::new(), when: None },
            // A progress report, not a notification.
            TermEvent::Progress(Progress::Normal(50)),
            TermEvent::Notification { title: "Title".into(), body: "Body".into(), when: None },
            TermEvent::Notification { title: "Hello".into(), body: "World".into(), when: Some(NotifyWhen::Unfocused) },
        ]
    );
    let reply = String::from_utf8(t.take_responses().unwrap()).unwrap();
    assert!(reply.starts_with("\x1b]99;i=q:p=?;p=title,body"), "{reply:?}");
}

#[test]
fn progress_reports_from_osc_9_4() {
    let mut t = term(
        10,
        2,
        b"\x1b]9;4;1;50\x07\x1b]9;4;3\x07\x1b]9;4;2\x07\x1b]9;4;4;250\x1b\\\x1b]9;4;7;1\x07\x1b]9;4;0\x07\x1b]9;4;0\x07",
    );
    assert_eq!(
        t.take_events(),
        vec![
            TermEvent::Progress(Progress::Normal(50)),
            TermEvent::Progress(Progress::Indeterminate),
            TermEvent::Progress(Progress::Error(None)),
            TermEvent::Progress(Progress::Paused(Some(100))),
            TermEvent::Progress(Progress::Hidden),
        ]
    );
}

#[test]
fn a_prompt_or_a_reset_hides_progress() {
    let mut t = term(10, 2, b"\x1b]9;4;3\x07\x1b]133;A\x07\x1b]133;A\x07\x1b]9;4;1;5\x07\x1bc");
    assert_eq!(
        t.take_events(),
        vec![
            TermEvent::Progress(Progress::Indeterminate),
            TermEvent::Progress(Progress::Hidden),
            TermEvent::Progress(Progress::Normal(5)),
            TermEvent::Progress(Progress::Hidden),
        ]
    );
}

#[test]
fn iterm2_inline_image_is_placed() {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 30, 40);
        encoder.set_color(png::ColorType::Rgb);
        encoder.write_header().unwrap().write_image_data(&[9; 30 * 40 * 3]).unwrap();
    }
    let data = base64::engine::general_purpose::STANDARD.encode(&png);
    let mut t = Terminal::new(20, 10, 100);
    t.set_cell_pixels(10, 20);
    let (head, tail) = data.split_at(data.len() / 2);
    let input = format!(
        "ab\x1b]1337;File=inline=1:{data}\x07\r\n\x1b]1337;MultipartFile=inline=1;width=1\x07\
         \x1b]1337;FilePart={head}\x07\x1b]1337;FilePart={tail}\x07\x1b]1337;FileEnd\x07"
    );
    Parser::new().advance(&mut t, input.as_bytes());
    let placements = t.graphics().placements();
    assert_eq!(placements.len(), 2);
    assert_eq!((placements[0].line, placements[0].col, placements[0].cols, placements[0].rows), (0, 2, 3, 2));
    assert_eq!(placements[0].pixel_size, Some([30, 40]));
    assert_eq!(placements[1].pixel_size, Some([10, 13]));
    assert_eq!((t.cursor().row, t.cursor().col), (2, 1));
}

#[test]
fn double_width_lines_halve_the_columns() {
    let mut t = term(20, 4, b"\x1b#6abcdefghijkl\x1b[1;20H");
    assert_eq!(t.grid().row(0).line_size, LineSize::DoubleWidth);
    assert_eq!(line(&t, 0), "abcdefghij");
    assert_eq!(line(&t, 1), "kl");
    assert_eq!(t.cursor().col, 9);
    Parser::new().advance(&mut t, b"\x1b[2;1H\x1b#3\x1b[H\x1b[2J");
    assert!((0..4).all(|row| t.grid().row(row).line_size == LineSize::Single));
}

#[test]
fn text_sizing_writes_scaled_blocks() {
    let mut t = term(20, 5, b"\x1b]66;s=2;AB\x07");
    let size = |t: &Terminal, row: usize, col: usize| t.extended(t.grid().row(row).cells[col].extended).size;
    assert_eq!(t.grid().row(0).cells[0].ch, 'A');
    assert_eq!(size(&t, 0, 0).map(|s| (s.scale, s.width, s.dx, s.dy)), Some((2, 1, 0, 0)));
    assert_eq!(size(&t, 1, 1).map(|s| (s.dx, s.dy)), Some((1, 1)));
    assert_eq!(t.grid().row(0).cells[2].ch, 'B');
    assert_eq!((t.cursor().row, t.cursor().col), (0, 4));
    // Writing over part of a block clears the whole block.
    Parser::new().advance(&mut t, b"\x1b[2;2Hx");
    assert_eq!(t.grid().row(0).cells[0].ch, '\0');
    assert!(size(&t, 1, 0).is_none());
    assert_eq!(t.grid().row(1).cells[1].ch, 'x');
    // A two row block on the last row scrolls the screen by one first.
    Parser::new().advance(&mut t, b"\x1b[5;1H\x1b]66;s=2:w=3;hello\x07");
    assert_eq!(t.grid().row(0).cells[1].ch, 'x');
    let mut text = String::new();
    t.grid().row(3).push_cell_text(0, &mut text);
    assert_eq!(text, "hello");
    assert_eq!(size(&t, 4, 5).map(|s| (s.dx, s.dy)), Some((5, 1)));
    assert_eq!((t.cursor().row, t.cursor().col), (3, 6));
}

#[test]
fn grapheme_cluster_mode_can_be_turned_off() {
    let t = term(10, 1, "\x1b[?2027l👨\u{200D}👩❤\u{FE0F}a".as_bytes());
    let row = t.grid().row(0);
    assert!(row.cells[0].flags.contains(Flags::WIDE));
    assert!(row.cells[2].flags.contains(Flags::WIDE));
    assert_eq!(row.cells[4].ch, '❤');
    assert_eq!(row.cells[5].ch, 'a');
}

#[test]
fn pointer_shape_requests_become_events() {
    let mut t = term(10, 2, b"\x1b]22;pointer\x07\x1b]22;\x1b\\\x1b]22;pointer\x07\x1b]22\x07");
    assert_eq!(
        t.take_events(),
        vec![
            TermEvent::PointerShape("pointer".into()),
            TermEvent::PointerShape(String::new()),
            TermEvent::PointerShape("pointer".into()),
            TermEvent::PointerShape(String::new()),
        ]
    );
}

#[test]
fn pointer_shape_clears_on_alt_screen_exit_and_reset() {
    let mut t = term(10, 2, b"\x1b[?1049h\x1b]22;pointer\x07\x1b[?1049l");
    assert_eq!(
        t.take_events(),
        vec![TermEvent::PointerShape("pointer".into()), TermEvent::PointerShape(String::new())]
    );

    // Leaving alt screen or resetting with no pointer shape set emits nothing.
    let mut t = term(10, 2, b"\x1b[?1049h\x1b[?1049l\x1bc");
    assert!(t.take_events().is_empty());

    let mut t = term(10, 2, b"\x1b]22;pointer\x07\x1bc");
    assert_eq!(
        t.take_events(),
        vec![TermEvent::PointerShape("pointer".into()), TermEvent::PointerShape(String::new())]
    );
}

#[test]
fn startup_screen_commands_become_events() {
    let mut t = term(10, 2, b"\x1b]7777;abc;shader=on,params=1:0.5:0:0\x07");
    assert_eq!(
        t.take_events(),
        vec![TermEvent::StartupScreen { token: "abc".into(), payload: "shader=on,params=1:0.5:0:0".into() }]
    );
}

#[test]
fn column_mode_switch_resizes_when_allowed() {
    let mut t = term(80, 5, b"\x1b[?3h");
    assert_eq!(t.cols(), 80);
    Parser::new().advance(&mut t, b"\x1b[?40h\x1b[?3h\x1b[?3$p");
    assert_eq!(t.cols(), 132);
    assert!(t.take_events().contains(&TermEvent::ColumnsChanged(132)));
    assert!(t.take_responses().unwrap().ends_with(b"\x1b[?3;1$y"));
}

#[test]
fn selection_follows_text_through_reflow() {
    let mut t = term(5, 4, b"hello world\r\nnext");
    let word = t.viewport_point(1, 2);
    t.set_selection(Some(Selection::new(crate::SelectionKind::Word, word)));
    assert_eq!(t.selection_text().unwrap(), "world");
    t.resize(20, 4);
    assert_eq!(t.selection_text().unwrap(), "world");
    t.resize(3, 4);
    assert_eq!(t.selection_text().unwrap(), "world");
}

#[test]
fn kitty_keyboard_flag_stack() {
    let mut t = term(10, 2, b"\x1b[>1u\x1b[>5u\x1b[?u\x1b[=1;3u\x1b[?u\x1b[<u\x1b[?u\x1b[<5u\x1b[?u");
    assert_eq!(t.take_responses().unwrap(), b"\x1b[?5u\x1b[?4u\x1b[?1u\x1b[?0u");
    let t = term(10, 2, b"\x1b[>3u\x1b[?1049h");
    assert_eq!(t.keyboard_flags(), 0);
}

#[test]
fn capability_and_state_queries() {
    let mut t = term(10, 4, b"\x1b[5 q\x1bP$q q\x1b\\\x1bP+q544e;6e6f7065\x1b\\\x1b[>q\x1b[18t\x1b[?996n");
    let replies = String::from_utf8(t.take_responses().unwrap()).unwrap();
    assert!(replies.starts_with("\x1bP1$r5 q\x1b\\"), "{replies:?}");
    assert!(replies.contains("\x1bP1+r544e=787465726D2D74726F6E\x1b\\"), "{replies:?}");
    assert!(replies.contains("\x1bP0+r6e6f7065\x1b\\"), "{replies:?}");
    assert!(replies.contains("\x1bP>|tron("), "{replies:?}");
    assert!(replies.contains("\x1b[8;4;10t"), "{replies:?}");
    assert!(replies.ends_with("\x1b[?997;1n"), "{replies:?}");
}

#[test]
fn osc8_hyperlinks_survive_sgr_reset() {
    let t = term(20, 2, b"\x1b]8;id=a;https://tron.dev\x1b\\li\x1b[0mnk\x1b]8;;\x1b\\ x");
    let row = t.grid().row(0);
    let link = t.extended(row.cells[0].extended).link;
    assert_ne!(link, 0);
    assert_eq!(t.extended(row.cells[3].extended).link, link);
    assert_eq!(t.extended(row.cells[5].extended).link, 0);
    assert_eq!(t.hyperlink(link).unwrap().uri, "https://tron.dev");
    let found = t.link_at(t.viewport_point(0, 2)).unwrap();
    assert_eq!((found.start.col, found.end.col, found.uri.as_str()), (0, 3, "https://tron.dev"));
    let plain = term(30, 2, b"go to https://a.b/c, now");
    let found = plain.link_at(plain.viewport_point(0, 10)).unwrap();
    assert_eq!(found.uri, "https://a.b/c");
    assert_eq!(found.id, None);
    assert_eq!(found.file, None);

    let file_term = term(40, 2, b"  --> src/main.rs:12:4\r\n");
    let found = file_term.link_at(file_term.viewport_point(0, 10)).unwrap();
    assert_eq!(found.uri, "src/main.rs:12:4");
    assert_eq!(found.id, None);
    assert_eq!(found.file, Some(crate::FileLink { path: "src/main.rs".into(), line: 12, col: Some(4) }));
}

#[test]
fn sixel_image_is_placed_and_cursor_moves_below() {
    let mut t = Terminal::new(20, 10, 100);
    t.set_cell_pixels(10, 20);
    // 12 pixels tall with trailing `-`: one cell row of 20 px, cursor moves below.
    Parser::new().advance(&mut t, b"ab\x1bPq#1;2;100;0;0#1!10~-!10~-\x1b\\x");
    let placement = &t.graphics().placements()[0];
    assert_eq!((placement.line, placement.col, placement.rows), (0, 2, 1));
    assert_eq!(t.graphics().images()[&placement.image_id].width, 10);
    assert_eq!((t.cursor().row, t.cursor().col), (1, 3));

    // Without trailing `-` (as tmux emits), a bottom-row Sixel does not scroll the screen.
    let mut bottom = Terminal::new(20, 4, 100);
    bottom.set_cell_pixels(10, 20);
    Parser::new().advance(&mut bottom, b"TOP\x1b[4;1H\x1bPq#1;2;100;0;0#1!10~-!10~\x1b\\");
    assert_eq!(line(&bottom, 0), "TOP");
    assert_eq!(bottom.cursor().row, 3);
}

#[test]
fn writing_or_erasing_over_a_sixel_image_removes_it() {
    const SIXEL: &[u8] = b"\x1bPq#1;2;100;0;0#1!10~-!10~\x1b\\";
    let mut t = Terminal::new(20, 10, 100);
    t.set_cell_pixels(10, 20);
    let mut parser = Parser::new();
    // One cell at row 0, column 2. Text beside it keeps it.
    parser.advance(&mut t, b"ab");
    parser.advance(&mut t, SIXEL);
    parser.advance(&mut t, b"\x1b[1;1Hab\x1b[1;4Hxy\x1b[2;1H\x1b[K");
    assert_eq!(t.graphics().placements().len(), 1);
    // A window redrawn over it, as tmux does, removes it and frees the image.
    parser.advance(&mut t, b"\x1b[1;3Hz");
    assert!(t.graphics().placements().is_empty());
    assert!(t.graphics().images().is_empty());

    for erase in [&b"\x1b[1;1H\x1b[K"[..], b"\x1b[1;3H\x1b[X", b"\x1b[1;1H\x1b[P", b"\x1b[1;1H\x1b[J"] {
        parser.advance(&mut t, b"\x1b[1;3H");
        parser.advance(&mut t, SIXEL);
        assert_eq!(t.graphics().placements().len(), 1);
        parser.advance(&mut t, erase);
        assert!(t.graphics().placements().is_empty(), "{erase:?}");
    }
}

#[test]
fn writing_over_a_kitty_image_keeps_it() {
    let t = term(10, 5, b"\x1b[2;3H\x1b_Ga=T,f=24,s=1,v=1,i=5;AAAA\x1b\\\x1b[2;3Hxyz\x1b[2K");
    assert_eq!(t.graphics().placements().len(), 1);
}

#[test]
fn column_mode_switch_clears_and_homes() {
    let t = term(10, 3, b"abc\r\ndef\x1b[2;3r\x1b[?3h");
    assert_eq!(line(&t, 0), "");
    assert_eq!(line(&t, 1), "");
    assert_eq!((t.cursor().row, t.cursor().col), (0, 0));
}

#[test]
fn fish_prompt_repaint_after_resizes_leaves_one_prompt() {
    // Bytes fish 4 writes for its prompt and after each SIGWINCH: no cursor up,
    // no new line, just a carriage return, the prompt and a clear below.
    const PROMPT: &[u8] = b"\x1b]133;A;click_events=1\x07\x1b[92mskyline\x1b[m@\x1b[mfedora\x1b[m \
        \x1b[32m~/P/t/t/release\x1b[m (main)\x1b[m> \x1b]133;B\x07";
    let mut t = Terminal::new(100, 8, 100);
    let mut parser = Parser::new();
    parser.advance(&mut t, b"\x1b]133;A;click_events=1\x07skyline@fedora ~/P/t/t/release (main)> ls\r\n");
    parser.advance(&mut t, b"build  deps  examples  incremental  tron  tron.d\r\n");
    parser.advance(&mut t, PROMPT);
    parser.advance(&mut t, b"\x1b[K\r\x1b[39C");
    for cols in [80, 60, 100, 45, 90] {
        t.resize(cols, 8);
        let mut repaint = b"\r\r".to_vec();
        repaint.extend_from_slice(PROMPT);
        repaint.extend_from_slice(b"\x1b[J\r\x1b[39C");
        parser.advance(&mut t, &repaint);
        let lines: Vec<String> = (0..8).map(|row| line(&t, row)).collect();
        assert!(lines.concat().contains("tron  tron.d"), "the output survives, cols {cols}: {lines:?}");
        let prompts: Vec<usize> = (0..8).filter(|&row| lines[row].ends_with("(main)>")).collect();
        assert_eq!(prompts.len(), 1, "one prompt, cols {cols}: {lines:?}");
        assert_eq!((t.cursor().row, t.cursor().col), (prompts[0], 39), "cols {cols}: {lines:?}");
    }
}

#[test]
fn resize_keeps_cursor_line() {
    let mut t = term(10, 4, b"a\r\nb\r\nc\r\nd");
    t.resize(10, 2);
    assert_eq!(line(&t, 1), "d");
    assert_eq!(t.cursor().row, 1);
    t.resize(10, 4);
    assert_eq!(line(&t, 0), "a");
    assert_eq!(t.cursor().row, 3);
}

/// Rows of an incremental snapshot, which moves scrolled rows instead of
/// copying them, must match a snapshot copied from scratch.
fn assert_snapshot_current(t: &mut Terminal, kept: &mut crate::Snapshot, step: &str) {
    t.snapshot(kept);
    let mut fresh = crate::Snapshot::default();
    // A fresh snapshot copies every row whatever the damage says.
    t.snapshot(&mut fresh);
    assert_eq!(kept.rows(), fresh.rows(), "{step}");
    for (y, (a, b)) in kept.rows.iter().zip(&fresh.rows).enumerate() {
        let same = a.cells == b.cells
            && a.wrapped == b.wrapped
            && a.line_size == b.line_size
            && (0..a.cells.len()).all(|col| a.combining(col) == b.combining(col));
        assert!(same, "row {y} differs after {step}");
    }
}

#[test]
fn scrolled_rows_move_in_the_snapshot_instead_of_being_copied() {
    let mut t = term(20, 5, b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
    let mut snapshot = crate::Snapshot::default();
    t.snapshot(&mut snapshot);
    Parser::new().advance(&mut t, b"\r\nsix\r\nseven");
    t.snapshot(&mut snapshot);
    assert_eq!(snapshot.shift, 2);
    assert_eq!(snapshot.damaged, [false, false, false, true, true]);
    let text: Vec<String> =
        snapshot.rows.iter().map(|r| r.cells.iter().map(|c| c.ch).filter(|&c| c != '\0').collect()).collect();
    assert_eq!(text, ["three", "four", "five", "six", "seven"]);
}

#[test]
fn incremental_snapshots_match_fresh_ones() {
    let mut t = term(20, 5, b"");
    let mut parser = Parser::new();
    let mut kept = crate::Snapshot::default();
    let steps: &[(&str, &[u8])] = &[
        ("first lines", b"a\r\nb\r\nc"),
        ("scroll by some", b"\x1b[5;1Hd\r\ne\r\nf"),
        ("edit then scroll", b"\x1b[2;3Hxx\x1b[5;1H\r\ng"),
        ("scroll by more than the screen", b"\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7"),
        ("scroll region", b"\x1b[2;4r\x1b[4;1H\nh\ni\x1b[r\x1b[5;1H"),
        ("scroll up and down", b"\x1b[2S\x1b[H\x1bMtop\x1b[5;1H\r\nj"),
        ("wide and combining", "\r\n中文e\u{301}\r\nk".as_bytes()),
        ("double width", b"\x1b#6wide\r\nl"),
        ("alternate screen", b"\x1b[?1049halt\r\n\r\n\r\n\r\n\r\nm\x1b[?1049l\r\nn"),
        ("clear", b"\x1b[2J\x1b[Ho\r\np"),
        ("clear history", b"\x1b[3J\r\nq\r\nr"),
    ];
    for (step, input) in steps {
        parser.advance(&mut t, input);
        assert_snapshot_current(&mut t, &mut kept, step);
    }
    // Output while scrolled into history, then back at the bottom.
    t.grid_mut().scroll_display(2);
    assert_snapshot_current(&mut t, &mut kept, "scrolled into history");
    parser.advance(&mut t, b"\r\ns\r\nt");
    assert_snapshot_current(&mut t, &mut kept, "output while scrolled");
    t.grid_mut().reset_display_offset();
    parser.advance(&mut t, b"\r\nu");
    assert_snapshot_current(&mut t, &mut kept, "back at the bottom");
    t.resize(15, 4);
    parser.advance(&mut t, b"\r\nv\r\nw");
    assert_snapshot_current(&mut t, &mut kept, "resized");
}

#[test]
fn osc_133_records_exit_codes_in_snapshot() {
    let mut t = term(
        20,
        4,
        b"\x1b]133;A\x07$ ok\r\n\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07$ fail\r\n\x1b]133;C\x07\x1b]133;D;2\x07",
    );
    let mut snap = crate::Snapshot::default();
    t.snapshot(&mut snap);
    assert_eq!(snap.exit_marks.len(), 2);
    assert!(snap.exit_marks.iter().any(|&(_, code)| code == 0));
    assert!(snap.exit_marks.iter().any(|&(_, code)| code == 2));
}

#[test]
fn snapshot_command_marks_include_running_and_scrolled_blocks() {
    let mut t = term(20, 3, b"\x1b]133;A\x07$ ls\r\n\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\n");
    let mut snap = crate::Snapshot::default();
    t.snapshot(&mut snap);
    assert!(snap.exit_marks.is_empty());
    assert_eq!(snap.command_marks.len(), 1);
    assert!(snap.command_marks[0].prompt < snap.top_line);
}

#[test]
fn snapshot_tracks_prompt_drawing_between_osc_133_a_and_b() {
    let mut t = term(20, 3, b"\x1b]133;A\x07$ ");
    let mut snap = crate::Snapshot::default();
    t.snapshot(&mut snap);
    assert_eq!(snap.prompt_line, Some(0));
    assert!(snap.prompt_drawing);

    Parser::new().advance(&mut t, b"\x1b]133;B\x07");
    t.snapshot(&mut snap);
    assert_eq!(snap.prompt_line, Some(0));
    assert!(!snap.prompt_drawing);

    Parser::new().advance(&mut t, b"\x1b]133;C\x07");
    t.snapshot(&mut snap);
    assert_eq!(snap.prompt_line, None);
    assert!(!snap.prompt_drawing);
}

#[test]
fn visible_links_finds_osc8_urls_and_files_in_order() {
    let t = term(
        80,
        6,
        b"\x1b]8;;https://osc8.example\x07Docs\x1b]8;;\x07 and https://plain.example/path\r\nsrc/main.rs:12:4\r\n",
    );
    let links = t.visible_links();
    assert_eq!(links.len(), 3, "{links:?}");
    assert_eq!(links[0].uri, "https://osc8.example");
    assert!(links[0].id.is_some());
    assert_eq!(links[1].uri, "https://plain.example/path");
    assert_eq!(links[2].uri, "src/main.rs:12:4");
    assert_eq!(links[2].file, Some(crate::FileLink { path: "src/main.rs".into(), line: 12, col: Some(4) }));
}

#[test]
fn osc52_accepts_whitespace_and_unpadded_base64() {
    let mut t = term(10, 1, b"\x1b]52;c;aGVs\r\nbG8\x07");
    assert_eq!(t.take_events(), vec![TermEvent::ClipboardStore { primary: false, text: "hello".into() }]);
}

#[test]
fn osc7_tracks_host_and_clears() {
    let mut t = term(10, 1, b"\x1b]7;file://prod.example/var/log\x07");
    assert_eq!(t.cwd_host(), Some("prod.example"));
    assert_eq!(t.cwd(), Some("/var/log"));
    Parser::new().advance(&mut t, b"\x1b]7;file:///tmp\x07");
    assert_eq!(t.cwd_host(), None);
    assert_eq!(t.cwd(), Some("/tmp"));
    Parser::new().advance(&mut t, b"\x1b]7;/opt\x07");
    assert_eq!(t.cwd_host(), None);
    assert_eq!(t.cwd(), Some("/opt"));
    Parser::new().advance(&mut t, b"\x1b]7;\x07");
    assert_eq!(t.cwd_host(), None);
    assert_eq!(t.cwd(), None);
}

#[test]
fn modify_other_keys_and_soft_reset() {
    let mut t = term(10, 4, b"keep\x1b[1;31m\x1b[?1h\x1b=\x1b[2;3r\x1b[>4;2m\x1b[?4m");
    assert_eq!(t.modify_other_keys(), 2);
    assert_eq!(t.take_responses().unwrap(), b"\x1b[>4;2m");
    Parser::new().advance(&mut t, b"\x1b[>4m");
    assert_eq!(t.modify_other_keys(), 0);
    Parser::new().advance(&mut t, b"\x1b[>4;1m\x1b[!p\x1b[?4m");
    assert_eq!(t.modify_other_keys(), 0);
    assert!(!t.modes().contains(Modes::APP_CURSOR | Modes::APP_KEYPAD | Modes::ORIGIN | Modes::INSERT));
    assert!(t.modes().contains(Modes::AUTOWRAP | Modes::CURSOR_VISIBLE));
    assert_eq!(line(&t, 0), "keep");
    assert_eq!(t.take_responses().unwrap(), b"\x1b[>4;0m");
}

#[test]
fn xtgettcap_reports_multiplexer_capabilities() {
    let to_hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let caps = [
        "Ms", "Cs", "Cr", "smxx", "rmxx", "Smol", "Hls", "Spb", "Sxl", "Setulc1", "ol", "Eneks", "Dseks", "XF", "kbs",
        "Cmg", "Dsmg", "Enmg", "Rect",
    ];
    let query = format!("\x1bP+q{}\x1b\\", caps.iter().map(|c| to_hex(c)).collect::<Vec<_>>().join(";"));
    let mut t = term(10, 2, query.as_bytes());
    let replies = String::from_utf8(t.take_responses().unwrap()).unwrap();
    for cap in caps {
        let hex = to_hex(cap).to_ascii_uppercase();
        let marker = format!("\x1bP1+r{hex}");
        assert!(
            replies.contains(&marker) || replies.contains(&format!("\x1bP1+r{}", to_hex(cap))),
            "missing {cap} in {replies:?}"
        );
    }
}

#[test]
fn decslrm_scrolls_and_wraps_within_horizontal_margins() {
    let mut t = term(8, 4, b"1111AAAA\r\n2222BBBB\r\n3333CCCC\r\n4444DDDD\x1b[?69h\x1b[1;4s\x1b[1;1H\x1b[S");
    assert_eq!(line(&t, 0), "2222AAAA");
    assert_eq!(line(&t, 1), "3333BBBB");
    assert_eq!(line(&t, 2), "4444CCCC");
    assert_eq!(line(&t, 3), "    DDDD");
    // ESC 7 / ESC 8 save and restore cursor while DECLRMM is active.
    Parser::new().advance(&mut t, b"\x1b[2;3H\x1b7\x1b[1;1H\x1b8");
    assert_eq!((t.cursor().row, t.cursor().col), (1, 2));
    // DECRQSS s reports active left/right margins.
    Parser::new().advance(&mut t, b"\x1bP$qs\x1b\\");
    assert_eq!(t.take_responses().unwrap(), b"\x1bP1$r1;4s\x1b\\");
    // Writing wraps from right margin back to left margin without touching right pane.
    Parser::new().advance(&mut t, b"\x1b[1;3HxyZ");
    assert_eq!(line(&t, 0), "22xyAAAA");
    assert_eq!(line(&t, 1), "Z333BBBB");
    // CSI s with no params resets horizontal margins to full width (tmux Clmg=\E[s).
    Parser::new().advance(&mut t, b"\x1b[s\x1bP$qs\x1b\\");
    assert_eq!(t.take_responses().unwrap(), b"\x1bP1$r1;8s\x1b\\");
    // DECRST 69 resets horizontal margins.
    Parser::new().advance(&mut t, b"\x1b[?69l\x1b[?69$p");
    assert_eq!(t.take_responses().unwrap(), b"\x1b[?69;2$y");
}

#[test]
fn decfra_fills_rectangle_with_current_pen() {
    let t = term(6, 4, b"\x1b[38;5;196m\x1b[35;2;2;3;5$x");
    assert_eq!(line(&t, 0), "");
    assert_eq!(line(&t, 1), " ####");
    assert_eq!(line(&t, 2), " ####");
    assert_eq!(line(&t, 3), "");
    assert_eq!(t.grid().row(1).cells[1].fg.kind(), ColorKind::Indexed(196));
}

#[test]
fn osc133_click_events_compute_cursor_delta() {
    let mut t = term(30, 3, b"\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07echo hi");
    assert_eq!(t.prompt_click_delta(0, 0), None); // inside prompt
    assert_eq!(t.prompt_click_delta(0, 4), Some(-5)); // cursor at 9 -> 4
    assert_eq!(t.prompt_click_delta(0, 25), None); // past command end, clamped to cursor
    Parser::new().advance(&mut t, b"\x1b]133;C\x07");
    assert_eq!(t.prompt_click_delta(0, 4), None);
}

#[test]
fn decscusr_zero_preserves_default_cursor_blink() {
    let t = term(10, 2, b"\x1b[1 q\x1b[0 q");
    assert!(!t.cursor().blinking);
    let mut t2 = Terminal::new(10, 2, 100);
    t2.set_default_cursor_blink(true);
    Parser::new().advance(&mut t2, b"\x1b[2 q\x1b[0 q");
    assert!(t2.cursor().blinking);
}

#[test]
fn osc7501_program_status_query_and_events() {
    let mut t = term(20, 2, b"\x1b]7501;?\x1b\\");
    assert_eq!(t.take_responses().unwrap(), b"\x1b]7501;?\x1b\\");
    Parser::new().advance(&mut t, b"\x1b]7501;state=blocked:kind=permission:app=claude:msg=aGVsbG8=\x1b\\");
    assert_eq!(
        t.take_events(),
        vec![TermEvent::ProgramStatus(ProgramStatus {
            state: ProgramState::Blocked,
            kind: Some("permission".into()),
            app: Some("claude".into()),
            msg: Some("hello".into()),
        })]
    );
}

#[test]
fn osc8_anonymous_links_distinct_and_duplicate_id_rejected() {
    let t = term(
        20,
        2,
        b"\x1b]8;;https://a\x1b\\X\x1b]8;;\x1b\\\x1b]8;;https://a\x1b\\Y\x1b]8;;\x1b\\\x1b]8;id=1:id=2;https://a\x1b\\Z\x1b]8;;\x1b\\",
    );
    let row = t.grid().row(0);
    let lx = t.extended(row.cells[0].extended).link;
    let ly = t.extended(row.cells[1].extended).link;
    let lz = t.extended(row.cells[2].extended).link;
    assert_ne!(lx, 0);
    assert_ne!(ly, 0);
    assert_ne!(lx, ly);
    assert_eq!(lz, 0);
}

#[test]
fn osc9_9_sets_cwd_not_notification_and_osc7_keeps_semicolons() {
    let mut t = term(20, 2, b"\x1b]9;9;/tmp/a;b\x07");
    assert_eq!(t.cwd(), Some("/tmp/a;b"));
    assert!(t.take_events().is_empty());
    Parser::new().advance(&mut t, b"\x1b]7;file://host/dir/x;y\x07");
    assert_eq!(t.cwd_host(), Some("host"));
    assert_eq!(t.cwd(), Some("/dir/x;y"));
}

#[test]
fn osc4_handles_more_than_16_params() {
    let mut seq = String::from("\x1b]4");
    for i in 0..20 {
        seq.push_str(&format!(";{i};rgb:{i:02x}/00/00"));
    }
    seq.push('\x07');
    let t = term(10, 2, seq.as_bytes());
    assert_eq!(t.palette().colors[19], [19, 0, 0]);
}

#[test]
fn osc22_pointer_stack_and_query() {
    let mut t = term(10, 2, b"\x1b]22;?pointer,bogus\x07\x1b]22;>pointer\x07\x1b]22;<\x07");
    assert_eq!(t.take_responses().unwrap(), b"\x1b]22;1,0\x07");
    assert_eq!(
        t.take_events(),
        vec![TermEvent::PointerShape("pointer".into()), TermEvent::PointerShape(String::new())]
    );
}

#[test]
fn osc11_and_111_emit_theme_update_under_mode_2031() {
    let mut t = term(10, 2, b"\x1b[?2031h\x1b]11;#ffffff\x07\x1b]111\x07");
    assert_eq!(t.take_responses().unwrap(), b"\x1b[?997;2n\x1b[?997;1n");
}

#[test]
fn ansi_decrqm_and_modoff_and_da2_da3() {
    let mut t = term(10, 2, b"\x1b[4h\x1b[4$p\x1b[>4;2m\x1b[>4n\x1b[?4m\x1b[>c\x1b[=c");
    assert_eq!(t.take_responses().unwrap(), b"\x1b[4;1$y\x1b[>4;0m\x1b[>41;10;0c\x1bP!|00000000\x1b\\");
}

#[test]
fn vt420_rect_copy_erase_attrs_and_checksum() {
    let mut t = term(8, 3, b"ABCD1234\r\nEFGH5678\x1b[1;1;2;4;1;1;5;1$v");
    assert_eq!(line(&t, 0), "ABCDABCD");
    assert_eq!(line(&t, 1), "EFGHEFGH");
    Parser::new().advance(&mut t, b"\x1b[1;5;1;8$z\x1b[2*x\x1b[1;1;1;4;1$r\x1b[7;1;1;1;1;4*y");
    assert_eq!(line(&t, 0), "ABCD");
    assert!(t.grid().row(0).cells[0].flags.contains(Flags::BOLD));
    let expected_sum: u16 = b"ABCD".iter().map(|&b| u16::from(b)).sum();
    assert_eq!(t.take_responses().unwrap(), format!("\x1bP7!~{expected_sum:04X}\x1b\\").as_bytes());
}

#[test]
fn unicode_skin_tone_and_vs16_and_margin_wrap() {
    // Skin-tone modifier joins emoji modifier base into a single 2-cell cluster.
    let s = "a\u{1F44D}\u{1F3FD}b";
    let t = term(10, 2, s.as_bytes());
    assert_eq!(t.grid().row(0).cells[3].ch, 'b');
    // Plain ASCII + VS16 does not falsely widen.
    let t_ascii = term(10, 2, "a\u{FE0F}b".as_bytes());
    assert_eq!(t_ascii.grid().row(0).cells[1].ch, 'b');
    // Widening at the right margin wraps the 2-wide cluster onto the next line.
    let t_wrap = term(3, 2, "ab\u{2764}\u{FE0F}c".as_bytes());
    assert_eq!(line(&t_wrap, 0), "ab");
    assert!(t_wrap.grid().row(1).cells[0].flags.contains(Flags::WIDE));
    assert_eq!(t_wrap.grid().row(1).cells[2].ch, 'c');
}

#[test]
fn sixel_partial_overwrite_keeps_untouched_pixels_and_kitty_scrolls_in_region() {
    let mut t = Terminal::new(20, 6, 100);
    t.set_cell_pixels(10, 20);
    // 20x20 Sixel = 2x1 cells at (0, 0). Overwriting col 0 leaves col 1 intact.
    Parser::new().advance(&mut t, b"\x1bPq#1;2;100;0;0#1!20~-!20~-!20~-!20~\x1b\\");
    assert_eq!(t.graphics().placements().len(), 1);
    Parser::new().advance(&mut t, b"\x1b[1;1H\x1b[1X");
    assert_eq!(t.graphics().placements().len(), 1);
    let img = &t.graphics().images()[&t.graphics().placements()[0].image_id];
    assert_eq!(img.rgba[3], 0);
    assert_eq!(img.rgba[15 * 4 + 3], 255);

    // Kitty image inside a DECSTBM region moves up with scroll_up (`Iscrl`).
    let mut k = Terminal::new(20, 6, 100);
    k.set_cell_pixels(10, 20);
    Parser::new().advance(&mut k, b"\x1b[2;5r\x1b[3;1H\x1b_Gi=7,a=T,f=24,s=1,v=1,c=2,r=2;AAAA\x1b\\\x1b[S");
    let p = k.graphics().placements().iter().find(|p| p.image_id == 7).unwrap();
    assert_eq!(p.line, 1);
    assert_eq!(p.rows, 2);
}

#[test]
fn dcs_1000p_emits_tmux_control_events() {
    let mut t = term(10, 2, b"\x1bP1000p%begin 1 2 0\n%output %0 hello\n%end 1 2 0\n\x1b\\");
    assert_eq!(
        t.take_events(),
        vec![
            TermEvent::TmuxControlEnter,
            TermEvent::TmuxControlLine(b"%begin 1 2 0".to_vec()),
            TermEvent::TmuxControlLine(b"%output %0 hello".to_vec()),
            TermEvent::TmuxControlLine(b"%end 1 2 0".to_vec()),
            TermEvent::TmuxControlExit,
        ]
    );
}

#[test]
fn snapshot_tracks_signed_region_scroll_up_and_down() {
    let mut t = Terminal::new(10, 6, 100);
    let mut p = Parser::new();
    p.advance(&mut t, b"row0\r\nrow1\r\nrow2\r\nrow3\r\nrow4\r\nstatus");
    let mut snap = crate::Snapshot::default();
    t.snapshot(&mut snap);

    let snap_row = |s: &crate::Snapshot, y: usize| -> String {
        s.rows[y].cells.iter().map(|c| if c.ch == '\0' { ' ' } else { c.ch }).collect::<String>().trim_end().to_owned()
    };

    // tmux copy-mode scroll UP emits DECSTBM + IL (`\x1b[1L`), shifting rows down (-2).
    p.advance(&mut t, b"\x1b[1;5r\x1b[1;1H\x1b[2Ltop0\r\ntop1");
    t.snapshot(&mut snap);
    assert_eq!(snap.region_shift, Some((0, 4, -2)));
    assert_eq!(snap.damaged, vec![true, true, false, false, false, false]);
    assert_eq!(snap_row(&snap, 0), "top0");
    assert_eq!(snap_row(&snap, 1), "top1");
    assert_eq!(snap_row(&snap, 2), "row0");
    assert_eq!(snap_row(&snap, 3), "row1");
    assert_eq!(snap_row(&snap, 4), "row2");
    assert_eq!(snap_row(&snap, 5), "status");

    // tmux copy-mode scroll DOWN emits DL (`\x1b[1M`), shifting rows up (+1).
    p.advance(&mut t, b"\x1b[1;1H\x1b[1M\x1b[5;1Hbot");
    t.snapshot(&mut snap);
    assert_eq!(snap.region_shift, Some((0, 4, 1)));
    assert_eq!(snap.damaged, vec![false, false, false, false, true, false]);
    assert_eq!(snap_row(&snap, 0), "top1");
    assert_eq!(snap_row(&snap, 1), "row0");
    assert_eq!(snap_row(&snap, 4), "bot");
    assert_eq!(snap_row(&snap, 5), "status");

    // Mixed scroll up then down within a single frame keeps net region_shift accurate.
    p.advance(&mut t, b"\x1b[1;1H\x1b[2M\x1b[1Lnew0");
    t.snapshot(&mut snap);
    assert_eq!(snap.region_shift, Some((0, 4, 1)));
    assert_eq!(snap_row(&snap, 0), "new0");
    assert_eq!(snap_row(&snap, 1), "row1");
    assert_eq!(snap_row(&snap, 2), "row2");
    assert_eq!(snap_row(&snap, 5), "status");
}

#[test]
fn rep_repeats_plain_ascii_and_combining_grapheme_without_drift() {
    let t = term(12, 2, "x\x1b[2be\u{0301}\x1b[2b".as_bytes());
    assert_eq!(line(&t, 0), "xxxe\u{0301}e\u{0301}e\u{0301}");
}

#[test]
fn bmp_width_table_matches_char_width_for_all_65536_codepoints() {
    for cp in 0u32..0x1_0000 {
        let expected_1 = match char::from_u32(cp) {
            Some(c) if !is_hangul_jamo_extend(c) && !is_indic_virama(c) => match (char_width(c, 1), char_width(c, 2)) {
                (Some(1), Some(1)) | (Some(1), Some(2)) => 1,
                (Some(2), Some(2)) => 2,
                _ => 0,
            },
            _ => 0,
        };
        let expected_2 = match char::from_u32(cp) {
            Some(c) if !is_hangul_jamo_extend(c) && !is_indic_virama(c) => match (char_width(c, 1), char_width(c, 2)) {
                (Some(1), Some(1)) => 1,
                (Some(2), Some(2)) | (Some(1), Some(2)) => 2,
                _ => 0,
            },
            _ => 0,
        };
        assert_eq!(bmp_fast_width(cp, 1), expected_1, "BMP U+{cp:04X} amb=1 mismatch");
        assert_eq!(bmp_fast_width(cp, 2), expected_2, "BMP U+{cp:04X} amb=2 mismatch");
    }
}

#[test]
fn sgr_raw_fast_path_matches_general_sgr_across_sequences() {
    let seqs: &[&[u8]] = &[
        b"\x1b[m",
        b"\x1b[0m",
        b"\x1b[1;38;2;12;34;200m",
        b"\x1b[48;2;20;99;60m",
        b"\x1b[4:3m",
        b"\x1b[4:0m",
        b"\x1b[4:5;58;2;255;0;128m",
        b"\x1b[59;24m",
        b"\x1b[38;5;196;48;5;234;1;3;9;53m",
        b"\x1b[38;2;300;400;500m",
        b"\x1b[99;1;2m",
        b"\x1b[1;m",
        b"\x1b[38:2::10:20:30m",
        b"\x1b[0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;1m",
    ];
    let mut fast = Terminal::new(40, 4, 10);
    let mut slow = Terminal::new(40, 4, 10);
    let mut pf = Parser::new();
    let mut ps = Parser::new();
    for seq in seqs {
        pf.advance(&mut fast, seq);
        pf.advance(&mut fast, b"A");
        // Byte-by-byte forces the general state machine + `sgr()`, bypassing `csi_sgr_raw`.
        for &b in *seq {
            ps.advance(&mut slow, &[b]);
        }
        ps.advance(&mut slow, b"A");
        assert_eq!(fast.grid().row(0).cells, slow.grid().row(0).cells, "seq: {:?}", String::from_utf8_lossy(seq));
        assert_eq!(fast.cursor().row, slow.cursor().row);
        assert_eq!(fast.cursor().col, slow.cursor().col);
        assert_eq!(fast.stats().csi, slow.stats().csi);
        assert_eq!(fast.stats().unhandled, slow.stats().unhandled);
    }
}

#[test]
fn fill_ascii_simd_matches_scalar_all_lengths() {
    let pen = Cell {
        ch: '\0',
        fg: Color::rgb(0x12, 0x34, 0x56),
        bg: Color::indexed(42),
        flags: Flags::BOLD | Flags::ITALIC,
        extended: 7,
    };
    for len in 0..80 {
        let bytes: Vec<u8> = (0..len).map(|i| 0x20 + (i % 95) as u8).collect();
        let mut got = vec![Cell::BLANK; len];
        fill_ascii(&mut got, &bytes, pen);
        let expected: Vec<Cell> = bytes.iter().map(|&b| Cell { ch: char::from(b), ..pen }).collect();
        assert_eq!(got, expected, "mismatch at len={len}");
    }
}
