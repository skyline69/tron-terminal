/*
 * libtron.h — C99 ABI for the libtron headless terminal emulation engine.
 *
 * Thread safety:
 * - Distinct `TronTerminal` and `TronSnapshot` handles may be used concurrently
 *   from different threads.
 * - A single handle must not be mutated concurrently without external locking.
 *
 * Memory ownership:
 * - Handles returned by `tron_*_new()` must be freed with their matching
 *   `tron_*_free()` function.
 * - Byte buffers populated in `TronBytes` must be released with `tron_bytes_free()`.
 * - Passing NULL to `tron_*_free()` is a safe no-op.
 */

#ifndef LIBTRON_H
#define LIBTRON_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define TRON_ABI_VERSION 1u

typedef enum TronStatus {
    TRON_OK = 0,
    TRON_ERR_NULL = 1,
    TRON_ERR_INVALID_ARG = 2,
    TRON_ERR_OUT_OF_RANGE = 3,
    TRON_ERR_PANIC = 4
} TronStatus;

typedef enum TronColorKind {
    TRON_COLOR_DEFAULT = 0,
    TRON_COLOR_INDEXED = 1,
    TRON_COLOR_RGB = 2
} TronColorKind;

typedef enum TronCursorShape {
    TRON_CURSOR_BLOCK = 0,
    TRON_CURSOR_BEAM = 1,
    TRON_CURSOR_UNDERLINE = 2
} TronCursorShape;

typedef enum TronNamedKey {
    TRON_KEY_NONE = 0,
    TRON_KEY_ESCAPE = 1,
    TRON_KEY_ENTER = 2,
    TRON_KEY_TAB = 3,
    TRON_KEY_BACKSPACE = 4,
    TRON_KEY_INSERT = 5,
    TRON_KEY_DELETE = 6,
    TRON_KEY_ARROW_LEFT = 7,
    TRON_KEY_ARROW_RIGHT = 8,
    TRON_KEY_ARROW_UP = 9,
    TRON_KEY_ARROW_DOWN = 10,
    TRON_KEY_PAGE_UP = 11,
    TRON_KEY_PAGE_DOWN = 12,
    TRON_KEY_HOME = 13,
    TRON_KEY_END = 14,
    TRON_KEY_F1 = 15,
    TRON_KEY_F2 = 16,
    TRON_KEY_F3 = 17,
    TRON_KEY_F4 = 18,
    TRON_KEY_F5 = 19,
    TRON_KEY_F6 = 20,
    TRON_KEY_F7 = 21,
    TRON_KEY_F8 = 22,
    TRON_KEY_F9 = 23,
    TRON_KEY_F10 = 24,
    TRON_KEY_F11 = 25,
    TRON_KEY_F12 = 26
} TronNamedKey;

/* Modifier bitmask matching Kitty keyboard protocol bit positions. */
#define TRON_MOD_SHIFT (1u << 0)
#define TRON_MOD_ALT   (1u << 1)
#define TRON_MOD_CTRL  (1u << 2)
#define TRON_MOD_SUPER (1u << 3)
#define TRON_MOD_HYPER (1u << 4)
#define TRON_MOD_META  (1u << 5)

/* Opaque handle owning a headless `Terminal` + VT `Parser`. */
typedef struct TronTerminal TronTerminal;

/* Opaque reusable viewport snapshot handle. */
typedef struct TronSnapshot TronSnapshot;

/* Owned heap byte slice returned by libtron; free via `tron_bytes_free`. */
typedef struct TronBytes {
    uint8_t *ptr;
    size_t len;
    size_t cap;
} TronBytes;

/* Resolved cell color (default, palette index in `r`, or 24-bit RGB). */
typedef struct TronColor {
    uint8_t kind;
    uint8_t r;
    uint8_t g;
    uint8_t b;
} TronColor;

/* Snapshot view of one terminal grid cell. */
typedef struct TronCell {
    uint32_t codepoint;
    TronColor fg;
    TronColor bg;
    uint16_t flags;
    uint16_t extended;
} TronCell;

/* Snapshot view of the terminal cursor. */
typedef struct TronCursor {
    size_t row;
    size_t col;
    uint8_t shape;
    bool visible;
    bool blinking;
} TronCursor;

/* Snapshot view of an active Graphics 3D (`G3`) viewport placement. */
typedef struct TronScene3dPlacement {
    uint32_t asset_id;
    uint32_t placement_id;
    int64_t line;
    size_t col;
    uint32_t cols;
    uint32_t rows;
    int32_t z;
    uint8_t shading;
    uint8_t interaction;
    bool alt_screen;
    bool virtual_placement;
    bool pick;
} TronScene3dPlacement;

