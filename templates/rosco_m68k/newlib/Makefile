# rosco_m68k program.
#
# Every .c, .cpp, .S and .asm file in this directory is built into
# <directory>.bin, with "_" for spaces and brackets. The toolchain brings the
# startup code and the C library.
#
#   make            build the program
#   make DEBUG=1    build/debug/<program>.elf, which `rosco debug` uses
#   make clean      delete everything that was built
#
# With the solderdemon_m68k SDK there are also `make ide`, `make disasm` and
# `make symbols`, and `make` writes compile_commands.json, so an editor with
# clangd can jump into the SDK and the C library.

SRCS     ?= $(wildcard *.c *.cpp *.S *.asm)
CPU      ?= 68000
CPPFLAGS := # -DDEBUG -Iinclude
CFLAGS   := -O2 -g -Wall -Wextra
# Exceptions and RTTI are off to keep the binary small.
CXXFLAGS := -std=gnu++20 -O2 -g -Wall -Wextra -fno-exceptions -fno-rtti
LDFLAGS  := -Wl,--gc-sections
LDLIBS   := # more libraries; -lm is always there

CC  := m68k-elf-rosco-gcc
CXX := m68k-elf-rosco-g++

# The SDK has the build rules. Older toolchains do not know --print-sdk.
SDK_RULES := $(wildcard $(shell $(CC) --print-sdk 2>/dev/null)/mk/program.mk)

ifneq ($(SDK_RULES),)
include $(SDK_RULES)
else

# The same for toolchains without the SDK, such as the rosco_m68k Docker image.
DIR_NAME := $(shell basename "$(CURDIR)" | tr " ()'&;" ______)
PROGRAM ?= $(or $(PROGRAM_BASENAME),$(DIR_NAME))
# Apart from the SDK's objects: the two compilers' cannot be linked together.
BUILD := build/no-sdk
ifeq ($(DEBUG),1)
BUILD := $(BUILD)/debug
PROGRAM := build/debug/$(notdir $(PROGRAM))
CFLAGS += -O0
CXXFLAGS += -O0
endif
OBJS := $(patsubst %,$(BUILD)/%.o,$(basename $(SRCS)))

# The board's registers and firmware tables sit at low fixed addresses, which
# GCC would otherwise take for null pointer mistakes.
BASE := -mcpu=$(CPU) --param=min-pagesize=0 -ffunction-sections -fdata-sections -MMD -MP
# There is no MMU to align pages for, so small ones keep the binary small.
PAGES := -Wl,-z,max-page-size=16 -Wl,-z,common-page-size=16

# C++ programs link with g++, which adds the C++ library - unless there is none,
# in which case GCC answers with the bare name it was asked for and gcc links.
# Without it, use <stdio.h> rather than <cstdio>, and write new and delete
# yourself.
LINK := $(CC)
ifneq ($(filter %.cpp,$(SRCS)),)
ifneq ($(filter-out libstdc++.a,$(shell $(CXX) -print-file-name=libstdc++.a)),)
LINK := $(CXX)
endif
endif

all: $(PROGRAM).bin

$(PROGRAM).bin: $(PROGRAM).elf
	m68k-elf-rosco-objcopy -O binary $< $@

$(PROGRAM).elf: $(OBJS)
	@mkdir -p $(@D)
	$(LINK) -mcpu=$(CPU) $(LDFLAGS) $(PAGES) -Wl,-Map=$(BUILD)/$(notdir $(PROGRAM)).map -o $@ $^ $(LDLIBS) -lm
	m68k-elf-rosco-size $@

$(BUILD)/%.o: %.c Makefile
	@mkdir -p $(@D)
	$(CC) $(BASE) $(CPPFLAGS) $(CFLAGS) -c -o $@ $<

$(BUILD)/%.o: %.cpp Makefile
	@mkdir -p $(@D)
	$(CXX) $(BASE) $(CPPFLAGS) $(CXXFLAGS) -c -o $@ $<

$(BUILD)/%.o: %.S Makefile
	@mkdir -p $(@D)
	$(CC) $(BASE) $(CPPFLAGS) -g -c -o $@ $<

clean:
	$(RM) -r build $(PROGRAM).elf $(PROGRAM).bin

-include $(OBJS:.o=.d)

.PHONY: all clean

endif

# vasm is a separate program, which only .asm sources need.
$(BUILD)/%.o: %.asm Makefile
	@mkdir -p $(@D)
	vasmm68k_mot -Felf -m$(CPU) -quiet -o $@ $<
