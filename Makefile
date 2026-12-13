.DEFAULT_GOAL := build

CARGO ?= cargo
RELEASE_BINARY = $(or $(CARGO_TARGET_DIR),target)/release/kadr-app
HOST = $(shell uname -s)-$(shell uname -m)
LINUX_PACKAGES = rpm deb appimage bin
MEDIA_BUNDLE = $(or $(KADR_MEDIA_BUNDLE),$(CURDIR)/target/media-runtime)
MEDIA_LIBRARY = $(if $(filter Darwin-arm64,$(HOST)),libmpv.2.dylib,libmpv.so.2)

.PHONY: build release run check test fmt clippy version set-version packages linux-release media-runtime $(LINUX_PACKAGES) macos

build:
	$(CARGO) build --locked -p kadr-app

version:
	@python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["package"]["version"])'

ifneq ($(filter set-version,$(MAKECMDGOALS)),)
override VERSION := $(value VERSION)
export VERSION
endif

set-version:
	@python3 scripts/set-version.py "$$VERSION"

release: export TMPDIR := $(or $(TMPDIR),$(CURDIR)/target/build-tmp)
release:
	@mkdir -p -- "$$TMPDIR"
	$(CARGO) build --locked --release -p kadr-app

ifeq ($(HOST),Linux-x86_64)
packages: $(LINUX_PACKAGES)
else ifeq ($(HOST),Darwin-arm64)
packages: macos
else
packages:
	@echo "Packaging supports Linux x86_64 and Apple Silicon macOS" >&2; exit 1
endif

linux-release:
	@test "$(HOST)" = Linux-x86_64 || { echo "Expected a Linux x86_64 build host" >&2; exit 1; }
	$(MAKE) release

media-runtime:
	@test -s "$(MEDIA_BUNDLE)/lib/$(MEDIA_LIBRARY)" && test -s "$(MEDIA_BUNDLE)/notices/SOURCES.tsv" || \
		KADR_MEDIA_BUNDLE="$(MEDIA_BUNDLE)" bash scripts/build-media-runtime.sh

rpm deb bin: linux-release media-runtime
	bash scripts/package-linux.sh $@ --binary "$(RELEASE_BINARY)"

appimage: linux-release media-runtime
	scripts/package-$@.sh --binary "$(RELEASE_BINARY)"

macos: media-runtime
	@test "$(HOST)" = Darwin-arm64 || { echo "Expected an Apple Silicon macOS build host" >&2; exit 1; }
	MACOSX_DEPLOYMENT_TARGET=13.0 $(MAKE) release
	scripts/package-dmg.sh --binary "$(RELEASE_BINARY)"

run:
	@if test -f "$(MEDIA_BUNDLE)/lib/$(MEDIA_LIBRARY)"; then \
		export KADR_LIBMPV="$${KADR_LIBMPV:-$(MEDIA_BUNDLE)/lib/$(MEDIA_LIBRARY)}"; \
	fi; \
	KADR_PROFILE_DIR="$$PWD/.kadr-dev" $(CARGO) run --locked -p kadr-app

check:
	$(CARGO) check --locked --workspace --all-targets

test:
	$(CARGO) test --locked --workspace

fmt:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --locked --workspace --all-targets -- -D warnings
