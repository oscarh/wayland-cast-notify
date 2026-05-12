FROM rust:1-slim-bookworm

RUN apt-get update && \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        clang \
        libfontconfig1-dev \
        libpipewire-0.3-dev \
        libwayland-dev \
        libxkbcommon-dev \
        pkg-config && \
    rm -rf /var/lib/apt/lists/*
