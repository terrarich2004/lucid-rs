BIN_DIR ?= $(HOME)/.local/bin
BIN_NAME ?= lucid-rs
export CARGO_BUILD_JOBS ?= 8

.PHONY: all check fmt test clippy build build-release install bench pgo-build clean-staging

all: check build

fmt:
	cargo fmt --all -- --check

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

test:
	cargo test --workspace

check: fmt clippy test

build:
	cargo build --profile release-fast --bin $(BIN_NAME)

build-release:
	cargo build --release --bin $(BIN_NAME)

install: build-release
	install -d "$(BIN_DIR)"
	install -m 0755 target/release/$(BIN_NAME) "$(BIN_DIR)/$(BIN_NAME).new"
	mv -f "$(BIN_DIR)/$(BIN_NAME).new" "$(BIN_DIR)/$(BIN_NAME)"


bench:
	./benches/bench.sh

clean-staging:
	rm -rf staging/ra-verify/*/rust/.app-record
	@if [ "$${PURGE:-0}" = "1" ]; then \
		find staging/ra-verify -name '*.log' -type f -delete; \
	else \
		find staging/ra-verify -path '*/app-cases' -prune -o -name '*.log' -type f -exec rm -f {} +; \
	fi

pgo-build:
	@command -v cargo-pgo >/dev/null 2>&1 || { echo "cargo-pgo is not installed (run system-tuning script first)" >&2; exit 1; }
	@PROFDATA="$$(command -v llvm-profdata 2>/dev/null || find "$$(rustc --print sysroot)" -name llvm-profdata -type f 2>/dev/null | head -n1)"; \
	[ -n "$$PROFDATA" ] || { echo "llvm-profdata not found: run 'rustup component add llvm-tools'" >&2; exit 1; }
	rm -rf "target/pgo-profiles/$(BIN_NAME)"
	mkdir -p "target/pgo-profiles/$(BIN_NAME)"
	RUSTFLAGS="-C target-cpu=native -C link-arg=-fuse-ld=mold -C profile-generate=$(CURDIR)/target/pgo-profiles/$(BIN_NAME)" \
		cargo build --release --bin $(BIN_NAME)
	@BIN="target/release/$(BIN_NAME)"; \
	export LLVM_PROFILE_FILE="$(CURDIR)/target/pgo-profiles/$(BIN_NAME)/$(BIN_NAME)_%m_%p.profraw"; \
	if [ "$(BIN_NAME)" = "lucid-rs" ]; then \
		"$$BIN" resolve-icons Papirus firefox code discord steam >/dev/null || true; \
		"$$BIN" resolve-icons FairyWren_Dark firefox code discord steam >/dev/null || true; \
		"$$BIN" envtool-probe >/dev/null || true; \
		"$$BIN" envtool-icons >/dev/null || true; \
		"$$BIN" app-scan >/dev/null || true; \
		"$$BIN" sys-poll >/dev/null || true; \
		"$$BIN" storage volumes >/dev/null || true; \
		"$$BIN" audio-snapshot >/dev/null || true; \
		"$$BIN" netinfo >/dev/null || true; \
		if [ "$${LUCID_BENCH_MUTATE:-0}" = "1" ]; then \
			"$$BIN" render-templates --again >/dev/null || true; \
		fi; \
		TMP_LENS=$$(mktemp -d); \
		find "$$HOME/Pictures" -maxdepth 3 -type f -name '*.png' 2>/dev/null | head -n 30 | \
			python3 -c 'import json,os,sys; print(json.dumps([{"path":p.strip(),"mtime":int(os.stat(p.strip()).st_mtime)} for p in sys.stdin if p.strip()]))' | \
			"$$BIN" lens-thumbs --thumb-root "$$TMP_LENS" >/dev/null || true; \
		rm -rf "$$TMP_LENS"; \
	else \
		"$$BIN" --help >/dev/null || true; \
	fi
	@PROFDATA="$$(command -v llvm-profdata 2>/dev/null || find "$$(rustc --print sysroot)" -name llvm-profdata -type f 2>/dev/null | head -n1)"; \
	"$$PROFDATA" merge -o "target/pgo-profiles/$(BIN_NAME)/merged.profdata" "target/pgo-profiles/$(BIN_NAME)"/*.profraw && \
	RUSTFLAGS="-C target-cpu=native -C link-arg=-fuse-ld=mold -C profile-use=$(CURDIR)/target/pgo-profiles/$(BIN_NAME)/merged.profdata" \
		cargo build --release --bin $(BIN_NAME)
	install -d "$(BIN_DIR)"
	install -m 0755 target/release/$(BIN_NAME) "$(BIN_DIR)/$(BIN_NAME).new"
	mv -f "$(BIN_DIR)/$(BIN_NAME).new" "$(BIN_DIR)/$(BIN_NAME)"
