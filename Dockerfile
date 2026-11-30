FROM node:24-alpine AS web-builder

WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1.100-bookworm AS builder

RUN apt-get update && \
    apt-get install -y --no-install-recommends cmake && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Pre-populate Cargo workspace manifests and vendored patch crate to cache dependency builds.
COPY Cargo.toml Cargo.lock ./
COPY crates/core/Cargo.toml crates/core/Cargo.toml
COPY crates/server/Cargo.toml crates/server/Cargo.toml
COPY crates/desktop/Cargo.toml crates/desktop/Cargo.toml
COPY crates/desktop-engine/Cargo.toml crates/desktop-engine/Cargo.toml
COPY crates/desktop-ffi/Cargo.toml crates/desktop-ffi/Cargo.toml
COPY crates/windows-shell/Cargo.toml crates/windows-shell/Cargo.toml
COPY crates/android-ffi/Cargo.toml crates/android-ffi/Cargo.toml
COPY vendor/gpui vendor/gpui

RUN mkdir -p crates/core/src crates/server/src crates/desktop/src crates/desktop-engine/src crates/desktop-ffi/src crates/windows-shell/src crates/android-ffi/src && \
    printf "pub fn _stub() {}\n" > crates/core/src/lib.rs && \
    printf "pub fn _stub() {}\n" > crates/server/src/lib.rs && \
    printf "fn main() {}\n" > crates/server/src/main.rs && \
    printf "fn main() {}\n" > crates/desktop/src/main.rs && \
    printf "fn main() {}\n" > crates/desktop/build.rs && \
    printf "pub fn _stub() {}\n" > crates/desktop-engine/src/lib.rs && \
    printf "fn main() {}\n" > crates/desktop-engine/build.rs && \
    printf "pub fn _stub() {}\n" > crates/desktop-ffi/src/lib.rs && \
    printf "fn main() {}\n" > crates/desktop-ffi/build.rs && \
    printf "fn main() {}\n" > crates/windows-shell/src/main.rs && \
    printf "fn main() {}\n" > crates/windows-shell/build.rs && \
    printf "pub fn _stub() {}\n" > crates/android-ffi/src/lib.rs && \
    cargo build --release --locked -p remoters-server

# Copy built Web PWA assets and actual core/server sources.
COPY --from=web-builder /web/dist web/dist
COPY crates/core/src crates/core/src
COPY crates/server/build.rs crates/server/build.rs
COPY crates/server/src crates/server/src

RUN touch crates/core/src/lib.rs crates/server/build.rs crates/server/src/lib.rs crates/server/src/main.rs crates/server/src/http.rs && \
    cargo build --release --locked -p remoters-server && \
    strip target/release/remoters-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/* && \
    useradd --system --create-home --home-dir /home/remoters --shell /usr/sbin/nologin remoters && \
    mkdir -p /data && \
    chown -R remoters:remoters /data

COPY --from=builder /app/target/release/remoters-server /usr/local/bin/remoters-server

ENV REMOTERS_SERVER_BIND=0.0.0.0:8787
ENV REMOTERS_DATABASE_URL=/data/remoters-server.db

VOLUME ["/data"]
EXPOSE 8787 47822

USER remoters
WORKDIR /data

ENTRYPOINT ["/usr/local/bin/remoters-server"]
