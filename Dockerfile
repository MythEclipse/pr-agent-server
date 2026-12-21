# Single-crate PR-Agent server: one Rust binary serves the API, the Inertia
# dashboard and the worker CLI modes, and runs the review queue in-process.

FROM node:24-alpine AS assets
WORKDIR /src
COPY package.json package-lock.json ./
RUN npm ci
COPY public public
COPY resources resources
COPY vite.config.ts tsconfig.json ./
RUN npm run build

FROM rust:1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY database database
COPY build.rs ./
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git openssh-client curl \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /opt/pr-agent-server
COPY --from=builder /src/target/release/pr-agent-server ./pr-agent-server
COPY --from=assets /src/public ./public
COPY resources/views ./resources/views
ENV PORT=4023
EXPOSE 4023
ENTRYPOINT ["./pr-agent-server"]
CMD ["serve", "--host", "0.0.0.0", "--port", "4023"]
