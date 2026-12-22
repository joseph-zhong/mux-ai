PREFIX ?= $(HOME)/.local
INSTALL_DIR ?= $(PREFIX)/bin
BIN := muxai
TARGET := target/release/$(BIN)

.PHONY: help build install uninstall test lint check clean

help:
	@echo "Targets:"
	@echo "  make build      Build release binary ($(TARGET))"
	@echo "  make install    Build release binary and install to $(INSTALL_DIR)/$(BIN)"
	@echo "  make uninstall  Remove $(INSTALL_DIR)/$(BIN)"
	@echo "  make test       Run unit tests (cargo test --locked)"
	@echo "  make lint       Run rustfmt and clippy checks"
	@echo "  make check      Run lint and test"
	@echo "  make clean      Remove build artifacts"

build:
	cargo build --release --locked

install: build
	@mkdir -p "$(INSTALL_DIR)"
	@dest_dir="$$(cd "$(INSTALL_DIR)" && pwd -P)"; \
	dest="$$dest_dir/$(BIN)"; \
	staged="$$dest_dir/.$(BIN).tmp.$$$$"; \
	trap 'rm -f "$$staged"' EXIT; \
	cp "$(TARGET)" "$$staged"; \
	chmod 755 "$$staged"; \
	if [ "$$(uname -s)" = "Darwin" ]; then \
		xattr -d com.apple.quarantine "$$staged" 2>/dev/null || true; \
	fi; \
	mv -f "$$staged" "$$dest"; \
	trap - EXIT; \
	echo "installed $$("$$dest" --version) to $$dest"; \
	old_ifs="$$IFS"; IFS=:; seen_target=0; seen_paths=""; \
	for dir in $$PATH; do \
		[ -n "$$dir" ] || dir="."; \
		cand="$$dir/$(BIN)"; \
		[ -f "$$cand" ] && [ -x "$$cand" ] || continue; \
		cand_dir="$$(cd "$$dir" 2>/dev/null && pwd -P || printf '%s' "$$dir")"; \
		cand_canon="$$cand_dir/$(BIN)"; \
		if [ "$$cand_canon" = "$$dest" ]; then \
			seen_target=1; \
			continue; \
		fi; \
		case ":$$seen_paths:" in *":$$cand_canon:"*) continue ;; esac; \
		seen_paths="$$seen_paths:$$cand_canon"; \
		if [ "$$seen_target" -eq 0 ]; then \
			echo "warning: $$cand appears earlier on PATH and shadows $$dest" >&2; \
		else \
			echo "warning: another $(BIN) exists on PATH at $$cand (remove duplicates to avoid version drift)" >&2; \
		fi; \
	done; \
	IFS="$$old_ifs"; \
	case ":$$PATH:" in \
		*":$(INSTALL_DIR):"*|*":$$dest_dir:"*) ;; \
		*) echo "note: $$dest_dir is not on your PATH. Add this to your shell profile:"; \
		   echo "  export PATH=\"$$dest_dir:\$$PATH\"" ;; \
	esac; \
	echo "restart any open muxai dashboards (q then muxai) to use the updated binary"

uninstall:
	rm -f "$(INSTALL_DIR)/$(BIN)"

test:
	cargo test --locked

lint:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings

check: lint test

clean:
	cargo clean
