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

static bool project(GhosttyTerminal t, GhosttyWriter writer, bool final_screen) {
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
        GHOSTTY_FORMATTER_EXTRA_SCROLLING_REGION | GHOSTTY_FORMATTER_EXTRA_TABSTOPS;
    // Restore the live character mapping after painting, including at a pending wrap.
    // The hidden primary's mapping must not reinterpret the alternate screen's paint.
    if (final_screen) extras |= GHOSTTY_FORMATTER_EXTRA_CHARSETS;
    bool ok = OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_EMIT, &format)) &&
        OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_TRIM, &trim)) &&
        OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap)) &&
        OK(ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_EXTRAS, &extras)) &&
        OK(ghostty_formatter_format(f, writer));
    ghostty_formatter_free(f);
    return ok;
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
            GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &zero))) && project(copy, writer, !alt);
        ghostty_terminal_free(copy);
        if (!ok) return 0;
    }
    if ((alt || !visible_only) && !project(t, writer, true)) return 0;
    if (!OK(ghostty_terminal_continuation_write(t, writer))) return 0;
    return out.len;
}
