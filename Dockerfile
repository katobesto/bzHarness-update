FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked 2>/dev/null || true
COPY src ./src
COPY assets ./assets
RUN touch src/main.rs && cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/bzsite /app/bzsite
# BZH_WEB_DIR=/app, así que /assets/<fichero> se sirve desde /app/assets.
COPY --from=build /src/assets /app/assets
# BZH_SYNC_SECONDS: cada cuánto se tira de GitHub (0 = sin sync, modo solo-lectura).
# El volumen /releases se pobla solo desde katobesto/bzHarness-release.
ENV PORT=8080 BZH_RELEASES_DIR=/releases BZH_WEB_DIR=/app BZH_PUBLIC_BASE=https://bzharness.javierbenzo.com BZH_RELEASE_REPO=katobesto/bzHarness-release BZH_SYNC_SECONDS=300
EXPOSE 8080
VOLUME ["/releases"]
CMD ["/app/bzsite"]