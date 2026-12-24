# rosco_m68k program, built against newlib.
#
# newlib and its rosco_m68k support are part of the toolchain, whether that is
# the solderdemon_m68k SDK or the older rosco-m68k-toolchain:
# m68k-elf-rosco-gcc links the startup code, the C library and the linker
# script by itself, so this project carries no libraries of its own.

# The binary follows the directory name, which is where `rosco` looks for it.
PROGRAM_BASENAME ?= $(notdir $(CURDIR))

CPU ?= 68000

CC := m68k-elf-rosco-gcc
CXX := m68k-elf-rosco-g++
OBJCOPY := m68k-elf-rosco-objcopy
SIZE := m68k-elf-rosco-size
# Only called when there are .asm sources; the SDK does not include it.
VASM := vasmm68k_mot

# The board's registers and firmware tables sit at low fixed addresses, which
# GCC would otherwise take for null pointer mistakes.
FLAGS := -mcpu=$(CPU) -O2 -g -Wall -Wextra --param=min-pagesize=0 \
         -ffunction-sections -fdata-sections -MMD -MP
# ps2.c looks for <machine.h> among the system headers
CFLAGS := -std=gnu11 -I. $(FLAGS)
# The solderdemon_m68k SDK has the C++ standard library. The older toolchain
# has only the compiler: there, use <stdio.h> rather than <cstdio>, and write
# new and delete yourself. Exceptions and RTTI are off to keep the binary
# small; with the SDK, dropping the two flags turns them on.
CXXFLAGS := -std=gnu++20 -fno-exceptions -fno-rtti $(FLAGS)
VASMFLAGS := -Felf -m$(CPU) -quiet
# There is no MMU to align pages for, so small ones keep the binary small.
LDFLAGS := -mcpu=$(CPU) -Wl,--gc-sections \
           -Wl,-z,max-page-size=16 -Wl,-z,common-page-size=16

# Any other libraries to link. The maths one is always there: it costs nothing
# until something in it is called.
EXTRA_LIBS ?=

CSOURCES := $(wildcard *.c)
CXXSOURCES := $(wildcard *.cpp)
ASMSOURCES := $(wildcard *.asm)
OBJECTS := $(CSOURCES:.c=.o) $(CXXSOURCES:.cpp=.o) $(ASMSOURCES:.asm=.o)

# C++ programs link with g++, which adds the C++ library - unless there is none,
# in which case GCC answers with the bare name it was asked for and gcc links.
LINK := $(CC)
ifneq ($(CXXSOURCES),)
ifneq ($(filter-out libstdc++.a,$(shell $(CXX) -print-file-name=libstdc++.a)),)
LINK := $(CXX)
endif
endif

ELF := $(PROGRAM_BASENAME).elf
BINARY := $(PROGRAM_BASENAME).bin
MAP := $(PROGRAM_BASENAME).map

all: $(BINARY)

$(BINARY): $(ELF)
	$(OBJCOPY) -O binary $< $@

$(ELF): $(OBJECTS)
	$(LINK) $(LDFLAGS) -Wl,-Map=$(MAP) -o $@ $^ $(EXTRA_LIBS) -lm
	$(SIZE) $@

$(OBJECTS): Makefile

%.o: %.c
	$(CC) $(CFLAGS) -c -o $@ $<

%.o: %.cpp
	$(CXX) $(CXXFLAGS) -c -o $@ $<

%.o: %.asm
	$(VASM) $(VASMFLAGS) -o $@ $<

clean:
	$(RM) $(OBJECTS) $(OBJECTS:.o=.d) $(ELF) $(BINARY) $(MAP)

-include $(OBJECTS:.o=.d)

.PHONY: all clean
