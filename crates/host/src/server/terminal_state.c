// libghostty-vt 1.1.0. Legacy profiles install no PTY callbacks. The isolated
// Linux native profile installs these only on the authoritative live terminal.
#include <ghostty/vt.h>
#include <string.h>
#include <stdio.h>

#define OK(expr) ((expr) == GHOSTTY_SUCCESS)
#define REPLY_BYTES_MAX (16 * 1024)
#define REPLY_COUNT_MAX 256

typedef struct {
    uint8_t *data;
    size_t len, cap;
} Sink;

typedef struct {
    uint16_t rows, columns;
    size_t count, len;
    uint64_t dropped;
    uint16_t sizes[REPLY_COUNT_MAX];
    uint8_t data[REPLY_BYTES_MAX];
} ReplySink;

static void reply_pty(GhosttyTerminal terminal, void *userdata,
                      const uint8_t *data, size_t len) {
    (void)terminal;
    ReplySink *sink = userdata;
    // One callback is one complete Ghostty reply. Refuse it whole when either
    // bound is reached; never expose a prefix as terminal input.
    if (!sink || len > UINT16_MAX || sink->count == REPLY_COUNT_MAX ||
        len > REPLY_BYTES_MAX - sink->len) {
        if (sink) sink->dropped++;
        return;
    }
    if (len) memcpy(sink->data + sink->len, data, len);
    sink->sizes[sink->count++] = (uint16_t)len;
    sink->len += len;
}

static bool reply_size(GhosttyTerminal terminal, void *userdata,
                       GhosttySizeReportSize *size) {
    (void)terminal;
    ReplySink *sink = userdata;
    if (!sink) return false;
    size->rows = sink->rows;
    size->columns = sink->columns;
    // This Daemon owns cells, not physical viewport metrics. Pixel queries are
    // answered with zero dimensions rather than guessed rendering geometry.
    size->cell_width = 0;
    size->cell_height = 0;
    return true;
}

static bool reply_color_scheme(GhosttyTerminal terminal, void *userdata,
                               GhosttyColorScheme *scheme) {
    (void)terminal;
    (void)userdata;
    *scheme = GHOSTTY_COLOR_SCHEME_DARK;
    return true;
}

bool ottiri_vt_enable_replies(GhosttyTerminal terminal, ReplySink *sink) {
    // Match the native viewport's actual defaults so OSC 10/11 reports are authoritative.
    GhosttyColorRgb foreground = {0xed, 0xf3, 0xee};
    GhosttyColorRgb background = {0x10, 0x17, 0x18};
    return sink &&
        OK(ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &foreground)) &&
        OK(ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &background)) &&
        OK(ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_USERDATA, sink)) &&
        OK(ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                               (const void *)reply_pty)) &&
        OK(ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SIZE,
                               (const void *)reply_size)) &&
        OK(ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_SCHEME,
                               (const void *)reply_color_scheme));
}

static bool append(void *ctx, const uint8_t *bytes, size_t n) {
    Sink *s = ctx;
    if (n > s->cap - s->len) return false;
    if (n) memcpy(s->data + s->len, bytes, n);
    s->len += n;
    return true;
}

GhosttyTerminal ottiri_vt_new(uint16_t cols, uint16_t rows, size_t history) {
    GhosttyTerminal t = NULL;
    if (!OK(ghostty_terminal_new(NULL, &t, cols, rows))) return NULL;
    size_t continuation = 65536, lines = 10000;
    uint64_t no_images = 0;
    GhosttyResult graphics = ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, &no_images);
    if ((graphics != GHOSTTY_SUCCESS && graphics != GHOSTTY_UNSUPPORTED) ||
        !OK(ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES, &continuation)) ||
        !OK(ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES, &continuation)) ||
        !OK(ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &history)) ||
        !OK(ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &lines))) {
        ghostty_terminal_free(t);
        return NULL;
    }
    return t;
}