/* Returns `TRON_ABI_VERSION` compiled into the library. */
uint32_t tron_abi_version(void);

/* Releases a `TronBytes` buffer allocated by libtron. Safe on empty/NULL buffers. */
void tron_bytes_free(TronBytes bytes);

/* Creates a headless terminal with `cols` x `rows` cells and `scrollback` history lines. */
TronTerminal *tron_terminal_new(size_t cols, size_t rows, size_t scrollback);

/* Destroys a terminal handle created by `tron_terminal_new`. */
void tron_terminal_free(TronTerminal *term);

/* Feeds raw VT / UTF-8 / Kitty / G3 bytes into the terminal parser. */
TronStatus tron_terminal_advance(TronTerminal *term, const uint8_t *bytes, size_t len);

/* Resizes the terminal grid (reflowing scrollback automatically). */
TronStatus tron_terminal_resize(TronTerminal *term, size_t cols, size_t rows);

/* Sets physical cell pixel dimensions used for Kitty graphics & G3 viewports. */
TronStatus tron_terminal_set_cell_pixels(TronTerminal *term, uint32_t width, uint32_t height);

/* Configures Graphics 3D (`G3`) memory quota and local transfer permissions. */
TronStatus tron_terminal_set_scene3d_limits(
    TronTerminal *term,
    size_t quota_bytes,
    bool allow_files,
    bool allow_external
);

/* Drains queued terminal response bytes (e.g. DA1, G3 `a=q`) into `*out`. */
TronStatus tron_terminal_take_responses(TronTerminal *term, TronBytes *out);

/* Copies the current window title (UTF-8, not NUL-terminated) into `*out`. */
TronStatus tron_terminal_title(const TronTerminal *term, TronBytes *out);

/* Returns the active terminal `Modes` bitmask (or 0 on NULL). */
uint32_t tron_terminal_modes(const TronTerminal *term);

/* Returns true if the terminal is currently on the alternate screen buffer. */
bool tron_terminal_is_alt_screen(const TronTerminal *term);

/* Allocates a reusable viewport snapshot handle. */
TronSnapshot *tron_snapshot_new(void);

/* Destroys a snapshot handle created by `tron_snapshot_new`. */
void tron_snapshot_free(TronSnapshot *snap);

/* Captures an incremental viewport snapshot from `term` into `snap`. */
TronStatus tron_terminal_snapshot(TronTerminal *term, TronSnapshot *snap);

/* Returns snapshot grid dimensions, top scrollback line, and per-row damage flags. */
size_t tron_snapshot_cols(const TronSnapshot *snap);
size_t tron_snapshot_rows(const TronSnapshot *snap);
int64_t tron_snapshot_top_line(const TronSnapshot *snap);
bool tron_snapshot_row_damaged(const TronSnapshot *snap, size_t row);

/* Reads cursor state from `snap` into `*out`. */
TronStatus tron_snapshot_cursor(const TronSnapshot *snap, TronCursor *out);

/* Reads cell `(row, col)` from `snap` into `*out`. */
TronStatus tron_snapshot_cell(const TronSnapshot *snap, size_t row, size_t col, TronCell *out);

/* Extracts trimmed UTF-8 text of viewport `row` into `*out`. */
TronStatus tron_snapshot_row_text(const TronSnapshot *snap, size_t row, TronBytes *out);

/* Returns the number of active Graphics 3D (`G3`) viewport placements in `snap`. */
size_t tron_snapshot_scene3d_count(const TronSnapshot *snap);

/* Reads `G3` placement `index` from `snap` into `*out`. */
TronStatus tron_snapshot_scene3d_placement(
    const TronSnapshot *snap,
    size_t index,
    TronScene3dPlacement *out
);

/* Encodes a terminal mouse report (X10 or SGR) into `*out`. */
TronStatus tron_encode_mouse(
    uint8_t button_code,
    bool pressed,
    bool motion,
    size_t row,
    size_t col,
    uint8_t mods_bits,
    bool sgr,
    TronBytes *out
);

/* Encodes a keyboard event (legacy xterm or Kitty keyboard protocol) into `*out`. */
TronStatus tron_encode_key(
    uint32_t named_key,
    const uint8_t *text_utf8,
    size_t text_len,
    uint8_t mods_bits,
    bool pressed,
    bool repeat,
    uint32_t modes_bits,
    uint8_t kitty_flags,
    TronBytes *out
);

#ifdef __cplusplus
}
#endif

#endif /* LIBTRON_H */
