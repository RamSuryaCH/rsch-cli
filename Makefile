.PHONY: build install test

VERSION ?= $(shell git describe --tags --always --dirty 2>/dev/null || echo dev)
LDFLAGS := -s -w -X github.com/RamSuryaCH/rsch-cli/internal/version.Version=$(VERSION)

build:
	go build -trimpath -ldflags "$(LDFLAGS)" -o rsch ./cmd/rsch

# Installs `rsch` into $(go env GOBIN) or $(go env GOPATH)/bin, which should be on PATH.
install:
	go install -trimpath -ldflags "$(LDFLAGS)" ./cmd/rsch

test:
	go test ./...

# Rust rewrite (see rust/README.md).
.PHONY: rust-build rust-install rust-test
rust-build:
	cd rust && cargo build --release

rust-install:
	cargo install --path rust/crates/cli

rust-test:
	cd rust && cargo test && cargo clippy --all-targets -- -D warnings
