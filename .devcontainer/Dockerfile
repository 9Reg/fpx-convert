FROM mcr.microsoft.com/devcontainers/rust:1-bookworm

# Zig doubles as a cross-linker for Rust's musl targets and for macOS (via cargo-zigbuild below;
# Zig ships libSystem stubs, so no Apple SDK) — no separate cross-toolchain packages needed per
# target arch.
# Version is pinned for reproducible builds; bump deliberately.
# The tarball's SHA-256 is checked (from ziglang.org/download/index.json); change them with the
# version.
ARG ZIG_VERSION=0.13.0
ARG ZIG_SHA256_X86_64=d45312e61ebcc48032b77bc4cf7fd6915c11fa16e4aad116b66c9468211230ea
ARG ZIG_SHA256_AARCH64=041ac42323837eb5624068acd8b00cd5777dac4cf91179e8dad7a7e90dd0c556
RUN case "$(dpkg --print-architecture)" in \
        amd64) ZIG_ARCH=x86_64; ZIG_SHA256="$ZIG_SHA256_X86_64" ;; \
        arm64) ZIG_ARCH=aarch64; ZIG_SHA256="$ZIG_SHA256_AARCH64" ;; \
        *) echo "unsupported host architecture for zig" >&2; exit 1 ;; \
    esac \
    && curl -fsSL -o /tmp/zig.tar.xz \
        "https://ziglang.org/download/${ZIG_VERSION}/zig-linux-${ZIG_ARCH}-${ZIG_VERSION}.tar.xz" \
    && echo "${ZIG_SHA256}  /tmp/zig.tar.xz" | sha256sum -c - \
    && mkdir -p /usr/local/zig \
    && tar -xJf /tmp/zig.tar.xz --strip-components=1 -C /usr/local/zig \
    && rm /tmp/zig.tar.xz \
    && ln -s /usr/local/zig/zig /usr/local/bin/zig

# Pre-create ~/.claude owned by vscode so the named volume devcontainer.json
# mounts there (to persist claude auth/settings across rebuilds) inherits
# this ownership instead of defaulting to root:root on first mount.
RUN mkdir -p /home/vscode/.claude && chown -R vscode:vscode /home/vscode/.claude

USER vscode

# The toolchain of rust-toolchain.toml, installed into the image with its targets, so no run
# downloads it and the floating base image's default toolchain does not matter. Keep FPX_RUST equal
# to rust-toolchain.toml's channel (scripts/licence-record.py refuses a rustc that differs).
# Targets (all 64-bit): the two Linux ones are fully static musl binaries so the shipped binary
# doesn't depend on whatever glibc the NAS firmware ships (x86_64 Asustor NAS; aarch64 ARM-based
# models), and macOS on Apple silicon (lumento RENEW), cross-built with Zig as mdi-convert's is
# (../mdi-convert/.devcontainer/Dockerfile; spec 0002); rust-src as in rust-toolchain.toml.
ARG FPX_RUST=1.98.1
RUN rustup toolchain install "$FPX_RUST" --profile minimal \
        --component rustfmt --component clippy --component rust-src \
        --target aarch64-apple-darwin \
        --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl \
    && rustup default "$FPX_RUST"

# Pinned: it rewrites the final link command, so a new version can change what gets linked
# (spec 0002). Bump deliberately, then re-check the release licence record.
RUN cargo install --locked cargo-zigbuild@0.23.4
