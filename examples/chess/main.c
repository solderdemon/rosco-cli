/*
 * A chessboard to push pieces around on: SolderDemon video card for the picture, PS/2 mouse and
 * keyboard through the adapter on the GPIO card's header J2. It knows no rules of chess.
 */
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "pieces.h"
#include "ps2.h"
#include "video.h"

#define SQUARE      56                          /* pixels; pieces.h is drawn for it */
#define SQUARE_BYTES (SQUARE / 8)
#define BOARD       (8 * SQUARE)
#define BOARD_X     24                          /* on a byte boundary, so squares are whole bytes */
#define BOARD_Y     8
#define PANEL_COL   62                          /* the text right of the board */
#define MOVE_ROW    40

#define WHITE       0x00
#define BLACK       0x08
#define KIND(piece) ((piece) & 7)

static uint8_t board[8][8];                     /* [0] is rank 8, the top row */

/* Pointer, in pixels from the board's corner. Mouse and arrow keys both move it. */
static int pointer_x = BOARD / 2 + SQUARE / 2, pointer_y = 6 * SQUARE + SQUARE / 2;

static uint8_t hand;                            /* the piece picked up, or NONE */
static int from_row, from_col;

/* Squares to repaint, a bit each, separately for the two pages of video memory. */
static uint8_t dirty[2][8];
static bool changed;

static const uint8_t arrow_body[20][2] = {
    { 0x00, 0x00 }, { 0x40, 0x00 }, { 0x60, 0x00 }, { 0x70, 0x00 }, { 0x78, 0x00 },
    { 0x7C, 0x00 }, { 0x7E, 0x00 }, { 0x7F, 0x00 }, { 0x7F, 0x80 }, { 0x7F, 0xC0 },
    { 0x7F, 0xE0 }, { 0x7E, 0x00 }, { 0x77, 0x00 }, { 0x67, 0x00 }, { 0x43, 0x80 },
    { 0x03, 0x80 }, { 0x01, 0xC0 }, { 0x01, 0xC0 }, { 0x00, 0x00 }, { 0x00, 0x00 },
};
static const uint8_t arrow_outline[20][2] = {
    { 0xC0, 0x00 }, { 0xE0, 0x00 }, { 0xF0, 0x00 }, { 0xF8, 0x00 }, { 0xFC, 0x00 },
    { 0xFE, 0x00 }, { 0xFF, 0x00 }, { 0xFF, 0x80 }, { 0xFF, 0xC0 }, { 0xFF, 0xE0 },
    { 0xFF, 0xF0 }, { 0xFF, 0xF0 }, { 0xFF, 0x80 }, { 0xFF, 0x80 }, { 0xEF, 0xC0 },
    { 0xC7, 0xC0 }, { 0x03, 0xE0 }, { 0x03, 0xE0 }, { 0x03, 0xE0 }, { 0x00, 0x00 },
};

static int clamp(int value, int low, int high)
{
    return value < low ? low : value > high ? high : value;
}

/* ---- drawing ---------------------------------------------------------------------------- */

static volatile uint8_t *board_address(int x, int y)
{
    return (volatile uint8_t *)VIDEO_ADDR(video_drawn_page(), BOARD_X + x, BOARD_Y + y);
}

static void draw_square(int row, int col)
{
    const uint8_t piece = board[row][col];
    const uint8_t *body = piece_body[KIND(piece)][0];
    const uint8_t *outline = piece_outline[KIND(piece)][0];
    const uint8_t ground = (row + col) & 1 ? 0x00 : 0xFF;
    const uint8_t ink = piece & BLACK ? 0xFF : 0x00;

    for (int y = 0; y < SQUARE; y++) {
        volatile uint8_t *out = board_address(col * SQUARE, row * SQUARE + y);
        for (int i = 0; i < SQUARE_BYTES; i++, out += 2) {
            const uint8_t mask = *outline++;
            *out = (uint8_t)((ground & ~mask) | ((*body++ ^ ink) & mask));
        }
    }
}

