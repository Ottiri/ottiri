#include <ghostty/vt.h>
#include <stdlib.h>
#include <string.h>

enum { CELL_WIDTH = 9, CELL_HEIGHT = 18 };

typedef struct {
    GhosttyTerminal terminal;
    GhosttyMouseEncoder mouse;
    GhosttyMouseEvent event;
    GhosttyRenderState state;
    GhosttyRenderStateRowIterator rows;
    GhosttyRenderStateRowCells cells;
    GhosttyBuffer utf8;
    // What a program put in the clipboard, until the window takes it.
    uint8_t *clip;
    size_t clip_len;
    GhosttyTrackedGridRef mark;
} Grid;

enum { CLIP_LIMIT = 1024 * 1024 };

// Programs may write text to the clipboard. There is no callback for reading it.
static void on_clip(GhosttyTerminal terminal, void *userdata, const GhosttyClipboardWrite *write) {
    (void)terminal;
    Grid *g = userdata;
    GhosttyClipboardWriteReply reply = GHOSTTY_INIT_SIZED(GhosttyClipboardWriteReply);
    reply.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED;
    for (size_t i = 0; write->location == GHOSTTY_CLIPBOARD_LOCATION_STANDARD && i < write->contents_len; i++) {
        GhosttyString mime = write->contents[i].mime, data = write->contents[i].data;
        if (mime.len < 10 || memcmp(mime.ptr, "text/plain", 10) || !data.len || data.len > CLIP_LIMIT) continue;
        uint8_t *buf = realloc(g->clip, data.len);
        if (!buf) break;
        memcpy(buf, data.ptr, data.len);
        g->clip = buf;
        g->clip_len = data.len;
        reply.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS;
        break;
    }
    write->reply(write, &reply);
}

// Borrow what a program copied since the last call. Valid until the next feed.
const uint8_t *ottiri_vt_clip(Grid *g, size_t *len) {
    *len = g->clip_len;
    g->clip_len = 0;
    return g->clip;
}

void ottiri_vt_free(Grid *g) {
    free(g->utf8.ptr);
    free(g->clip);
    if (g->mark) ghostty_tracked_grid_ref_free(g->mark);
    ghostty_render_state_row_cells_free(g->cells);
    ghostty_render_state_row_iterator_free(g->rows);
    ghostty_render_state_free(g->state);
    ghostty_mouse_event_free(g->event);
    ghostty_mouse_encoder_free(g->mouse);
    ghostty_terminal_free(g->terminal);
    free(g);
}

static bool mouse_size(Grid *g, uint16_t cols, uint16_t rows) {
    GhosttyMouseEncoderSize size = GHOSTTY_INIT_SIZED(GhosttyMouseEncoderSize);
    size.screen_width = cols * CELL_WIDTH;
    size.screen_height = rows * CELL_HEIGHT;
    size.cell_width = CELL_WIDTH;
    size.cell_height = CELL_HEIGHT;
    return ghostty_mouse_encoder_set(g->mouse, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size) == GHOSTTY_SUCCESS;
}

Grid *ottiri_vt_new(uint16_t cols, uint16_t rows) {
    Grid *g = calloc(1, sizeof(*g));
    if (!g) return NULL;
    // Ghostty's default 10 kB cap would prune history before the line limit.
    size_t lines = 10000, bytes = SIZE_MAX;
    if (ghostty_terminal_new(NULL, &g->terminal, cols, rows) != GHOSTTY_SUCCESS ||
        ghostty_terminal_set(g->terminal, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &lines) != GHOSTTY_SUCCESS ||
        ghostty_terminal_set(g->terminal, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &bytes) != GHOSTTY_SUCCESS ||
        ghostty_terminal_set(g->terminal, GHOSTTY_TERMINAL_OPT_USERDATA, g) != GHOSTTY_SUCCESS ||
        ghostty_terminal_set(g->terminal, GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE, on_clip) != GHOSTTY_SUCCESS ||
        ghostty_mouse_encoder_new(NULL, &g->mouse) != GHOSTTY_SUCCESS ||
        ghostty_mouse_event_new(NULL, &g->event) != GHOSTTY_SUCCESS ||
        ghostty_mouse_encoder_set(g->mouse, GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, &(bool){true}) != GHOSTTY_SUCCESS ||
        !mouse_size(g, cols, rows) ||
        ghostty_render_state_new(NULL, &g->state) != GHOSTTY_SUCCESS ||
        ghostty_render_state_row_iterator_new(NULL, &g->rows) != GHOSTTY_SUCCESS ||
        ghostty_render_state_row_cells_new(NULL, &g->cells) != GHOSTTY_SUCCESS) {
        ottiri_vt_free(g);
        return NULL;
    }
    return g;
}

