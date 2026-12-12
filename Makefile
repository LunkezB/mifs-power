PREFIX ?= /usr/local
BINDIR ?= $(PREFIX)/bin
SYSCONFDIR ?= /etc
DATADIR ?= /usr/share
UNITDIR ?= /etc/systemd/system
USER_UNITDIR ?= /etc/systemd/user
HWDBDIR ?= /etc/udev/hwdb.d
DBUS_DIR ?= /etc/dbus-1/system.d
POLKIT_DIR ?= $(DATADIR)/polkit-1/actions
DESTDIR ?=
PURGE ?= 0

CARGO ?= cargo
CARGO_FLAGS ?= --release

# Safe literal replacement of /usr/local/bin using ENVIRON["BINDIR"] (no sed/shell metacharacter issues)
RENDER_SERVICE = BINDIR="$(BINDIR)" awk '{ s = $$0; out = ""; needle = "/usr/local/bin"; repl = ENVIRON["BINDIR"]; while ((i = index(s, needle)) > 0) { out = out substr(s, 1, i - 1) repl; s = substr(s, i + length(needle)); } print out s; }'

.PHONY: all build test check fmt clippy install uninstall clean

all: build

build:
	$(CARGO) build $(CARGO_FLAGS)

test:
	$(CARGO) test

fmt:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

check: fmt clippy test

install:
	install -Dm755 target/release/mifs-powerd "$(DESTDIR)$(BINDIR)/mifs-powerd"
	install -Dm755 target/release/mifs-powerctl "$(DESTDIR)$(BINDIR)/mifs-powerctl"
	install -Dm755 target/release/mifs-power-agent "$(DESTDIR)$(BINDIR)/mifs-power-agent"
	install -Dm644 data/90-mifs-power-fnk.hwdb "$(DESTDIR)$(HWDBDIR)/90-mifs-power-fnk.hwdb"
	install -Dm644 data/org.mifspower.Daemon.conf "$(DESTDIR)$(DBUS_DIR)/org.mifspower.Daemon.conf"
	install -Dm644 data/org.mifspower.policy "$(DESTDIR)$(POLKIT_DIR)/org.mifspower.policy"
	install -d "$(DESTDIR)$(UNITDIR)" "$(DESTDIR)$(USER_UNITDIR)" "$(DESTDIR)$(SYSCONFDIR)/mifs-power"
	$(RENDER_SERVICE) data/mifs-powerd.service > "$(DESTDIR)$(UNITDIR)/mifs-powerd.service"
	chmod 644 "$(DESTDIR)$(UNITDIR)/mifs-powerd.service"
	$(RENDER_SERVICE) data/mifs-power-agent.service > "$(DESTDIR)$(USER_UNITDIR)/mifs-power-agent.service"
	chmod 644 "$(DESTDIR)$(USER_UNITDIR)/mifs-power-agent.service"
	@if [ ! -e "$(DESTDIR)$(SYSCONFDIR)/mifs-power/config.toml" ]; then \
		install -Dm644 data/config.toml "$(DESTDIR)$(SYSCONFDIR)/mifs-power/config.toml"; \
	else \
		echo "Preserving existing $(DESTDIR)$(SYSCONFDIR)/mifs-power/config.toml"; \
	fi

uninstall:
	rm -f "$(DESTDIR)$(BINDIR)/mifs-powerd"
	rm -f "$(DESTDIR)$(BINDIR)/mifs-powerctl"
	rm -f "$(DESTDIR)$(BINDIR)/mifs-power-agent"
	rm -f "$(DESTDIR)$(HWDBDIR)/90-mifs-power-fnk.hwdb"
	rm -f "$(DESTDIR)$(DBUS_DIR)/org.mifspower.Daemon.conf"
	rm -f "$(DESTDIR)$(POLKIT_DIR)/org.mifspower.policy"
	rm -f "$(DESTDIR)$(UNITDIR)/mifs-powerd.service"
	rm -f "$(DESTDIR)$(USER_UNITDIR)/mifs-power-agent.service"
	@if [ "$(PURGE)" = "1" ]; then \
		rm -rf "$(DESTDIR)$(SYSCONFDIR)/mifs-power"; \
	else \
		echo "Config preserved at $(DESTDIR)$(SYSCONFDIR)/mifs-power/config.toml (pass PURGE=1 to remove)"; \
	fi

clean:
	$(CARGO) clean
