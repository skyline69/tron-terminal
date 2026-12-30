/*
 * Standalone C99 smoke test verifying `include/libtron.h` against `liblibtron_c`.
 */
#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "libtron.h"

int main(void) {
    assert(tron_abi_version() == TRON_ABI_VERSION);

    TronTerminal *term = tron_terminal_new(80, 24, 100);
    assert(term != NULL);
    assert(tron_terminal_set_cell_pixels(term, 8, 16) == TRON_OK);
    assert(tron_terminal_set_scene3d_limits(term, 16 * 1024 * 1024, false, true) == TRON_OK);

    const char *seq = "\x1b]2;Tron C-ABI\x07\x1b[1;38;2;40;220;255mHello C99!\x1b[0m\x1b_T3a=q,i=1\x1b\\";
    assert(tron_terminal_advance(term, (const uint8_t *)seq, strlen(seq)) == TRON_OK);

    TronBytes title = {0};
    assert(tron_terminal_title(term, &title) == TRON_OK);
    assert(title.len == strlen("Tron C-ABI"));
    assert(memcmp(title.ptr, "Tron C-ABI", title.len) == 0);
    tron_bytes_free(title);

    TronBytes resp = {0};
    assert(tron_terminal_take_responses(term, &resp) == TRON_OK);
    assert(resp.len > 0);
    assert(strstr((const char *)resp.ptr, "ext=1") != NULL);
    tron_bytes_free(resp);

    TronSnapshot *snap = tron_snapshot_new();
    assert(snap != NULL);
    assert(tron_terminal_snapshot(term, snap) == TRON_OK);
    assert(tron_snapshot_cols(snap) == 80);
    assert(tron_snapshot_rows(snap) == 24);
    assert(tron_snapshot_row_damaged(snap, 0));

    TronCell cell = {0};
    assert(tron_snapshot_cell(snap, 0, 0, &cell) == TRON_OK);
    assert(cell.codepoint == (uint32_t)'H');
    assert(cell.fg.kind == TRON_COLOR_RGB);
    assert(cell.fg.r == 40 && cell.fg.g == 220 && cell.fg.b == 255);
    assert((cell.flags & 1u) != 0); /* BOLD */

    TronBytes row0 = {0};
    assert(tron_snapshot_row_text(snap, 0, &row0) == TRON_OK);
    assert(row0.len == strlen("Hello C99!"));
    assert(memcmp(row0.ptr, "Hello C99!", row0.len) == 0);
    tron_bytes_free(row0);

    TronCursor cursor = {0};
    assert(tron_snapshot_cursor(snap, &cursor) == TRON_OK);
    assert(cursor.row == 0 && cursor.col == 10 && cursor.visible);

    TronBytes mouse_seq = {0};
    assert(tron_encode_mouse(0, true, false, 4, 9, 0, true, &mouse_seq) == TRON_OK);
    assert(mouse_seq.len == strlen("\x1b[<0;10;5M"));
    assert(memcmp(mouse_seq.ptr, "\x1b[<0;10;5M", mouse_seq.len) == 0);
    tron_bytes_free(mouse_seq);

    TronBytes key_seq = {0};
    const uint8_t ch = 'c';
    assert(tron_encode_key(TRON_KEY_NONE, &ch, 1, TRON_MOD_CTRL, true, false, 0, 0, &key_seq) == TRON_OK);
    assert(key_seq.len == 1 && key_seq.ptr[0] == 3);
    tron_bytes_free(key_seq);

    tron_snapshot_free(snap);
    tron_terminal_free(term);
    puts("libtron-c C99 smoke test passed!");
    return 0;
}
