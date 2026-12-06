# Build: docker build -t gtd .
# Run:   docker run -d --name gtd --restart unless-stopped \
#          -v "$PWD/gtd:/data" -e TELEGRAM_BOT_TOKEN=123:ABC gtd
# /data holds config.yaml (created on first start) and gtd-data/.
FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM debian:stable-slim
COPY --from=build /src/target/release/gtd /usr/local/bin/gtd
WORKDIR /data
VOLUME ["/data"]
STOPSIGNAL SIGTERM
CMD ["sh", "-c", "[ -f /data/config.yaml ] || gtd --config /data/config.yaml init; exec gtd --config /data/config.yaml run"]
