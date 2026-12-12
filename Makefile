# `make` is the whole build: export the schema, generate the UI's TypeScript types from it,
# build the UI, then build the release binary with the UI embedded.
#
# Needs the pinned Rust toolchain and Node 24 (ui/.nvmrc). The first run downloads the UI's
# packages with `npm ci`.

.NOTPARALLEL:
.PHONY: all schema types ui ui-lint ui-typecheck check-types smoke

TARGET_DIR ?= $(or $(CARGO_TARGET_DIR),target)
SCHEMA := $(abspath $(TARGET_DIR))/arch-schema.json
TYPES := ui/src/types/arch.ts
DEPS := ui/node_modules/.package-lock.json
BANNER := /* Generated from the arch-lens schema by `make types`. Do not edit. */
JSON2TS := cd ui && npx --no-install json2ts "$(SCHEMA)" --bannerComment '$(BANNER)'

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
	rm -f "$(SCHEMA).ts"

ui: types
	cd ui && npm run build

ui-lint: $(DEPS)
	cd ui && npm run lint

ui-typecheck: $(DEPS)
	cd ui && npm run typecheck

# Fails when the committed types no longer match the schema.
check-types: schema $(DEPS)
	$(JSON2TS) > "$(SCHEMA).check.ts"
	@if cmp -s "$(SCHEMA).check.ts" $(TYPES); then \
		rm -f "$(SCHEMA).check.ts"; echo "$(TYPES) matches the schema"; \
	else \
		rm -f "$(SCHEMA).check.ts"; echo "$(TYPES) is out of date: run make types"; exit 1; \
	fi

# Runs the release binary with ui/dist moved away. Builds nothing, so it can check a binary
# built any way.
smoke:
	TARGET_DIR="$(TARGET_DIR)" scripts/ui-smoke.sh "$(TARGET_DIR)/release/arch-lens"