void ottiri_vt_feed(Grid *g, const uint8_t *bytes, size_t len) {
    ghostty_terminal_vt_write(g->terminal, bytes, len);
}

bool ottiri_vt_cursor(Grid *g, uint16_t *x, uint16_t *y) {
    GhosttyRenderStateCursor cursor = GHOSTTY_INIT_SIZED(GhosttyRenderStateCursor);
    if (ghostty_render_state_update(g->state, g->terminal) != GHOSTTY_SUCCESS ||
        ghostty_render_state_get(g->state, GHOSTTY_RENDER_STATE_DATA_CURSOR, &cursor) != GHOSTTY_SUCCESS ||
        !cursor.visible || !cursor.viewport_has_value) return false;
    *x = cursor.viewport_x;
    *y = cursor.viewport_y;
    return true;
}

bool ottiri_vt_mode(Grid *g, uint16_t mode) {
    GhosttyTerminalModeConfig config = {.mode = ghostty_mode_new(mode, false)};
    return ghostty_terminal_get(g->terminal, GHOSTTY_TERMINAL_DATA_MODE, &config) == GHOSTTY_SUCCESS && config.value;
}

bool ottiri_vt_resize(Grid *g, uint16_t cols, uint16_t rows) {
    return ghostty_terminal_resize(g->terminal, cols, rows, CELL_WIDTH, CELL_HEIGHT) == GHOSTTY_SUCCESS &&
           mouse_size(g, cols, rows);
}

bool ottiri_vt_bottom(Grid *g) {
    GhosttyTerminalScrollViewport scroll = {.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM};
    return ghostty_terminal_scroll_viewport(g->terminal, scroll) == GHOSTTY_SUCCESS;
}

bool ottiri_vt_scroll(Grid *g, int32_t delta) {
    GhosttyTerminalScrollViewport scroll = {.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA, .value.delta = delta};
    return ghostty_terminal_scroll_viewport(g->terminal, scroll) == GHOSTTY_SUCCESS;
}

// Show from this row on, counted from the start of the history.
bool ottiri_vt_show(Grid *g, size_t row) {
    GhosttyTerminalScrollViewport scroll = {.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW, .value.row = row};
    return ghostty_terminal_scroll_viewport(g->terminal, scroll) == GHOSTTY_SUCCESS;
}

// All rows, and the first one that is shown.
bool ottiri_vt_place(Grid *g, uint64_t *total, uint64_t *top) {
    GhosttyTerminalScrollbar bar;
    if (ghostty_terminal_get(g->terminal, GHOSTTY_TERMINAL_DATA_SCROLLBAR, &bar) != GHOSTTY_SUCCESS) return false;
    *total = bar.total;
    *top = bar.offset;
    return true;
}

bool ottiri_vt_tracking(Grid *g) {
    bool tracking;
    return ghostty_terminal_get(g->terminal, GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING, &tracking) == GHOSTTY_SUCCESS && tracking;
}

// Encode one event as the program asked for it. Nothing when it did not ask.
bool ottiri_vt_mouse(Grid *g, GhosttyMouseAction action, GhosttyMouseButton button, uint16_t col, uint16_t row,
                     uint8_t mods, uint8_t *buf, size_t cap, size_t *len) {
    // Use the cell center for pixel reporting.
    GhosttyMousePosition pos = {col * CELL_WIDTH + CELL_WIDTH / 2, row * CELL_HEIGHT + CELL_HEIGHT / 2};
    bool held = button != GHOSTTY_MOUSE_BUTTON_UNKNOWN && action != GHOSTTY_MOUSE_ACTION_RELEASE;
    return ghostty_mouse_encoder_set_from_terminal(g->mouse, g->terminal) == GHOSTTY_SUCCESS &&
           ghostty_mouse_encoder_set(g->mouse, GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, &held) == GHOSTTY_SUCCESS &&
           ghostty_mouse_event_set_action(g->event, action) == GHOSTTY_SUCCESS &&
           ghostty_mouse_event_set_mods(g->event, ((mods & 1) ? GHOSTTY_MODS_SHIFT : 0) |
                                        ((mods & 2) ? GHOSTTY_MODS_CTRL : 0) |
                                        ((mods & 4) ? GHOSTTY_MODS_ALT : 0)) == GHOSTTY_SUCCESS &&
           (button == GHOSTTY_MOUSE_BUTTON_UNKNOWN ? ghostty_mouse_event_clear_button(g->event)
                                                   : ghostty_mouse_event_set_button(g->event, button)) == GHOSTTY_SUCCESS &&
           ghostty_mouse_event_set_position(g->event, pos) == GHOSTTY_SUCCESS &&
           ghostty_mouse_encoder_encode(g->mouse, g->event, buf, cap, len) == GHOSTTY_SUCCESS;
}

