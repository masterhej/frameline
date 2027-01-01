.PHONY: all build rust ui test test-ui obs install uninstall bundle clean

NUSKI_DIR ?= $(abspath ../../devtech/nuski)
export NUSKI_DIR
UI_JOBS ?= 4

all: build obs

build: rust ui

rust:
	cargo build --release --locked --workspace

ui:
	cmake -S ui -B target/ui -DCMAKE_BUILD_TYPE=Release -DNUSKI_DIR="$(NUSKI_DIR)" \
		-DCMAKE_RUNTIME_OUTPUT_DIRECTORY="$(CURDIR)/target/release"
	cmake --build target/ui --target frameline-ui --parallel $(UI_JOBS)

test: test-ui
	cargo test --locked --workspace

test-ui: ui
	cmake --build target/ui --target frameline-ui-test --parallel $(UI_JOBS)
	ctest --test-dir target/ui --output-on-failure

obs:
	$(MAKE) -C obs

install:
	./install.sh

uninstall:
	./install.sh --uninstall

bundle:
	./packaging/build-release.sh

clean:
	cargo clean
	$(MAKE) -C obs clean
	rm -rf dist
