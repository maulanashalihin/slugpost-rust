# slugpost-rust on Docker (single container, no compose file needed).
# Builder tracks latest stable 1.x (like CI's dtolnay/stable and rustup):
# pinning an exact version rots as soon as any dependency in Cargo.lock
# needs a newer rustc. MSRV floor stays declared in Cargo.toml.
FROM rust:1-bookworm AS build
WORKDIR /app
# huacnlee/cargo fork (sama dengan lokal): drop-in `cargo`, self-GC,
# fixed dirs. Guard + auto-update dimatikan untuk build container.
ENV CARGO_FORK_AUTO_UPDATE=0
RUN curl -fsSL https://huacnlee.github.io/cargo/install.sh | sh -s -- --no-guard \
  && cargo -V
# Manifests + build inputs first, so dependency compilation is cached
# across code-only rebuilds. sailfish reads web/templates at compile time and
# build.rs reads web/static — both must be present for the cache build.
COPY Cargo.toml Cargo.lock build.rs sailfish.toml ./
COPY web ./web
COPY migrations ./migrations
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs \
  && cargo build --release \
  && rm -rf src
COPY src ./src
RUN cargo build --release --locked \
  && cp target/release/slugpost-rust /server \
  && chmod -R a+rX /server /app/web/static

# Debian slim: glibc for the gnu binary + CA certs + libssl for
# reqwest TLS via rustls (no system OpenSSL needed).
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 \
  && rm -rf /var/lib/apt/lists
COPY --from=build /server /server
COPY --from=build /app/web/static /web/static
# Runs as non-root (mirrors slugpost Go UID 65532, so host data-dir
# ownership works the same way). Migrations are embedded in the
# binary — no /migrations dir needed.
USER 65532:65532
WORKDIR /
EXPOSE 8081
CMD ["/server"]