// Whether screen row `y` is a line that wrapped (`flag`: GHOSTTY_ROW_DATA_WRAP), or the rest
// of one (GHOSTTY_ROW_DATA_WRAP_CONTINUATION).
static bool row_is(GhosttyTerminal t, uint32_t y, GhosttyRowData flag, GhosttyGridRef *ref) {
    GhosttyPoint point = {.tag = GHOSTTY_POINT_TAG_SCREEN, .value.coordinate = {.x = 0, .y = y}};
    GhosttyRow row;
    bool yes = false;
    *ref = (GhosttyGridRef){0};
    return OK(ghostty_terminal_grid_ref(t, point, ref)) && OK(ghostty_grid_ref_row(ref, &row)) &&
        OK(ghostty_row_get(row, flag, &yes)) && yes;
}

// The formatter leaves out the rest of a wrapped line when it was erased, and all rows below move
// up. One blank there makes the copy wrap as the original did. `at`: where the rows begin in `out`.
static bool keep_erased_rows(GhosttyTerminal t, Sink *out, size_t at) {
    size_t rows = 0;
    uint16_t cols = 0;
    if (!OK(ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_TOTAL_ROWS, &rows)) ||
        !OK(ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_COLS, &cols))) return false;
    for (size_t y = 0; y < rows; y++) {
        GhosttyGridRef ref;
        bool wraps = row_is(t, (uint32_t)y, GHOSTTY_ROW_DATA_WRAP, &ref);
        bool erased = !wraps && y > 0 &&
            row_is(t, (uint32_t)y, GHOSTTY_ROW_DATA_WRAP_CONTINUATION, &ref);
        for (uint16_t x = 0; erased && x < cols; x++) {
            GhosttyCell cell;
            GhosttyCellContentTag content;
            bool text = true, styled = true;
            ref.x = x;
            erased = OK(ghostty_grid_ref_cell(&ref, &cell)) &&
                OK(ghostty_cell_get(cell, GHOSTTY_CELL_DATA_CONTENT_TAG, &content)) &&
                OK(ghostty_cell_get(cell, GHOSTTY_CELL_DATA_HAS_TEXT, &text)) &&
                OK(ghostty_cell_get(cell, GHOSTTY_CELL_DATA_HAS_STYLING, &styled)) &&
                content == GHOSTTY_CELL_CONTENT_CODEPOINT && !text && !styled;
        }
        // The end of this line: its line break, or in the last one the first sequence that is no
        // colour (`m`) or link (OSC).
        size_t end = at;
        for (; !wraps && end < out->len && out->data[end] != '\r'; end++) {
            if (out->data[end] != 033 || end + 1 >= out->len || out->data[end + 1] != '[') continue;
            size_t last = end + 2;
            while (last < out->len && (out->data[last] < 0x40 || out->data[last] > 0x7e)) last++;
            if (last >= out->len || out->data[last] != 'm') break;
            end = last;
        }
        if (wraps) continue;
        if (erased) {
            if (out->len == out->cap) return false;
            memmove(out->data + end + 1, out->data + end, out->len - end);
            out->data[end++] = ' ';
            out->len++;
        }
        at = end + 2;
    }
    return true;
}

