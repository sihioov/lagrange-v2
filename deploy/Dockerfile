# syntax=docker/dockerfile:1.7
#
# Lagrange v2 minimal Rust runtime image.
#
# Build one service binary per image so no container carries another service's
# code or dependency graph:
#   docker build -f deploy/Dockerfile --build-arg BIN_NAME=lagrange-api .
#   docker build -f deploy/Dockerfile --build-arg BIN_NAME=lagrange-collector .
#   docker build -f deploy/Dockerfile --build-arg BIN_NAME=kis-vts-executor .
#
# Keep CARGO_BUILD_JOBS=2 on the 14 GiB host and build images sequentially
# (COMPOSE_PARALLEL_LIMIT=1). The workspace is polars-free; this Dockerfile
# never adds it.

FROM rust:1.97.1-slim-bookworm AS builder

ARG BIN_NAME
ARG CARGO_BUILD_JOBS=2

RUN test -n "${BIN_NAME}" \
    && case "${BIN_NAME}" in \
         lagrange-api|lagrange-collector|kis-vts-executor) ;; \
         *) echo "unsupported BIN_NAME: ${BIN_NAME}" >&2; exit 1 ;; \
       esac

ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    CARGO_TERM_COLOR=always

WORKDIR /src

# Copy only the workspace manifests and source. Local target/, .git/, secrets,
# and host environment files never enter the build context layer.
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates

RUN cargo build --release --locked --jobs "${CARGO_BUILD_JOBS}" \
        --package "${BIN_NAME}" --bin "${BIN_NAME}"

FROM debian:bookworm-slim AS runtime

ARG BIN_NAME

ENV DEBIAN_FRONTEND=noninteractive

# Minimal runtime: no shell utilities beyond Debian slim, no wget/curl, no
# OpenSSL (Rust uses rustls with webpki roots). Only the non-root account and
# the single service binary are added.
RUN groupadd --system --gid 10001 lagrange \
    && useradd --system --uid 10001 --gid 10001 \
        --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin lagrange

COPY --from=builder /src/target/release/${BIN_NAME} /usr/local/bin/${BIN_NAME}
RUN ln -s /usr/local/bin/${BIN_NAME} /usr/local/bin/entrypoint

USER 10001:10001

# Service-specific arguments (for example `catch-up` for the one-shot
# collector, or `--healthcheck` for the API) are appended to the entrypoint.
ENTRYPOINT ["/usr/local/bin/entrypoint"]
