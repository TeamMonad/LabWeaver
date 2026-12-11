# syntax=docker/dockerfile:1.7@sha256:a57df69d0ea827fb7266491f2813635de6f17269be881f696fbfdf2d83dda33e
ARG RUST_BUILDER=docker.io/library/rust:bookworm@sha256:544d4010f765adba2f996d292a7c7e17ba6e980e9e55752568d861fa292bd601
FROM ${RUST_BUILDER} AS builder
ARG RUST_TOOLCHAIN=${RUST_VERSION}
ENV RUSTUP_TOOLCHAIN=${RUST_TOOLCHAIN} CARGO_NET_GIT_FETCH_WITH_CLI=true
RUN if [ "$RUST_TOOLCHAIN" != "$RUST_VERSION" ]; then rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal --no-self-update; fi
WORKDIR /build
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY access-gateway ./access-gateway
COPY crates ./crates
COPY services ./services
COPY vendor ./vendor
COPY xtask ./xtask
COPY runtime-images/sandbox-runtime ./runtime-images/sandbox-runtime
COPY runtime-images/task-io ./runtime-images/task-io
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git --mount=type=cache,target=/build/target cargo build --release --locked -p sandbox-runtime && cp target/release/lw-runtime /usr/local/bin/lw-runtime
FROM python:3.13.9-slim-bookworm@sha256:8cdd496996889eef0a8a7921c152c0a4a9f18a26c7a5e7257d3c90b431891894
RUN printf 'deb [check-valid-until=no] https://snapshot.debian.org/archive/debian/20251118T000000Z bookworm main\ndeb [check-valid-until=no] https://snapshot.debian.org/archive/debian-security/20251118T000000Z bookworm-security main\n' > /etc/apt/sources.list && rm /etc/apt/sources.list.d/debian.sources && apt-get update && apt-get install -y --no-install-recommends bash coreutils gcc g++ libc6-dev && rm -rf /var/lib/apt/lists/* && mkdir -p /workspace /grader/private /grader/results /var/lib/lw-runtime /run/labweaver && chown 1000:1000 /workspace && chmod 0700 /grader/private /grader/results /var/lib/lw-runtime
COPY --from=builder /usr/local/bin/lw-runtime /usr/local/bin/lw-runtime
COPY --chmod=0400 runtime-images/grader-reference/grader.py /opt/lw-grader.py
COPY --chmod=0400 runtime-images/grader-reference/cases.json /opt/default-cases.json
WORKDIR /workspace
USER 0:0
ENTRYPOINT ["lw-runtime", "grade", "--", "python3", "/opt/lw-grader.py"]
