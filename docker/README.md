# golem-p2p in Docker

One image, `ghcr.io/golemfactory/golem-p2p`, with what a golem-p2p network
needs on the server side:

* `golem-p2p`: the command line of this repository (`directory`, `registry`,
  and the test tools `listen`, `send`, `probe`, `bench`),
* `iroh-relay`: the relay server of the iroh revision golem-p2p builds on,
* `relay`: a start script that writes the relay's config from environment
  variables.

It is built by `.github/workflows/docker.yml`. Tags: `latest` and `<version>`
for a release tag `v*`, `main` for the head of `main`, `sha-<commit>` for
every build. Linux x86_64 only.

## A relay and a directory on one machine

You need a DNS name that points at the machine and these ports open: 80 and
443 tcp (relay; the certificate comes from Let's Encrypt), 7842 udp (QUIC
address discovery, how nodes learn their public address), 8090 tcp
(directory).

```sh
curl -O https://raw.githubusercontent.com/golemfactory/golem-p2p/main/docker/docker-compose.yml
RELAY_HOSTNAME=relay.example.org RELAY_CONTACT=you@example.org docker compose up -d
```

Nodes then use:

| | |
|---|---|
| relay | `https://relay.example.org` |
| directory | `http://relay.example.org:8090/` |

For yagna: `YA_NET_RELAY_URLS=https://relay.example.org` and
`YA_NET_DIRECTORY_URLS=http://relay.example.org:8090/`.

Check them:

```sh
curl -s http://relay.example.org:8090/health          # ok
curl -sI https://relay.example.org/ | head -1          # HTTP/2 200 or 1.1 200
```

## The relay

`relay` starts `iroh-relay`. With a config file at `/data/relay.toml` (or
`$RELAY_CONFIG`) that file is used as it is. Without one, the config comes
from:

| variable | |
|---|---|
| `RELAY_HOSTNAME` | DNS name of the relay (required) |
| `RELAY_CONTACT` | contact e-mail for Let's Encrypt (required without `RELAY_CERT`) |
| `RELAY_CERT`, `RELAY_KEY` | a certificate and key (PEM files in a mounted volume) instead of Let's Encrypt |
| `RELAY_STAGING` | `1`: Let's Encrypt's staging server, whose certificates nodes do not trust; for trying the setup without using up the rate limit |

Inside the container the relay listens on 8080 (http), 8443 (https) and
7842/udp (QUIC), as an unprivileged user. Certificates from Let's Encrypt are
kept in the volume `/data`, so they survive a restart.

Other ports: publish them as you like, but Let's Encrypt has to reach the
https port at 443 from outside. If the QUIC port is not 7842 outside, nodes
have to be told: `https://relay.example.org,quic=PORT`.

The relay is public: any iroh endpoint may use it. It sees which endpoints
talk to each other and how much, not what they say.

## The directory

```sh
docker run -d -p 8090:8090 ghcr.io/golemfactory/golem-p2p \
    golem-p2p directory --listen 0.0.0.0:8090 --neighbours
```

* `--neighbours` turns on neighbour queries, which yagna's market broadcasts
  need. It lets anyone list the nodes the directory knows. Without it the
  directory answers lookups by node ID only.
* The directory speaks plain HTTP. Records are signed and nodes verify them,
  so it cannot forge or redirect anything; TLS protects metadata and
  availability. Put a TLS-terminating proxy in front for a public network.
* Records are kept in memory. After a restart, nodes are found again when
  they republish, within 20 minutes.
* A closed network (`--registry-key`, with `golem-p2p registry`) works the
  same way; see the main README.

## Building it yourself

```sh
docker build -f docker/Dockerfile -t golem-p2p .
```
