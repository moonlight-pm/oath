# keyring: Oath's minimal Freedesktop Secret Service (org.freedesktop.secrets)
# daemon and CLI. MIT License.

PREFIX ?= /usr/local
PKG_CONFIG ?= pkg-config
BUILD ?= build
PKGS = gio-2.0 gio-unix-2.0 glib-2.0 libcrypto

CFLAGS ?= -O2
override CFLAGS += -std=c11 -D_POSIX_C_SOURCE=200809L -Wall -Wextra -Werror
override CFLAGS += $(shell $(PKG_CONFIG) --cflags $(PKGS))
override LDLIBS += $(shell $(PKG_CONFIG) --libs $(PKGS))

SRCS = src/crypto.c src/store.c src/daemon.c src/cli.c
OBJS = $(patsubst src/%.c,$(BUILD)/%.o,$(SRCS))

all: $(BUILD)/keyring

$(BUILD)/keyring: $(OBJS)
	$(CC) $(LDFLAGS) -o $@ $^ $(LDLIBS)

$(BUILD)/%.o: src/%.c src/keyring.h | $(BUILD)
	$(CC) $(CFLAGS) -c -o $@ $<

$(BUILD):
	mkdir -p $(BUILD)

install: $(BUILD)/keyring
	install -Dm755 $(BUILD)/keyring $(DESTDIR)$(PREFIX)/bin/keyring

test: $(BUILD)/keyring
	sh test/smoke.sh $(BUILD)/keyring

clean:
	rm -rf $(BUILD)

.PHONY: all install test clean
