.PHONY: build test install clean

build:
	cargo build --release

test:
	cargo test
	cargo clippy -- -D warnings

install: build
	mkdir -p "$(HOME)/.local/bin"
	cp target/release/uberstat "$(HOME)/.local/bin/uberstat"

clean:
	cargo clean
