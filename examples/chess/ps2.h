/*
 * PS/2 keyboard and mouse on the rosco_m68k GPIO card (r1) through the GPIO PS/2 adapter (r1).
 *
 * The adapter sits on one GPIO header. Its low port is an output: bit n = 0 pulls PS/2 line n
 * low through a 74HC07, 1 releases it. Its high port is an input that reads the lines back.
 *   header J2: out = port A ($F40001), in = port B ($F40003)
 *   header J3: out = port C ($F40007), in = port D ($F40009)
 *   bit 0 KBD CLK, 1 KBD DATA, 2 MOUSE CLK, 3 MOUSE DATA. The driver owns both ports of the header
 *   (it writes the whole output byte); bits 4..7 are not connected on the adapter.
 *
 * The GPIO card has no interrupt, so the protocol is bit-banged and the driver uses the PS/2
 * "inhibit" state: between calls both clocks are held low and the devices keep their data.
 * ps2_poll() releases one clock for a short window and receives a frame if one starts.
 * A frame with a parity or framing error is asked for again with Resend (0xFE).
 * CPU interrupts are masked while a clock is released: at most PS2_POLL_US (2 ms) plus one frame
 * (about 1 ms); longer waits are split into such windows with interrupts enabled in between.
 *
 * Timing is counted in reads of the input port. PS2_READS_PER_MS is how many of the driver's
 * polling-loop iterations fit in a millisecond; the default suits a 10 MHz 68010 and anything
 * within a factor of two of it (the host test checks 0.5x..2x).
 */
#ifndef ROSCO_PS2_H
#define ROSCO_PS2_H

#include <stdbool.h>
#include <stdint.h>

#ifndef PS2_READS_PER_MS
#define PS2_READS_PER_MS 250
#endif

#define PS2_ON_J2      0   /* ports A (out) / B (in) */
#define PS2_ON_J3      1   /* ports C (out) / D (in) */

#define PS2_KBD        0
#define PS2_MOUSE      1

#define PS2_NONE      (-1) /* nothing arrived in the window */
#define PS2_ERROR     (-2) /* a frame arrived but could not be read, even after Resend */
#define PS2_NO_DEVICE (-3) /* the device never clocked */

/* Take over the two ports of a header; both devices start inhibited. Other ports keep their
 * direction and latch. */
void ps2_init(unsigned header);

/* ---- byte level ---------------------------------------------------------------------- */
int ps2_poll(unsigned dev);                         /* one byte or PS2_NONE / PS2_ERROR */
int ps2_wait(unsigned dev, unsigned ms);            /* like ps2_poll, but waits up to ms */
int ps2_write(unsigned dev, uint8_t byte);          /* one frame to the device; 0 = device acked the frame */
/* Command byte, retried on Resend; returns the response (0xFA acknowledge) or a negative code. */
int ps2_command(unsigned dev, uint8_t cmd);

/* ---- keyboard ------------------------------------------------------------------------ */
#define PS2_KEY_UP     0x101
#define PS2_KEY_DOWN   0x102
#define PS2_KEY_LEFT   0x103
#define PS2_KEY_RIGHT  0x104
#define PS2_KEY_HOME   0x105
#define PS2_KEY_END    0x106
#define PS2_KEY_PGUP   0x107
#define PS2_KEY_PGDN   0x108
#define PS2_KEY_INS    0x109
#define PS2_KEY_DEL    0x10A
#define PS2_KEY_F(n)   (0x110 + (n))                  /* F1..F12 */

/* Reset the keyboard (up to about a second) and switch its LEDs off. 0 = passed its self-test. */
int ps2_kbd_init(void);
/* One key press: ASCII (Enter = '\r', Backspace = 8, Esc = 27, Ctrl+letter = 1..26), a PS2_KEY_*
 * code, or -1 if no key. Handles Shift, Ctrl, Caps Lock (with its LED) and the E0/E1 prefixes. */
int ps2_kbd_getc(void);
uint8_t ps2_kbd_leds(void);                         /* b0 Scroll, b1 Num, b2 Caps */

/* ---- mouse --------------------------------------------------------------------------- */
typedef struct {
    int16_t dx, dy;                                  /* dy > 0 = away from the user */
    uint8_t buttons;                                 /* b0 left, b1 right, b2 middle */
} ps2_mouse_t;

/* Reset the mouse and enable streaming. 0 = OK. */
int ps2_mouse_init(void);
/* true once a whole 3-byte packet is in; call it often, each call reads at most one byte. */
bool ps2_mouse_poll(ps2_mouse_t *m);

#endif
