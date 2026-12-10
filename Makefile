.DEFAULT_GOAL := build

CARGO ?= cargo
RELEASE_BINARY = $(or $(CARGO_TARGET_DIR),target)/release/kadr-app
HOST = $(shell uname -s)-$(shell uname -m)
LINUX_PACKAGES = rpm deb appimage bin

.PHONY: build release run check test fmt clippy packages linux-release $(LINUX_PACKAGES) macos

build:
	$(CARGO) build --locked -p kadr-app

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

rpm deb bin: linux-release
	bash scripts/package-linux.sh $@ --binary "$(RELEASE_BINARY)"

appimage: linux-release
	scripts/package-$@.sh --binary "$(RELEASE_BINARY)"

macos:
	@test "$(HOST)" = Darwin-arm64 || { echo "Expected an Apple Silicon macOS build host" >&2; exit 1; }
	MACOSX_DEPLOYMENT_TARGET=13.0 $(MAKE) release
	scripts/package-dmg.sh --binary "$(RELEASE_BINARY)"

run: override export KADR_PROFILE_DIR := $(CURDIR)/.kadr-dev
run:
	$(CARGO) run --locked -p kadr-app

check:
	$(CARGO) check --locked --workspace --all-targets

test:
	$(CARGO) test --locked --workspace

fmt:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --locked --workspace --all-targets -- -D warnings
