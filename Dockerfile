FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked 2>/dev/null || true
COPY src ./src
COPY assets ./assets
COPY mini ./mini
RUN touch src/main.rs && cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/bzsite /app/bzsite
# BZH_WEB_DIR=/app, así que /assets/<fichero> se sirve desde /app/assets.
COPY --from=build /src/assets /app/assets
COPY --from=build /src/mini /app/mini
# BZH_SYNC_SECONDS: intervalo del mirror legacy (0 = deshabilitado).
# Al configurar credenciales de publicación directa, el mirror se desactiva automáticamente.
# El volumen /releases es persistente; no se sustituye al desplegar.
ENV PORT=8080 BZH_RELEASES_DIR=/releases BZH_WEB_DIR=/app BZH_PUBLIC_BASE=https://bzharness.javierbenzo.com BZH_RELEASE_REPO=katobesto/bzHarness-release BZH_SYNC_SECONDS=300
EXPOSE 8080
VOLUME ["/releases"]
CMD ["/app/bzsite"]