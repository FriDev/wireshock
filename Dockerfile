# syntax=docker/dockerfile:1.7
# WireShock self-hosted server: one static-ish binary serving the PWA + /api.
#
#   docker build -t wireshock .
#   docker run -d -p 8080:8080 -v wireshock-data:/data \
#     -e WIRESHOCK_PUBLIC_URL=https://mail.example.com wireshock

ARG RUST_VERSION=1
ARG TRUNK_VERSION=0.22.2

# ---- build: web app (Trunk, wasm) + server (release, web embedded) ----------
FROM rust:${RUST_VERSION}-bookworm AS build
ARG TRUNK_VERSION
RUN apt-get update \
 && apt-get install -y --no-install-recommends nodejs \
 && rm -rf /var/lib/apt/lists/*
RUN rustup target add wasm32-unknown-unknown \
 && cargo install --locked trunk --version ${TRUNK_VERSION}

WORKDIR /src
COPY . .

# Build the lockfile-matched CLI against the builder's libc. The prebuilt
# Linux ARM64 binary Trunk downloads requires a newer glibc than Bookworm.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    bindgen_package="$(cargo pkgid --locked -p wasm-bindgen)" \
 && cargo install --locked wasm-bindgen-cli --version "=${bindgen_package##*@}"

# The post-build hooks (precache list, _headers) need node.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cd apps/web && trunk build --release

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p wireshock-server --bin wireshock \
 && install -Dm755 target/release/wireshock /out/wireshock

# ---- runtime ---------------------------------------------------------------
FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tzdata \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10001 wireshock \
 && useradd --system --uid 10001 --gid wireshock --home-dir /data --shell /usr/sbin/nologin wireshock \
 && mkdir -p /data && chown wireshock:wireshock /data && chmod 700 /data

COPY --from=build /out/wireshock /usr/local/bin/wireshock

ENV WIRESHOCK_DATA_DIR=/data \
    WIRESHOCK_BIND=0.0.0.0 \
    WIRESHOCK_PORT=8080 \
    WIRESHOCK_LOG=info

USER wireshock
VOLUME ["/data"]
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD ["wireshock", "healthcheck"]
STOPSIGNAL SIGTERM
ENTRYPOINT ["wireshock"]
CMD ["serve"]
