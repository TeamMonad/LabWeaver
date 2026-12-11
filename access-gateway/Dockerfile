ARG RUST_BUILDER="docker.io/library/rust:bookworm@sha256:544d4010f765adba2f996d292a7c7e17ba6e980e9e55752568d861fa292bd601"
ARG RUST_RUNTIME="gcr.io/distroless/cc-debian12:nonroot@sha256:66aa873a4a14fb164aa01296058efd8253744606d72715e45acface073359faa"
FROM ${RUST_BUILDER} AS builder
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION}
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
