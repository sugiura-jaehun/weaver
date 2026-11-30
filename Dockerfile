# syntax=docker/dockerfile:1.7
FROM rust:1.88-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
FROM builder AS test
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg imagemagick libheif1 && rm -rf /var/lib/apt/lists/*
CMD ["cargo", "test", "--locked"]

FROM builder AS build
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg imagemagick libheif1 ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/weaver /usr/local/bin/weaver
USER 65532:65532
CMD ["weaver"]
