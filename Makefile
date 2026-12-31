# `make` is the whole build: export the schema, generate the UI's TypeScript types from it,
# build the UI, then build the release binary with the UI embedded.
#
# Needs the pinned Rust toolchain and Node 24 (ui/.nvmrc). The first run downloads the UI's
# packages with `npm ci`.
#
# The checks CI runs are targets here too (fmt-check, clippy, build, test, msrv, check-docs, and
# the UI ones below), so a local run and CI run the same commands.

.NOTPARALLEL:
.PHONY: all schema types ui ui-lint ui-typecheck check-types smoke fmt-check clippy build test test-watch-limit msrv check-docs

TARGET_DIR ?= $(or $(CARGO_TARGET_DIR),target)
SCHEMA := $(abspath $(TARGET_DIR))/arch-schema.json
TYPES := ui/src/types/arch.ts
DEPS := ui/node_modules/.package-lock.json
BANNER := /* Generated from the arch-lens schema by `make types`. Do not edit. */
# json2ts reads a copy of the schema with each `$ref` that has siblings moved into `allOf`, so
# named types stay named (see ui/scripts/schema-for-types.mjs).
SCHEMA_FOR_TYPES := $(SCHEMA:.json=.for-types.json)
JSON2TS := cd ui && node scripts/schema-for-types.mjs "$(SCHEMA)" "$(SCHEMA_FOR_TYPES)" \
	&& npx --no-install json2ts "$(SCHEMA_FOR_TYPES)" --bannerComment '$(BANNER)'

all: ui
	ARCH_LENS_REQUIRE_UI=1 cargo build --release -p arch-cli --locked

# Always runs: the schema follows the Rust types, which make cannot see.
schema:
	cargo run -q -p arch-cli --locked -- schema --out "$(SCHEMA)"

$(DEPS): ui/package-lock.json
	cd ui && npm ci --no-audit --no-fund

# Rewrites the types file only when it changes, so its timestamp means something.
types: schema $(DEPS)
	$(JSON2TS) > "$(SCHEMA).ts"
	cmp -s "$(SCHEMA).ts" $(TYPES) || cp "$(SCHEMA).ts" $(TYPES)
	rm -f "$(SCHEMA).ts" "$(SCHEMA_FOR_TYPES)"

ui: types
	cd ui && npm run build

ui-lint: $(DEPS)
	cd ui && npm run lint

ui-typecheck: $(DEPS)
	cd ui && npm run typecheck

# Fails when the committed types no longer match the schema.
check-types: schema $(DEPS)
	$(JSON2TS) > "$(SCHEMA).check.ts"
	rm -f "$(SCHEMA_FOR_TYPES)"
	@if cmp -s "$(SCHEMA).check.ts" $(TYPES); then \
		rm -f "$(SCHEMA).check.ts"; echo "$(TYPES) matches the schema"; \
	else \
		rm -f "$(SCHEMA).check.ts"; echo "$(TYPES) is out of date: run make types"; exit 1; \
	fi

# Runs the release binary with ui/dist moved away. Builds nothing, so it can check a binary
# built any way.
smoke:
	TARGET_DIR="$(TARGET_DIR)" scripts/ui-smoke.sh "$(TARGET_DIR)/release/arch-lens"

fmt-check:
	cargo fmt --all --check

clippy:
	cargo clippy --workspace --all-targets --locked -- -D warnings

build:
	cargo build --workspace --all-targets --locked

test:
	cargo test --workspace --locked

# What the watcher does when Linux allows too few watched folders. Lower the limit first, which is
# for the whole machine: `sudo sysctl -w fs.inotify.max_user_watches=128`.
test-watch-limit:
	cargo test -p arch-cli --test watch_limit --locked -- --ignored --nocapture

# The oldest Rust the workspace supports (`rust-version` in Cargo.toml). Needs that toolchain:
# `rustup toolchain install 1.95 --profile minimal`.
msrv:
	RUSTUP_TOOLCHAIN=1.95 cargo check --workspace --all-targets --locked

# Every Markdown file at the root and under docs/ names no tracker keys, and its relative links
# resolve. Git-ignored *.local.md notes are skipped. grep exits 1 when nothing matches; a match
# (0) or an error (2) fails. The knowledge-base comparison script's tests run here too.
check-docs:
	grep -rnE --exclude='*.local.md' '\bARCH-[0-9]+\b' docs ./*.md; [ $$? -eq 1 ]
	python3 scripts/check-doc-links.py
	python3 scripts/test_kb_compare.py