/* Draw a picture anywhere on the board, over what is there; the board's edges cut it off. */
static void draw_over(int x, int y, const uint8_t *body, const uint8_t *outline,
                      int width_bytes, int height, uint8_t ink)
{
    const int shift = x & 7;
    const int columns = BOARD / 8 - x / 8;

    for (; height > 0 && y < BOARD; height--, y++) {
        volatile uint8_t *out = board_address(x, y);
        uint16_t b = 0, o = 0;
        for (int i = 0; i <= width_bytes; i++, out += 2) {
            b = (uint16_t)(b << 8);
            o = (uint16_t)(o << 8);
            if (i < width_bytes) {
                b |= *body++;
                o |= *outline++;
            }
            const uint8_t mask = (uint8_t)(o >> shift);
            if (mask && i < columns)
                *out = (uint8_t)((*out & ~mask) | (((b >> shift) ^ ink) & mask));
        }
    }
}

/* Repaint these pixels of the board on one page, the next time it is drawn. */
static void mark(unsigned page, int x, int y, int width, int height)
{
    const int last_row = clamp((y + height - 1) / SQUARE, 0, 7);
    const int last_col = clamp((x + width - 1) / SQUARE, 0, 7);

    for (int row = y / SQUARE; row <= last_row; row++)
        for (int col = x / SQUARE; col <= last_col; col++)
            dirty[page][row] |= (uint8_t)(1 << col);
}

static void mark_square(int row, int col)
{
    dirty[0][row] |= (uint8_t)(1 << col);
    dirty[1][row] |= (uint8_t)(1 << col);
    changed = true;
}

static void draw_frame(void)
{
    const unsigned page = video_drawn_page();

    for (int row = 0; row < 8; row++) {
        for (int col = 0; col < 8; col++)
            if (dirty[page][row] & (1 << col))
                draw_square(row, col);
        dirty[page][row] = 0;
    }
    if (hand) {
        const int x = clamp(pointer_x - SQUARE / 2, 0, BOARD - SQUARE);
        const int y = clamp(pointer_y - SQUARE / 2, 0, BOARD - SQUARE);
        draw_over(x, y, piece_body[KIND(hand)][0], piece_outline[KIND(hand)][0], SQUARE_BYTES, SQUARE,
                  hand & BLACK ? 0xFF : 0x00);
        mark(page, x, y, SQUARE, SQUARE);
    }
    draw_over(pointer_x, pointer_y, arrow_body[0], arrow_outline[0], 2, 20, 0x00);
    mark(page, pointer_x, pointer_y, 16, 20);

    video_flip();
    changed = false;
}

/* The same text on both pages, so that it stays when they are flipped. */
static void text(unsigned col, unsigned row, const char *s)
{
    const unsigned page = video_drawn_page();

    for (unsigned p = 0; p < 2; p++) {
        video_draw_page(p);
        video_text(col, row, s);
    }
    video_draw_page(page);
}

static void draw_surroundings(bool mouse, bool keyboard)
{
    for (unsigned page = 0; page < 2; page++) {
        video_draw_page(page);
        video_clear(0);
        video_rect(BOARD_X - 2, BOARD_Y - 2, BOARD + 4, BOARD + 4, 1);
    }
    for (int i = 0; i < 8; i++) {
        text(1, (unsigned)(BOARD_Y + i * SQUARE + SQUARE / 2) / 8, (char[]){ (char)('8' - i), 0 });
        text((unsigned)(BOARD_X + i * SQUARE + SQUARE / 2) / 8, 58, (char[]){ (char)('a' + i), 0 });
    }

    text(PANEL_COL, 3, "CHESSBOARD");
    text(PANEL_COL, 9, mouse ? "Mouse" : "No mouse");
    if (mouse) {
        text(PANEL_COL, 12, "left   take, put");
        text(PANEL_COL, 14, "right  put back");
    }
    text(PANEL_COL, 20, keyboard ? "Keyboard" : "No keyboard");
    if (keyboard) {
        text(PANEL_COL, 23, "arrows move");
        text(PANEL_COL, 25, "Enter  take, put");
        text(PANEL_COL, 27, "Bksp   put back");
        text(PANEL_COL, 29, "N      new game");
        text(PANEL_COL, 31, "Q      quit");
    }
}

/* ---- the game --------------------------------------------------------------------------- */

static void new_game(void)
{
    static const uint8_t back[8] = { ROOK, KNIGHT, BISHOP, QUEEN, KING, BISHOP, KNIGHT, ROOK };

    memset(board, NONE, sizeof board);
    for (int col = 0; col < 8; col++) {
        board[0][col] = back[col] | BLACK;
        board[1][col] = PAWN | BLACK;
        board[6][col] = PAWN | WHITE;
        board[7][col] = back[col] | WHITE;
    }
    hand = NONE;
    memset(dirty, 0xFF, sizeof dirty);
    changed = true;
    text(PANEL_COL, MOVE_ROW, "                ");
}

