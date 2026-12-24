#include "ps2.h"
#include "gpio.h"

#ifdef PS2_HOST_TEST
uint8_t mcDisableInterrupts(void);
void mcEnableInterrupts(uint8_t mask);
#define IN() gpio_read_port(in_port)
#define OUT(v) gpio_write_port(out_port, (v))
#else
#include <machine.h>
#define IN() (*in_reg)                /* the hot loop reads the register directly */
#define OUT(v) (*out_reg = (v))       /* a bit is due before the clock's 30..50 us low phase ends */
static volatile uint8_t *in_reg, *out_reg;
#endif

/* Everything below is in PS2_READS_PER_MS units: one unit = one pass of wait_for(). */
#define R(us)          ((uint32_t)(us) * PS2_READS_PER_MS / 1000 + 1)
#ifndef PS2_POLL_US
#define PS2_POLL_US    2000U          /* how long ps2_poll() leaves a clock released */
#endif
#define POLL_US        PS2_POLL_US
#define EDGE_US        250U           /* one clock edge; a PS/2 clock phase is 30..50 us */
#define INHIBIT_US     250U           /* clock held low before a request to send: >= 100 even at 2x speed */
#define START_US       20000U         /* device starts clocking a host frame (<= 15 ms) */
#define REPLY_US       30000U         /* device answers a command (<= 20 ms) */
#define GAP_US         3000U          /* between the bytes of one mouse packet */

#define CLK(dev)       (uint8_t)(1U << (2 * (dev)))
#define DAT(dev)       (uint8_t)(2U << (2 * (dev)))

static const uint8_t out_of[2] = { 0, 2 };      /* J2: A out, B in; J3: C out, D in */
static const uint8_t reg_of[4] = { GPIO_REG_A, GPIO_REG_B, GPIO_REG_C, GPIO_REG_D };
static unsigned out_port, in_port;
static uint8_t out;                              /* our copy of the output latch */
static bool resent;                              /* the last byte came from a Resend */

static inline void hold(uint8_t lines) { OUT(out &= (uint8_t)~lines); }
static inline void release(uint8_t lines) { OUT(out |= lines); }
/* The GPIO driver keeps its own copy of the latch, which OUT() goes past. Too slow for a frame
 * (about 40 us on a 10 MHz 68010), so it is told once the clock is held again. */
static void settle(void) { gpio_write_port(out_port, out); }

/* Wait until the masked input bits equal want; false after n reads. */
static bool wait_for(uint8_t mask, uint8_t want, uint32_t n)
{
    do {
        if ((IN() & mask) == want) return true;
    } while (--n);
    return false;
}

static void delay(uint32_t n)
{
    while (n--) (void)IN();
}

static bool odd_parity(unsigned v)                /* true if v has an odd number of ones */
{
    v ^= v >> 8; v ^= v >> 4; v ^= v >> 2; v ^= v >> 1;
    return v & 1;
}

void ps2_init(unsigned header)
{
    out_port = out_of[header & 1];
    in_port = out_port + 1;
#ifndef PS2_HOST_TEST
    in_reg = (volatile uint8_t *)(GPIO_CARD_BASE + reg_of[in_port]);
    out_reg = (volatile uint8_t *)(GPIO_CARD_BASE + reg_of[out_port]);
#else
    (void)reg_of;
#endif
    /* Latch first (both clocks low = inhibit, data released), then the direction. */
    out = (uint8_t)~(CLK(PS2_KBD) | CLK(PS2_MOUSE));
    uint32_t shift = 8 * out_port;
    uint32_t latch = (gpio_latch() & ~(0xFFUL << shift)) | (uint32_t)out << shift;
    uint8_t dir = (uint8_t)((gpio_dir() | 1U << out_port) & ~(1U << in_port));
    gpio_config(dir, latch);
}

/* Receive one frame. The clock is inhibited on entry and on exit; in between it is released
 * for up to `window` reads, waiting for a start bit.
 * Interrupts stay masked for the whole window: an interrupt while waiting for the start bit
 * would make the driver join a frame half way, possibly running on into the next one, and then
 * no Resend can tell which bytes the device considers delivered. */
