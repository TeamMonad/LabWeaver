# syntax=docker/dockerfile:1.7@sha256:a57df69d0ea827fb7266491f2813635de6f17269be881f696fbfdf2d83dda33e
FROM rust:1.97.1-bookworm@sha256:e544a8ee0b93bb2ddc8c67a80606f040998eff3847e4deed988d0874559f52a8 AS builder
ENV RUSTUP_TOOLCHAIN=1.97.1 CARGO_NET_GIT_FETCH_WITH_CLI=true
WORKDIR /build
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY access-gateway ./access-gateway
COPY crates ./crates
COPY services ./services
COPY vendor ./vendor
COPY xtask ./xtask
COPY runtime-images/sandbox-runtime ./runtime-images/sandbox-runtime
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git --mount=type=cache,target=/build/target cargo build --release --locked -p sandbox-runtime && cp target/release/lw-runtime /usr/local/bin/lw-runtime
FROM python:3.13.9-slim-bookworm@sha256:8cdd496996889eef0a8a7921c152c0a4a9f18a26c7a5e7257d3c90b431891894
RUN printf 'deb [check-valid-until=no] https://snapshot.debian.org/archive/debian/20251118T000000Z bookworm main\ndeb [check-valid-until=no] https://snapshot.debian.org/archive/debian-security/20251118T000000Z bookworm-security main\n' > /etc/apt/sources.list && rm /etc/apt/sources.list.d/debian.sources && apt-get update && apt-get install -y --no-install-recommends bash coreutils gcc g++ libc6-dev && rm -rf /var/lib/apt/lists/* && mkdir -p /workspace /grader/private /grader/results /var/lib/lw-runtime /run/labweaver && chown 1000:1000 /workspace && chmod 0700 /grader/private /grader/results /var/lib/lw-runtime
COPY --from=builder /usr/local/bin/lw-runtime /usr/local/bin/lw-runtime
COPY --chmod=0400 runtime-images/grader-reference/grader.py /opt/lw-grader.py
COPY --chmod=0400 runtime-images/grader-reference/cases.json /opt/default-cases.json
WORKDIR /workspace
USER 0:0
ENTRYPOINT ["lw-runtime", "grade", "--", "python3", "/opt/lw-grader.py"]
