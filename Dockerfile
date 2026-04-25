# ── Stage 1: Build ─────────────────────────────────────────────────
FROM rust:1-bookworm AS builder

WORKDIR /build

# Install build dependencies (openssl headers for reqwest, Node 20 for Vite/Svelte)
RUN apt-get update && \
    apt-get install -y --no-install-recommends \
        pkg-config \
        libssl-dev \
        curl \
        ca-certificates \
        gnupg \
    && mkdir -p /etc/apt/keyrings \
    && curl -fsSL https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key \
       | gpg --dearmor -o /etc/apt/keyrings/nodesource.gpg \
    && echo "deb [signed-by=/etc/apt/keyrings/nodesource.gpg] https://deb.nodesource.com/node_20.x nodistro main" \
       > /etc/apt/sources.list.d/nodesource.list \
    && apt-get update \
    && apt-get install -y --no-install-recommends nodejs \
    && npm install -g pnpm \
    && rm -rf /var/lib/apt/lists/*

# Cache dependency builds: copy manifests first, create dummy sources,
# then build deps. This layer is rebuilt only when Cargo.toml changes.
COPY Cargo.toml Cargo.lock* ./
COPY crates/rustorrent-mdns/Cargo.toml crates/rustorrent-mdns/Cargo.toml
COPY crates/rustorrent-rss/Cargo.toml crates/rustorrent-rss/Cargo.toml

RUN mkdir -p src \
        crates/rustorrent-mdns/src crates/rustorrent-mdns/src/bin \
        crates/rustorrent-rss/src && \
    echo 'fn main() {}' > src/main.rs && \
    echo 'pub fn lib() {}' > crates/rustorrent-mdns/src/lib.rs && \
    echo 'fn main() {}' > crates/rustorrent-mdns/src/bin/rustorrent-mdns.rs && \
    echo 'fn main() {}' > crates/rustorrent-rss/src/main.rs && \
    cargo build --release --workspace 2>/dev/null || true && \
    rm -rf src crates/rustorrent-mdns/src crates/rustorrent-rss/src

# Build frontend (Svelte + Vite + TailwindCSS)
ENV CI=true
COPY frontend/ frontend/
RUN cd frontend && pnpm install --frozen-lockfile && pnpm build

# Copy actual source, benchmarks, and crates
COPY src/ src/
COPY benches/ benches/
COPY crates/ crates/

# Force cargo to see the new source files (timestamps from COPY may not
# trigger fingerprint invalidation when the dep-cache layer already built
# dummy binaries).
RUN touch src/main.rs \
        crates/rustorrent-mdns/src/lib.rs \
        crates/rustorrent-mdns/src/bin/rustorrent-mdns.rs \
        crates/rustorrent-rss/src/main.rs && \
    cargo build --release --workspace && \
    strip target/release/rustorrent target/release/rustorrent-mdns target/release/rustorrent-rss

# ── Stage 2: Runtime ───────────────────────────────────────────────
FROM debian:bookworm-slim AS runtime

RUN apt-get update && \
    apt-get install -y --no-install-recommends \
        ca-certificates \
        openssl \
        tini \
    && rm -rf /var/lib/apt/lists/*

# Create a non-root user
RUN groupadd -r rustorrent && \
    useradd -r -g rustorrent -m -d /var/lib/rustorrent -s /sbin/nologin rustorrent

# Copy binaries from builder
COPY --from=builder /build/target/release/rustorrent /usr/local/bin/rustorrent
COPY --from=builder /build/target/release/rustorrent-mdns /usr/local/bin/rustorrent-mdns
COPY --from=builder /build/target/release/rustorrent-rss /usr/local/bin/rustorrent-rss

# Create data and download directories
RUN mkdir -p /var/lib/rustorrent /downloads /etc/rustorrent && \
    chown -R rustorrent:rustorrent /var/lib/rustorrent /downloads /etc/rustorrent

# Default environment
ENV RUSTORRENT_DATA=/var/lib/rustorrent \
    RUST_LOG=rustorrent=info,tower_http=info

USER rustorrent
WORKDIR /var/lib/rustorrent

EXPOSE 8080
# BitTorrent peer port range
EXPOSE 6881-6889

VOLUME ["/var/lib/rustorrent", "/downloads"]

ENTRYPOINT ["tini", "--"]
CMD ["rustorrent"]