static int rx(unsigned dev, uint32_t window)
{
    uint8_t c = CLK(dev), d = DAT(dev);
    uint8_t irq = mcDisableInterrupts();
    release(c);
    if (!wait_for(c, 0, window)) {
        hold(c);                                 /* a device that starts right now will abort and retry */
        mcEnableInterrupts(irq);
        settle();
        return PS2_NONE;
    }
    unsigned frame = 0, n = 0;
    for (;;) {                                   /* clock is low: data is valid */
        if (IN() & d) frame |= 1U << n;
        if (++n == 11) break;
        if (!wait_for(c, c, R(EDGE_US)) || !wait_for(c, 0, R(EDGE_US))) break;
    }
    wait_for(c, c, R(EDGE_US));                  /* let the last clock finish before inhibiting */
    hold(c);
    mcEnableInterrupts(irq);
    settle();
    /* Parity, start or stop wrong, or a clock missing: the device finished its frame (it only
     * aborts when the clock is held before the 11th pulse), so the byte is asked for again. */
    if (n != 11 || (frame & 1) || !(frame & 0x400) || !odd_parity(frame >> 1 & 0x1FF))
        return PS2_ERROR;
    return frame >> 1 & 0xFF;
}

int ps2_write(unsigned dev, uint8_t byte)
{
    uint8_t c = CLK(dev), d = DAT(dev);
    unsigned bits = byte | (odd_parity(byte) ? 0 : 0x100) | 0x200;   /* data, odd parity, stop */
    int r = PS2_NO_DEVICE;

    hold(c);
    delay(R(INHIBIT_US));
    uint8_t irq = mcDisableInterrupts();         /* the device samples bit 0 on its first rising edge */
    hold(d);                                     /* request to send = start bit */
    release(c);
    if (wait_for(c, 0, R(START_US))) {
        r = PS2_ERROR;
        unsigned i;
        for (i = 0; i < 10; i++, bits >>= 1) {   /* clock low: present bit i, device samples on the rise */
            if (bits & 1) release(d); else hold(d);
            if (!wait_for(c, c, R(EDGE_US))) break;
            if (i < 9 && !wait_for(c, 0, R(EDGE_US))) break;
        }
        /* Acknowledge: the device pulls DATA low for an 11th clock, then releases both. */
        if (i == 10 && wait_for(d, 0, R(EDGE_US)) && wait_for(c, 0, R(EDGE_US)) && wait_for(c | d, c | d, R(EDGE_US)))
            r = 0;
    }
    out |= d;
    hold(c);
    mcEnableInterrupts(irq);
    settle();
    return r;
}

/* rx() in windows of at most POLL_US, so interrupts get a look in between during long waits. */
static int rx_long(unsigned dev, uint32_t window)
{
    for (;;) {
        uint32_t n = window < R(POLL_US) ? window : R(POLL_US);
        int r = rx(dev, n);
        if (r != PS2_NONE || (window -= n) == 0) return r;
    }
}

/* rx_long() plus up to three Resend requests if the frame was damaged. */
static int rx_retry(unsigned dev, uint32_t window)
{
    resent = false;
    int r = rx_long(dev, window);
    for (unsigned k = 0; r == PS2_ERROR && k < 3; k++) {
        if (ps2_write(dev, 0xFE) != 0) continue;
        resent = true;
        r = rx_long(dev, R(REPLY_US));
        if (r == PS2_NONE) r = PS2_ERROR;
    }
    return r;
}

/* A keyboard may still send buffered scan codes before it answers a command. They are kept
 * here and handed out by ps2_poll() afterwards instead of being taken for the answer. */
static uint8_t stash[2][16], stash_n[2];

static int next(unsigned dev, uint32_t window)
{
    if (!stash_n[dev]) return rx_retry(dev, window);
    resent = false;
    int b = stash[dev][0];
    for (unsigned i = 1; i < stash_n[dev]; i++) stash[dev][i - 1] = stash[dev][i];
    stash_n[dev]--;
    return b;
}

int ps2_poll(unsigned dev) { return next(dev, R(POLL_US)); }

int ps2_wait(unsigned dev, unsigned ms) { return next(dev, (uint32_t)ms * PS2_READS_PER_MS + 1); }

