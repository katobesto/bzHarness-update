FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked 2>/dev/null || true
COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /src/target/release/bzsite /app/bzsite
ENV PORT=8080 BZH_RELEASES_DIR=/releases BZH_PUBLIC_BASE=https://bzharness.javierbenzo.com
EXPOSE 8080
VOLUME ["/releases"]
CMD ["/app/bzsite"]