static bool cell_at(Grid *g, uint16_t col, uint16_t row, GhosttyGridRef *ref) {
    GhosttyPoint point = {.tag = GHOSTTY_POINT_TAG_VIEWPORT, .value.coordinate = {.x = col, .y = row}};
    return ghostty_terminal_grid_ref(g->terminal, point, ref) == GHOSTTY_SUCCESS;
}

// Follow the row that is `row` of the viewport now, wherever the text goes.
bool ottiri_vt_mark(Grid *g, uint16_t row) {
    GhosttyPoint point = {.tag = GHOSTTY_POINT_TAG_VIEWPORT, .value.coordinate = {.x = 0, .y = row}};
    if (g->mark) return ghostty_tracked_grid_ref_set(g->mark, g->terminal, point) == GHOSTTY_SUCCESS;
    return ghostty_terminal_grid_ref_track(g->terminal, point, &g->mark) == GHOSTTY_SUCCESS;
}

// Where that row is now, counted from the top of the viewport. False: its text is gone.
bool ottiri_vt_marked(Grid *g, int64_t *row) {
    GhosttyGridRef top = {0};
    GhosttyPointCoordinate first, mark;
    if (!g->mark || !ghostty_tracked_grid_ref_has_value(g->mark) || !cell_at(g, 0, 0, &top) ||
        ghostty_terminal_point_from_grid_ref(g->terminal, &top, GHOSTTY_POINT_TAG_SCREEN, &first) != GHOSTTY_SUCCESS ||
        ghostty_tracked_grid_ref_point(g->mark, GHOSTTY_POINT_TAG_SCREEN, &mark) != GHOSTTY_SUCCESS) return false;
    *row = (int64_t)mark.y - first.y;
    return true;
}

// Whether a full-screen program runs. It has no history.
bool ottiri_vt_alternate(Grid *g) {
    GhosttyTerminalScreen screen;
    return ghostty_terminal_get(g->terminal, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &screen) == GHOSTTY_SUCCESS &&
           screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE;
}

// The address of an OSC 8 link. False: none there, or longer than `cap`.
bool ottiri_vt_link(Grid *g, uint16_t col, uint16_t row, uint8_t *buf, size_t cap, size_t *len) {
    GhosttyGridRef ref = {0};
    return cell_at(g, col, row, &ref) &&
           ghostty_grid_ref_hyperlink_uri(&ref, buf, cap, len) == GHOSTTY_SUCCESS && *len > 0;
}

// Whether this row continues the one above it.
bool ottiri_vt_wrapped(Grid *g, uint16_t row) {
    GhosttyGridRef ref = {0};
    GhosttyRow raw;
    bool wrapped;
    return cell_at(g, 0, row, &ref) && ghostty_grid_ref_row(&ref, &raw) == GHOSTTY_SUCCESS &&
           ghostty_row_get(raw, GHOSTTY_ROW_DATA_WRAP_CONTINUATION, &wrapped) == GHOSTTY_SUCCESS && wrapped;
}

bool ottiri_vt_wheel(Grid *g, int32_t delta, uint16_t col, uint16_t row, uint8_t mods,
                     uint8_t *buf, size_t cap, size_t *len) {
    if (!ottiri_vt_tracking(g)) {
        *len = 0;
        return ottiri_vt_scroll(g, delta);
    }

    // Wheel reports are presses only.
    GhosttyMouseButton button = delta < 0 ? GHOSTTY_MOUSE_BUTTON_FOUR : GHOSTTY_MOUSE_BUTTON_FIVE;
    return ottiri_vt_mouse(g, GHOSTTY_MOUSE_ACTION_PRESS, button, col, row, mods, buf, cap, len);
}

bool ottiri_vt_begin(Grid *g) {
    return ghostty_render_state_update(g->state, g->terminal) == GHOSTTY_SUCCESS &&
        ghostty_render_state_get(g->state, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &g->rows) == GHOSTTY_SUCCESS;
}

bool ottiri_vt_row(Grid *g) {
    return ghostty_render_state_row_iterator_next(g->rows) &&
        ghostty_render_state_row_get(g->rows, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &g->cells) == GHOSTTY_SUCCESS;
}

typedef struct {
    const uint8_t *ptr;
    size_t len;
    size_t gap;
    uint32_t rgb;
    // 0xRRGGBB, or NO_FILL for the terminal's own background.
    uint32_t fill;
    uint8_t marks;
} Glyph;

