FROM rust:1.99.1-bookworm@sha256:9181b56c2a21ab1d5e73cffe04fc762426d30aa7fac3c91141dd033f49a7fc8b AS build
WORKDIR /src
COPY src/ .
RUN CARGO_PROFILE_DEV_DEBUG=0 cargo build -j 6 --locked -p muninn-server --bin muninn-service

# Muninn 0.2.39 server-preview, built from 0aa3590.
FROM ghcr.io/iarnvidr/muninn-server@sha256:01a1bd19ae4b778127f2caaa93dbf6b89c7d3859e052639c193a60c2fcc735f9
USER root
RUN apt-get update && apt-get install -y --no-install-recommends libnss3-tools x11vnc novnc \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/debug/muninn-service /usr/local/bin/
USER 10001:10001