// Append `t`'s screen to `out`. `under`: another screen comes over it.
static bool project(GhosttyTerminal t, Sink *out, bool under) {
    GhosttyWriter writer = {.write = append, .userdata = out};
    size_t start = out->len;
    GhosttyFormatter f;
    if (!OK(ghostty_formatter_terminal_new(NULL, &f, t))) return false;
    GhosttyFormatterFormat format = GHOSTTY_FORMATTER_FORMAT_VT;
    // Trimming drops blank prompt rows. Do not copy the observer's default palette.
    bool trim = false;
    // A wrapped line stays one line: it is copied whole and wraps again at another width. The
    // modes come before the text, so without automatic wrapping its rest would be lost.
    GhosttyTerminalModeConfig wrapping = {.mode = GHOSTTY_MODE_WRAPAROUND};
    bool unwrap = OK(ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_MODE, &wrapping)) && wrapping.value;
    GhosttyFormatterExtras extras = GHOSTTY_FORMATTER_EXTRA_STYLE | GHOSTTY_FORMATTER_EXTRA_HYPERLINK |
        GHOSTTY_FORMATTER_EXTRA_MODES | GHOSTTY_FORMATTER_EXTRA_CURSOR |
        GHOSTTY_FORMATTER_EXTRA_TABSTOPS;
    // Restore the live character mapping after painting, including at a pending wrap.
    // The hidden primary's mapping must not reinterpret the alternate screen's paint, and the
    // scrolling region, which both screens share, must not scroll it.
    if (!under) extras |= GHOSTTY_FORMATTER_EXTRA_CHARSETS | GHOSTTY_FORMATTER_EXTRA_SCROLLING_REGION;
    bool ok = OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_EMIT, &format)) &&
        OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_TRIM, &trim)) &&
        OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap)) &&
        OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_EXTRAS, &extras)) &&
        OK(ghostty_formatter_format(f, writer));
    ghostty_formatter_free(f);
    if (!ok) return false;
    // The rows begin at the first `home`, after the modes. A program that covers another screen
    // does not start in the colour that one ended with.
    static const uint8_t reset[] = "\033[0m";
    size_t home = start, n = sizeof reset - 1;
    while (home + 3 <= out->len && memcmp(out->data + home, "\033[H", 3) != 0) home++;
    if (home + 3 > out->len || n > out->cap - out->len) return false;
    memmove(out->data + home + n, out->data + home, out->len - home);
    memcpy(out->data + home, reset, n);
    out->len += n;
    return !unwrap || keep_erased_rows(t, out, home + n + 3);
}

// The binary snapshot never leaves the Daemon. It lets us switch screens or
// discard history without touching the live Terminal or its unfinished input.
static GhosttyTerminal copy_of(GhosttyTerminal t, Sink *scratch) {
    GhosttyWriter writer = {.write = append, .userdata = scratch};
    GhosttySnapshotDecoder decoder;
    scratch->len = 0;
    if (!OK(ghostty_snapshot_encode(t, writer)) ||
        !OK(ghostty_snapshot_decoder_new_buf(NULL, &decoder, scratch->data, scratch->len))) return NULL;
    GhosttyTerminal copy = NULL;
    GhosttyResult result = ghostty_snapshot_decoder_decode(decoder, &copy);
    ghostty_snapshot_decoder_free(decoder);
    return OK(result) ? copy : NULL;
}

size_t ottiri_vt_snapshot(GhosttyTerminal t, uint8_t *buf, size_t cap,
                      uint8_t *temp, size_t temp_cap, bool visible_only) {
    GhosttyTerminalScreen screen;
    if (!OK(ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &screen))) return 0;
    Sink out = {buf, 0, cap}, scratch = {temp, 0, temp_cap};
    GhosttyWriter writer = {.write = append, .userdata = &out};
    if (!append(&out, (const uint8_t *)"\033c", 2)) return 0;
    GhosttyColorRgb palette[256], defaults[256];
    if (!OK(ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, palette)) ||
        !OK(ghostty_terminal_get(t, GHOSTTY_TERMINAL_DATA_COLOR_PALETTE_DEFAULT, defaults))) return 0;
    for (unsigned i = 0; i < 256; i++) {
        GhosttyColorRgb c = palette[i], d = defaults[i];
        if (c.r == d.r && c.g == d.g && c.b == d.b) continue;
        char osc[40];
        int n = snprintf(osc, sizeof osc, "\033]4;%u;rgb:%02x/%02x/%02x\033\\", i, c.r, c.g, c.b);
        if (n < 0 || (size_t)n >= sizeof osc || !append(&out, (const uint8_t *)osc, (size_t)n)) return 0;
    }
    bool alt = screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE;
    if (alt || visible_only) {
        GhosttyTerminal copy = copy_of(t, &scratch);
        if (!copy) return 0;
        if (alt) {
            static const uint8_t leave[] = "\030\033[?1049l";
            ghostty_terminal_vt_write(copy, leave, sizeof leave - 1);
        }
        size_t zero = 0;
        bool ok = (!visible_only || OK(ghostty_terminal_set(copy,
            GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &zero))) && project(copy, &out, alt);
        ghostty_terminal_free(copy);
        if (!ok) return 0;
    }
    if ((alt || !visible_only) && !project(t, &out, false)) return 0;
    if (!OK(ghostty_terminal_continuation_write(t, writer))) return 0;
    return out.len;
}
