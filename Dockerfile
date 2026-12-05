FROM rust:1-bookworm AS builder
RUN apt-get update && apt-get install -y build-essential clang libclang-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY .cargo ./.cargo
RUN mkdir src && echo "fn main(){}" > src/main.rs && cargo build --release && rm -rf src
COPY src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates tzdata && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/tg-broadcast /usr/local/bin/tg-broadcast
COPY config.toml ./config.toml
ENV DATA_DIR=/app/data RUST_LOG=tg_broadcast=info,warn TZ=Asia/Jakarta
VOLUME ["/app/data"]
CMD ["tg-broadcast", "run"]
