.PHONY: all build test obs install uninstall bundle clean

all: build obs

build:
	cargo build --release --locked --workspace

test:
	cargo test --locked --workspace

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
