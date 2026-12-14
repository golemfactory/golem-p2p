# golem-p2p in a container: the `golem-p2p` command line (directory, registry,
# test tools) and the iroh relay server, for running a relay and a directory.
# Built by .github/workflows/docker.yml; see docker/README.md.
#
#   docker build -f docker/Dockerfile -t golem-p2p .

FROM rust:1.96-bookworm AS build

# The relay server of the iroh revision golem-p2p builds on (the same as in
# [patch.crates-io] of Cargo.toml).
ARG IROH_REV=4ad24ac2761e97fe57791d8d898fd608b78ca0d5
RUN cargo install --git https://github.com/golemfactory/iroh --rev "$IROH_REV" \
        iroh-relay --features server --locked --root /out

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# A workspace member; cargo needs its manifest to load the workspace.
COPY smoltcp-experiments smoltcp-experiments
RUN cargo build --release --locked -p golem-p2p-cli \
    && install -D target/release/golem-p2p /out/bin/golem-p2p
RUN strip /out/bin/golem-p2p /out/bin/iroh-relay

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /data --create-home p2p

COPY --from=build /out/bin/golem-p2p /out/bin/iroh-relay /usr/local/bin/
COPY docker/relay-entrypoint.sh /usr/local/bin/relay
COPY LICENSE-MIT LICENSE-APACHE /usr/share/doc/golem-p2p/

USER p2p
WORKDIR /data
VOLUME /data

# Relay: 8080 http (certificate issuing, captive portal check), 8443 https,
# 7842/udp QUIC address discovery. Directory: 8090 http.
EXPOSE 8080 8443 7842/udp 8090

CMD ["golem-p2p", "--help"]
