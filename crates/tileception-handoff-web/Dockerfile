# The page at web.tileception.space: the wasm client built from this
# checkout, served by Caddy. Built from the repository root, because the
# client compiles tileception-handoff (which inherits from the root
# Cargo.toml); the root docker-compose.yml sets that up, and
# Dockerfile.dockerignore keeps the rest of the repository out.
#
# The build stage is the same as `make web`, with plain Cargo inside the
# image like the Debian packaging. Docker reuses it as long as the Rust
# sources and lock file stay the same, so a change to the page alone only
# copies files.

FROM rust:1.100-slim-trixie AS wasm
ARG TARGETARCH
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add wasm32-unknown-unknown
# wasm-bindgen must match the version in Cargo.lock; its release binary,
# checked against these hashes, saves compiling it.
RUN case "$TARGETARCH" in \
        amd64) name=x86_64-unknown-linux-musl; sum=63d6a38deb65bd7023c02bdf382ab66b0d2c0241c8582fd3413b5a808b8aeb5b ;; \
        arm64) name=aarch64-unknown-linux-gnu; sum=52552984965fbd125efc6be052b3cb8872fb3c69559e4ec7775cbff64ed440cf ;; \
        *) echo "no wasm-bindgen binary for $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && curl -fsSL -o /tmp/wasm-bindgen.tar.gz \
        "https://github.com/rustwasm/wasm-bindgen/releases/download/0.2.100/wasm-bindgen-0.2.100-$name.tar.gz" \
    && echo "$sum  /tmp/wasm-bindgen.tar.gz" | sha256sum -c - \
    && tar xzf /tmp/wasm-bindgen.tar.gz -C /usr/local/bin --strip-components=1 "wasm-bindgen-0.2.100-$name/wasm-bindgen" \
    && rm /tmp/wasm-bindgen.tar.gz
WORKDIR /src
COPY Cargo.toml ./
COPY crates/tileception-handoff crates/tileception-handoff
COPY crates/tileception-handoff-web/Cargo.toml crates/tileception-handoff-web/Cargo.lock crates/tileception-handoff-web/
COPY crates/tileception-handoff-web/.cargo crates/tileception-handoff-web/.cargo
COPY crates/tileception-handoff-web/src crates/tileception-handoff-web/src
WORKDIR /src/crates/tileception-handoff-web
RUN cargo build --locked --release --target wasm32-unknown-unknown \
    && wasm-bindgen --target web --no-typescript --out-dir /pkg \
        target/wasm32-unknown-unknown/release/tileception_handoff_web.wasm

FROM caddy:2-alpine
COPY crates/tileception-handoff-web/public /srv
COPY --from=wasm /pkg /srv/pkg
CMD ["caddy", "file-server", "--root", "/srv", "--listen", ":80"]