static void take(void)
{
    const int row = pointer_y / SQUARE, col = pointer_x / SQUARE;

    if (board[row][col] == NONE)
        return;
    hand = board[row][col];
    from_row = row;
    from_col = col;
    board[row][col] = NONE;
    mark_square(row, col);
}

static void put_back(void)
{
    if (!hand)
        return;
    board[from_row][from_col] = hand;
    hand = NONE;
    mark_square(from_row, from_col);
}

static void put(void)
{
    const int row = pointer_y / SQUARE, col = pointer_x / SQUARE;
    const uint8_t there = board[row][col];

    /* Its own square, or one a piece of the same colour stands on */
    if ((row == from_row && col == from_col) || (there && (there & BLACK) == (hand & BLACK))) {
        put_back();
        return;
    }
    board[row][col] = hand;
    hand = NONE;
    mark_square(row, col);

    char move[17];
    snprintf(move, sizeof move, "Move   %c%c%c%c%c", 'a' + from_col, '8' - from_row, there ? 'x' : '-',
             'a' + col, '8' - row);
    text(PANEL_COL, MOVE_ROW, move);
    printf("%s\n", move + 7);
}

static void move_pointer(int dx, int dy)
{
    /* Not to the very edge, where nothing of the arrow would be left to see */
    const int x = clamp(pointer_x + dx, 0, BOARD - 6);
    const int y = clamp(pointer_y + dy, 0, BOARD - 6);

    changed |= x != pointer_x || y != pointer_y;
    pointer_x = x;
    pointer_y = y;
}

/* A piece can be dragged with the button held, or taken with one click and put with another. */
static void use_mouse(const ps2_mouse_t *m)
{
    static uint8_t held;
    static bool just_taken;
    const uint8_t pressed = m->buttons & (uint8_t)~held;
    const uint8_t released = held & (uint8_t)~m->buttons;

    held = m->buttons;
    move_pointer(m->dx, -m->dy);
    if (pressed & 1) {
        just_taken = !hand;
        if (hand)
            put();
        else
            take();
    }
    if ((released & 1) && hand && just_taken &&
        (pointer_y / SQUARE != from_row || pointer_x / SQUARE != from_col))
        put();
    if (pressed & 2)
        put_back();
}

/* The arrow keys go from the middle of one square to the middle of the next. */
static void step(int cols, int rows)
{
    const int col = clamp(pointer_x / SQUARE + cols, 0, 7);
    const int row = clamp(pointer_y / SQUARE + rows, 0, 7);

    move_pointer(col * SQUARE + SQUARE / 2 - pointer_x, row * SQUARE + SQUARE / 2 - pointer_y);
}

static bool use_key(int key)
{
    switch (key) {
    case PS2_KEY_LEFT:  step(-1, 0); break;
    case PS2_KEY_RIGHT: step(1, 0); break;
    case PS2_KEY_UP:    step(0, -1); break;
    case PS2_KEY_DOWN:  step(0, 1); break;
    case '\r': case ' ':
        if (hand)
            put();
        else
            take();
        break;
    case 8: case 27:
        put_back();
        break;
    case 'n': case 'N':
        new_game();
        break;
    case 'q': case 'Q':
        return false;
    }
    return true;
}

int main(void)
{
    video_init();
    ps2_init(PS2_ON_J2);
    printf("Looking for the mouse and the keyboard on GPIO J2...\n");
    const bool keyboard = ps2_kbd_init() == 0;
    const bool mouse = ps2_mouse_init() == 0;
    printf("Mouse: %s, keyboard: %s\n", mouse ? "OK" : "none", keyboard ? "OK" : "none");
    if (!mouse && !keyboard)
        return 1;

    draw_surroundings(mouse, keyboard);
    new_game();
    video_draw_page(1);
    draw_frame();
    video_show(video_shown_page(), true);

    for (;;) {
        ps2_mouse_t m;
        /* A packet is three bytes and a call reads one of them */
        for (int i = 0; mouse && i < 3; i++)
            if (ps2_mouse_poll(&m)) {
                use_mouse(&m);
                break;
            }
        if (keyboard && !use_key(ps2_kbd_getc()))
            break;
        if (changed)
            draw_frame();
    }
    video_show(0, false);
    printf("Bye\n");
    return 0;
}
