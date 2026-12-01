PREFIX ?= $(HOME)/.local
BINDIR ?= $(PREFIX)/bin

.PHONY: build install

build:
	cargo build --release --locked

install: build
	install -d "$(DESTDIR)$(BINDIR)"
	install -m 755 target/release/yaan "$(DESTDIR)$(BINDIR)/yaan"
