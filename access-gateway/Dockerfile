ARG RUST_BUILDER="docker.io/library/rust:1.97.1-bookworm@sha256:14bc9c5966e7b3a385794b3d5389a8765668342025fbcc7b2e3d2866ac4bd8c3"
ARG RUST_RUNTIME="gcr.io/distroless/cc-debian12:nonroot@sha256:66aa873a4a14fb164aa01296058efd8253744606d72715e45acface073359faa"
FROM ${RUST_BUILDER} AS builder
WORKDIR /workspace
COPY Cargo.toml Cargo.lock rust-toolchain.toml rustfmt.toml ./
COPY .cargo .cargo
COPY crates crates
COPY services services
COPY access-gateway access-gateway
COPY xtask xtask
COPY runtime-images runtime-images
COPY migrations migrations
COPY vendor vendor
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    cargo build --release --locked -p access-gateway
FROM ${RUST_RUNTIME}
COPY --from=builder /workspace/target/release/access-gateway /usr/local/bin/access-gateway
COPY --from=builder /workspace/migrations /workspace/migrations
EXPOSE 8443
ENTRYPOINT ["/usr/local/bin/access-gateway"]