enum { FOREGROUND = 0xedf3ee, BACKGROUND = 0x101718, NO_FILL = UINT32_MAX };
enum { MARK_BOLD = 1, MARK_ITALIC = 2, MARK_UNDERLINE = 4, MARK_STRIKE = 8 };

static uint32_t pack(GhosttyColorRgb c) {
    return (uint32_t)c.r << 16 | (uint32_t)c.g << 8 | c.b;
}

static uint32_t halfway(uint32_t a, uint32_t b) {
    return ((a & 0xfefefe) >> 1) + ((b & 0xfefefe) >> 1);
}

// A color of the cell, or `none` where the cell leaves it to the terminal.
static bool cell_color(Grid *g, GhosttyRenderStateRowCellsData which, uint32_t none, uint32_t *out) {
    GhosttyColorRgb color;
    GhosttyResult result = ghostty_render_state_row_cells_get(g->cells, which, &color);
    *out = result == GHOSTTY_SUCCESS ? pack(color) : none;
    return result == GHOSTTY_SUCCESS || result == GHOSTTY_NO_VALUE;
}

static bool cell_style(Grid *g, Glyph *out, bool *hidden) {
    bool styled;
    *hidden = false;
    out->marks = 0;
    if (!cell_color(g, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR, FOREGROUND, &out->rgb) ||
        !cell_color(g, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR, NO_FILL, &out->fill) ||
        ghostty_render_state_row_cells_get(g->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING, &styled) != GHOSTTY_SUCCESS)
        return false;
    if (!styled) return true;
    GhosttyStyle style;
    if (ghostty_render_state_row_cells_get(g->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, &style) != GHOSTTY_SUCCESS)
        return false;
    if (style.flags & GHOSTTY_STYLE_FLAG_INVERSE) {
        uint32_t ink = out->rgb;
        out->rgb = out->fill == NO_FILL ? BACKGROUND : out->fill;
        out->fill = ink;
    }
    if (style.flags & GHOSTTY_STYLE_FLAG_FAINT)
        out->rgb = halfway(out->rgb, out->fill == NO_FILL ? BACKGROUND : out->fill);
    *hidden = style.flags & GHOSTTY_STYLE_FLAG_INVISIBLE;
    out->marks = (style.flags & GHOSTTY_STYLE_FLAG_BOLD ? MARK_BOLD : 0) |
                 (style.flags & GHOSTTY_STYLE_FLAG_ITALIC ? MARK_ITALIC : 0) |
                 (GHOSTTY_STYLE_UNDERLINE(style) != GHOSTTY_SGR_UNDERLINE_NONE ? MARK_UNDERLINE : 0) |
                 (style.flags & GHOSTTY_STYLE_FLAG_STRIKETHROUGH ? MARK_STRIKE : 0);
    return true;
}

// Borrow one UTF-8 cluster until the next call. Skip cells that show nothing,
// but carry interior gaps forward to maintain column positions.
bool ottiri_vt_glyph(Grid *g, Glyph *out) {
    *out = (Glyph){0};
    while (ghostty_render_state_row_cells_next(g->cells)) {
        GhosttyResult result = ghostty_render_state_row_cells_get(
            g->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8, &g->utf8);
        if (result == GHOSTTY_OUT_OF_SPACE) {
            uint8_t *buf = realloc(g->utf8.ptr, g->utf8.len);
            if (!buf) return false;
            g->utf8.ptr = buf;
            g->utf8.cap = g->utf8.len;
            result = ghostty_render_state_row_cells_get(
                g->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8, &g->utf8);
        }
        if (result != GHOSTTY_SUCCESS) return false;
        bool hidden;
        if (!cell_style(g, out, &hidden)) return false;
        if (g->utf8.len && !hidden) {
            out->ptr = g->utf8.ptr;
            out->len = g->utf8.len;
            return true;
        }
        GhosttyCell cell;
        GhosttyCellWide wide;
        if (ghostty_render_state_row_cells_get(g->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, &cell) != GHOSTTY_SUCCESS ||
            ghostty_cell_get(cell, GHOSTTY_CELL_DATA_WIDE, &wide) != GHOSTTY_SUCCESS) return false;
        // A wide cluster already covers its tail. A hidden one leaves two cells.
        if (wide == GHOSTTY_CELL_WIDE_SPACER_TAIL && !hidden) continue;
        if (out->fill != NO_FILL || out->marks & (MARK_UNDERLINE | MARK_STRIKE)) {
            out->ptr = (const uint8_t *)" ";
            out->len = 1;
            return true;
        }
        out->gap++;
    }
    return true;
}
