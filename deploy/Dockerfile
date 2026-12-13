FROM node:22-bookworm-slim AS dashboard
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web ./
RUN npm run build

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src src
COPY migrations migrations
COPY --from=dashboard /src/web/dist web/dist
RUN cargo build --release --locked --bins

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --home /var/lib/crabpay --create-home --uid 10001 --shell /usr/sbin/nologin crabpay \
    && install -d -m 0700 -o crabpay -g crabpay /var/lib/crabpay/data
COPY --from=build /src/target/release/crabpay-api /usr/local/bin/crabpay-api
COPY --from=build /src/target/release/crabpay-worker /usr/local/bin/crabpay-worker
RUN chmod 755 /usr/local/bin/crabpay-api /usr/local/bin/crabpay-worker
USER crabpay
EXPOSE 8080 8081
CMD ["crabpay-api"]
