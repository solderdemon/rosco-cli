/* The two calls ps2.c needs from rosco_m68k's own library, which newlib does not have. */
#ifndef MACHINE_H
#define MACHINE_H

#include <stdint.h>

/* Returns the interrupt level to give back to mcEnableInterrupts. */
static inline uint8_t mcDisableInterrupts(void)
{
    uint16_t sr;
    __asm__ volatile("move.w %%sr,%0\n\tori.w #0x0700,%%sr" : "=d"(sr) : : "cc", "memory");
    return (sr >> 8) & 7;
}

static inline void mcEnableInterrupts(uint8_t level)
{
    uint16_t sr;
    __asm__ volatile("move.w %%sr,%0" : "=d"(sr));
    sr = (sr & 0xF8FF) | (uint16_t)((level & 7) << 8);
    __asm__ volatile("move.w %0,%%sr" : : "d"(sr) : "cc", "memory");
}

#endif
