FROM rust:1.89-bookworm AS build
WORKDIR /usr/src/app
RUN apt-get update \
    && apt-get install -y --no-install-recommends libssl-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY schemas/ schemas/
COPY src/ src/
COPY mocks/users.json mocks/users.json
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo build --locked --release --bins

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home speedis
WORKDIR /usr/src/app
USER speedis

FROM runtime AS mocks
COPY --from=build /usr/src/app/target/release/speedis-mocks /usr/local/bin/speedis-mocks
EXPOSE 3030
ENTRYPOINT ["speedis-mocks"]

FROM runtime AS speedis
COPY --from=build /usr/src/app/target/release/speedis /usr/local/bin/speedis
COPY conf/speedis.json conf/speedis.json
COPY conf/origins/ conf/origins/
EXPOSE 3001 3003
ENTRYPOINT ["speedis"]