/* Only for devices that are not streaming: a mouse movement byte can look like 0xFA. */
int ps2_command(unsigned dev, uint8_t cmd)
{
    int r = PS2_ERROR;
    for (unsigned k = 0; k < 3; k++) {
        r = ps2_write(dev, cmd);
        if (r == PS2_NO_DEVICE) return r;
        if (r != 0) continue;
        for (;;) {
            r = rx_retry(dev, R(REPLY_US));
            if (r < 0 || r == 0xFA || r == 0xFE || r == 0xFC || r == 0xEE || stash_n[dev] == sizeof stash[0]) break;
            stash[dev][stash_n[dev]++] = (uint8_t)r;
        }
        if (r != 0xFE) return r == PS2_NONE ? PS2_ERROR : r;
    }
    return r < 0 ? r : PS2_ERROR;
}

/* ---- keyboard: scan code set 2, US layout ------------------------------------------ */
static const char base[0x80] = {
    [0x0D] = '\t', [0x0E] = '`', [0x15] = 'q', [0x16] = '1', [0x1A] = 'z', [0x1B] = 's', [0x1C] = 'a',
    [0x1D] = 'w', [0x1E] = '2', [0x21] = 'c', [0x22] = 'x', [0x23] = 'd', [0x24] = 'e', [0x25] = '4',
    [0x26] = '3', [0x29] = ' ', [0x2A] = 'v', [0x2B] = 'f', [0x2C] = 't', [0x2D] = 'r', [0x2E] = '5',
    [0x31] = 'n', [0x32] = 'b', [0x33] = 'h', [0x34] = 'g', [0x35] = 'y', [0x36] = '6', [0x3A] = 'm',
    [0x3B] = 'j', [0x3C] = 'u', [0x3D] = '7', [0x3E] = '8', [0x41] = ',', [0x42] = 'k', [0x43] = 'i',
    [0x44] = 'o', [0x45] = '0', [0x46] = '9', [0x49] = '.', [0x4A] = '/', [0x4B] = 'l', [0x4C] = ';',
    [0x4D] = 'p', [0x4E] = '-', [0x52] = '\'', [0x54] = '[', [0x55] = '=', [0x5A] = '\r', [0x5B] = ']',
    [0x5D] = '\\', [0x66] = 8, [0x76] = 27,
    [0x69] = '1', [0x72] = '2', [0x7A] = '3', [0x6B] = '4', [0x73] = '5', [0x74] = '6', [0x6C] = '7',
    [0x75] = '8', [0x7D] = '9', [0x70] = '0', [0x71] = '.', [0x79] = '+', [0x7B] = '-', [0x7C] = '*',
};
static const char shifted[0x80] = {
    [0x0E] = '~', [0x16] = '!', [0x1E] = '@', [0x26] = '#', [0x25] = '$', [0x2E] = '%', [0x36] = '^',
    [0x3D] = '&', [0x3E] = '*', [0x46] = '(', [0x45] = ')', [0x4E] = '_', [0x55] = '+', [0x54] = '{',
    [0x5B] = '}', [0x5D] = '|', [0x4C] = ':', [0x52] = '"', [0x41] = '<', [0x49] = '>', [0x4A] = '?',
};
static const uint8_t fkey[12] = { 0x05, 0x06, 0x04, 0x0C, 0x03, 0x0B, 0x83, 0x0A, 0x01, 0x09, 0x78, 0x07 };
static const struct { uint8_t code; uint16_t key; } extended[] = {
    { 0x75, PS2_KEY_UP }, { 0x72, PS2_KEY_DOWN }, { 0x6B, PS2_KEY_LEFT }, { 0x74, PS2_KEY_RIGHT },
    { 0x6C, PS2_KEY_HOME }, { 0x69, PS2_KEY_END }, { 0x7D, PS2_KEY_PGUP }, { 0x7A, PS2_KEY_PGDN },
    { 0x70, PS2_KEY_INS }, { 0x71, PS2_KEY_DEL }, { 0x4A, '/' }, { 0x5A, '\r' },
};

enum { MOD_LSHIFT = 1, MOD_RSHIFT = 2, MOD_CTRL = 4, MOD_ALT = 8 };
static uint8_t mods, leds, skip;
static bool ext, brk;

static int set_leds(uint8_t v)
{
    int r = ps2_command(PS2_KBD, 0xED);
    if (r == 0xFA) r = ps2_command(PS2_KBD, v);
    if (r == 0xFA) { leds = v; return 0; }
    return r < 0 ? r : PS2_ERROR;
}

