# The feedback relay. Build from this directory; see README.md.
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY tests tests
COPY examples examples
RUN cargo build --release --locked --bin tileception-feedback-relay

FROM debian:bookworm-slim
# No key, token or address is built in: they come from the environment and
# mounted files when the container starts.
RUN useradd --system --uid 10001 --user-group --home-dir /nonexistent --shell /usr/sbin/nologin relay \
    && mkdir /data && chown relay:relay /data
COPY --from=build /src/target/release/tileception-feedback-relay /usr/local/bin/tileception-feedback-relay
USER relay
ENV RELAY_LISTEN=0.0.0.0:8080 RELAY_DATA_DIR=/data
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["tileception-feedback-relay", "--healthcheck"]
ENTRYPOINT ["tileception-feedback-relay"]
