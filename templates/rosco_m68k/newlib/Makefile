# rosco_m68k program, built against newlib.
#
# newlib and its rosco_m68k support are part of the m68k-elf-rosco toolchain:
# m68k-elf-rosco-gcc links the startup code, the C library and the linker
# script by itself, so this project carries no libraries of its own.

# The binary follows the directory name, which is where `rosco` looks for it.
PROGRAM_BASENAME ?= $(notdir $(CURDIR))

CPU ?= 68000

CC := m68k-elf-rosco-gcc
CXX := m68k-elf-rosco-g++
OBJCOPY := m68k-elf-rosco-objcopy
SIZE := m68k-elf-rosco-size
VASM := vasmm68k_mot

# The board's registers and firmware tables sit at low fixed addresses, which
# GCC would otherwise take for null pointer mistakes.
FLAGS := -mcpu=$(CPU) -O2 -g -Wall -Wextra --param=min-pagesize=0 \
         -ffunction-sections -fdata-sections -MMD -MP
CFLAGS := -std=gnu11 $(FLAGS)
# The toolchain has a C++ compiler but no C++ library: use <stdio.h> rather
# than <cstdio>, and there is no new or delete unless you write them. Linking
# with g++ would only go looking for the library that is not there.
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

ELF := $(PROGRAM_BASENAME).elf
BINARY := $(PROGRAM_BASENAME).bin
MAP := $(PROGRAM_BASENAME).map

all: $(BINARY)

$(BINARY): $(ELF)
	$(OBJCOPY) -O binary $< $@

$(ELF): $(OBJECTS)
	$(CC) $(LDFLAGS) -Wl,-Map=$(MAP) -o $@ $^ $(EXTRA_LIBS) -lm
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
