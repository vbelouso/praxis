# syntax=docker/dockerfile:1

# Build the standard Praxis server with the workflow filter auto-discovered.
# Prepare the runtime manifests and lockfile as described in README.md.

# ------------------------------------------------------------------------------
# Stage 1: Build
# ------------------------------------------------------------------------------

# Match the builder and runtime Alpine releases for OpenSSL and musl ABI compatibility.
FROM rust:1.96-alpine3.24 AS builder

# praxis performs all of its cryptography in the system OpenSSL and links it
# dynamically, so the musl target must not produce a static executable (the
# Alpine Rust image's default) and the builder needs the OpenSSL headers.
ENV RUSTFLAGS="-C target-feature=-crt-static" \
    CARGO_TARGET_DIR=/src/target
RUN apk add --no-cache musl-dev pkgconf cmake make g++ openssl-dev git

WORKDIR /src

# ------------------------------------------------------------------------------
# Build
# ------------------------------------------------------------------------------

# The extension and prepared standard server are build inputs.
# .dockerignore excludes credentials, evidence, Git state, and build output.
COPY extensions extensions
COPY .build/runtime .build/runtime

# Use dedicated cache IDs for this runtime image. Refresh source timestamps
# so a cached target cannot hide changed local or dependency source files.
RUN --mount=type=cache,id=workflow-delegation-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=workflow-delegation-target,target=/src/target,sharing=locked \
    find extensions .build/runtime/crates -type f -exec touch {} + \
    && cargo build --manifest-path .build/runtime/Cargo.toml \
        --release --locked -p praxis-proxy --bin praxis \
    && cp target/release/praxis /usr/local/bin/praxis

# ------------------------------------------------------------------------------
# Stage 2: Runtime
# ------------------------------------------------------------------------------

FROM alpine:3.24

LABEL org.opencontainers.image.source="https://github.com/vbelouso/praxis" \
    org.opencontainers.image.description="Praxis with workflow delegation" \
    org.opencontainers.image.licenses="Apache-2.0"

# Install runtime dependencies:
#   ca-certificates: TLS certificate validation
#   libcrypto3, libssl3: the system OpenSSL the binary links dynamically
#   libgcc: the unwinder (libgcc_s) a dynamically linked musl binary needs
# The HEALTHCHECK uses busybox's wget, which the base image already has; the
# `wget` package would add GNU wget and its libraries for nothing.
#
# /etc/praxis is created here, as root, so the COPY --chown below only hands
# the config file to praxis and not the directory.
RUN apk add --no-cache \
    ca-certificates \
    libcrypto3 \
    libssl3 \
    libgcc \
    && addgroup -S praxis \
    && adduser -S -G praxis -h /nonexistent -s /sbin/nologin praxis \
    && mkdir -p /etc/praxis

COPY --from=builder --chown=root:root --chmod=0555 \
    /usr/local/bin/praxis /usr/local/bin/praxis

COPY --chown=praxis:praxis --chmod=0444 \
    .build/runtime/examples/configs/operations/container-default.yaml \
    /etc/praxis/config.yaml

USER praxis:praxis

WORKDIR /etc/praxis

# Port 8080: proxy listener (see container-default.yaml)
# Port 9902: health checks and metrics
EXPOSE 8080 9902

HEALTHCHECK --interval=5s --timeout=3s --start-period=2s \
    CMD wget -qO- http://127.0.0.1:9902/healthy || exit 1

ENTRYPOINT ["praxis", "-c", "/etc/praxis/config.yaml"]
