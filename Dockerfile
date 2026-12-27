FROM rust:1-bookworm AS builder

WORKDIR /build
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --locked --release -p tgmo

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin tgmo

COPY --from=builder /build/target/release/tgmo /usr/local/bin/tgmo

USER 10001:10001
ENV RUST_LOG=tgmo=info,tgmo_core=info,sqlx=warn,teloxide=warn
ENTRYPOINT ["tgmo"]
