FROM rust:1.94-bookworm AS build
WORKDIR /src
COPY vendor /vendor
COPY apps/rust-api/Cargo.toml apps/rust-api/Cargo.lock ./
RUN mkdir src && printf 'fn main() {}\n' > src/main.rs && cargo build --release --locked
COPY apps/rust-api/src ./src
COPY apps/rust-api/tests ./tests
COPY apps/rust-api/migrations ./migrations
RUN touch src/main.rs && cargo build --release --locked --bins

# The studio is compiled only for the single-port target below; the nginx image
# built from Dockerfile.web-studio stays the default production shape.
FROM node:22-bookworm-slim AS studio
WORKDIR /studio
COPY apps/web-studio/package.json apps/web-studio/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY apps/web-studio/ ./
RUN npm run build

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl python3 util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/ai-agent-stack-api /usr/local/bin/rust-api
COPY --from=build /src/target/release/sandbox_runner /usr/local/bin/sandbox_runner
COPY --from=build /src/target/release/mcp_stdio_bridge /usr/local/bin/mcp_stdio_bridge
COPY --from=build /src/target/release/local_kms /usr/local/bin/local-kms
ENV RUST_LOG=info RUST_API_LISTEN=0.0.0.0:8080
EXPOSE 8080
# The readiness probe now queries the database, so allow the first migration to
# finish before Docker starts counting failures.
HEALTHCHECK --interval=15s --timeout=5s --retries=10 --start-period=60s \
    CMD curl --fail --silent http://127.0.0.1:8080/health/ready || exit 1
ENTRYPOINT ["/usr/local/bin/rust-api"]

# `docker build --target with-studio` puts the compiled studio behind the API
# listener, so one container answers both the API and the browser without a
# separate web tier in front of it.
FROM runtime AS with-studio
COPY --from=studio /studio/dist /srv/studio
ENV RUST_API_STATIC_DIR=/srv/studio