int ps2_kbd_init(void)
{
    mods = leds = skip = 0; ext = brk = false; stash_n[PS2_KBD] = 0;
    int r = ps2_command(PS2_KBD, 0xFF);
    if (r != 0xFA) return r < 0 ? r : PS2_ERROR;
    if (ps2_wait(PS2_KBD, 1500) != 0xAA) return PS2_ERROR;       /* basic assurance test passed */
    return set_leds(0);
}

uint8_t ps2_kbd_leds(void) { return leds; }

static int decode(uint8_t code, bool e, bool up)
{
    uint8_t bit = 0;
    if (code == 0x12 && !e) bit = MOD_LSHIFT;
    else if (code == 0x59 && !e) bit = MOD_RSHIFT;
    else if (code == 0x14) bit = MOD_CTRL;
    else if (code == 0x11) bit = MOD_ALT;
    else if (e && (code == 0x12 || code == 0x59)) return -1;       /* fake shifts around PrtSc etc. */
    if (bit) {
        if (up) mods &= (uint8_t)~bit; else mods |= bit;
        return -1;
    }
    if (up) return -1;
    if (code == 0x58 && !e) {                                      /* Caps Lock */
        set_leds(leds ^ 4);
        return -1;
    }
    if (e) {
        for (unsigned i = 0; i < sizeof extended / sizeof extended[0]; i++)
            if (extended[i].code == code) return extended[i].key;
        return -1;
    }
    for (unsigned i = 0; i < 12; i++)
        if (fkey[i] == code) return PS2_KEY_F(i + 1);
    if (code >= 0x80 || !base[code]) return -1;
    char ch = base[code];
    bool shift = mods & (MOD_LSHIFT | MOD_RSHIFT);
    if (ch >= 'a' && ch <= 'z') {
        if (mods & MOD_CTRL) return ch & 0x1F;
        return (shift != !!(leds & 4)) ? ch - 'a' + 'A' : ch;
    }
    return shift && shifted[code] ? shifted[code] : ch;
}

int ps2_kbd_getc(void)
{
    for (;;) {
        int b = ps2_poll(PS2_KBD);
        if (b < 0) return -1;
        if (skip) { skip--; continue; }                            /* rest of the Pause sequence */
        switch (b) {
        case 0xE1: skip = 7; continue;
        case 0xE0: ext = true; continue;
        case 0xF0: brk = true; continue;
        case 0x00: case 0xFF: case 0xAA: case 0xEE: case 0xFA: case 0xFE: continue;   /* overrun, echo, acks */
        }
        int key = decode((uint8_t)b, ext, brk);
        ext = brk = false;
        if (key >= 0) return key;
    }
}

/* ---- mouse -------------------------------------------------------------------------- */
static uint8_t pkt[3], idx;

int ps2_mouse_init(void)
{
    idx = 0; stash_n[PS2_MOUSE] = 0;
    int r = ps2_command(PS2_MOUSE, 0xFF);
    if (r != 0xFA) return r < 0 ? r : PS2_ERROR;
    if (ps2_wait(PS2_MOUSE, 1500) != 0xAA) return PS2_ERROR;
    if (ps2_wait(PS2_MOUSE, 100) != 0x00) return PS2_ERROR;       /* device ID: standard mouse */
    r = ps2_command(PS2_MOUSE, 0xF4);                              /* enable data reporting */
    return r == 0xFA ? 0 : r < 0 ? r : PS2_ERROR;
}

bool ps2_mouse_poll(ps2_mouse_t *m)
{
    for (;;) {
        int b = next(PS2_MOUSE, idx ? R(GAP_US) : R(POLL_US));
        if (resent) idx = 0;                     /* a Resend repeats the whole packet */
        if (b < 0) return false;
        if (idx == 0 && !(b & 0x08)) continue;   /* bit 3 of the first byte is always 1: resync */
        pkt[idx++] = (uint8_t)b;
        if (idx < 3) continue;
        idx = 0;
        m->buttons = pkt[0] & 7;
        m->dx = (int16_t)(pkt[1] - ((pkt[0] << 4) & 0x100));
        m->dy = (int16_t)(pkt[2] - ((pkt[0] << 3) & 0x100));
        return true;
    }
}
