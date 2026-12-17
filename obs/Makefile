CC ?= cc
CFLAGS ?= -O2
WARNFLAGS := -Wall -Wextra -Werror
CPPFLAGS += $(shell pkg-config --cflags libobs 2>/dev/null) -idirafter include
OBS_LIBS := $(shell pkg-config --libs libobs 2>/dev/null)

TARGET := obs-frameline.so
SOURCES := obs-frameline.c

.PHONY: all clean install-user

all: $(TARGET)

$(TARGET): $(SOURCES) Makefile
	$(CC) $(CPPFLAGS) $(CFLAGS) $(WARNFLAGS) -std=c11 -fPIC -pthread -shared -o $@ $(SOURCES) $(OBS_LIBS)

install-user: $(TARGET)
	dest="$${XDG_CONFIG_HOME:-$$HOME/.config}/obs-studio/plugins/obs-frameline/bin/64bit"; \
	mkdir -p "$$dest" && cp "$(TARGET)" "$$dest/"

clean:
	rm -f "$(TARGET)"
