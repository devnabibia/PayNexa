FROM rust:1-slim AS build
WORKDIR /app
COPY . .
RUN cargo build --release --bins
FROM debian:bookworm-slim
COPY --from=build /app/target/release/nabibia-connect /usr/local/bin/nabibia-connect
COPY --from=build /app/target/release/webhook_worker /usr/local/bin/webhook_worker
ENV PORT=8080
EXPOSE 8080
CMD ["nabibia-connect"]
