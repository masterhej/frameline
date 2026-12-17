.PHONY: all build test obs install uninstall bundle clean

all: build obs

build:
	cargo build --release --workspace

test:
	cargo test --workspace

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
