#!/bin/sh
# Starts the iroh relay server. With a config file at $RELAY_CONFIG (default
# /data/relay.toml) it is used as it is. Without one, a config is written from
# the environment:
#
#   RELAY_HOSTNAME   DNS name of the relay (required)
#   RELAY_CONTACT    contact e-mail for Let's Encrypt (required, unless
#                    RELAY_CERT and RELAY_KEY are set)
#   RELAY_CERT       certificate file (PEM) instead of Let's Encrypt
#   RELAY_KEY        its private key
#   RELAY_STAGING    1: Let's Encrypt staging server (for trying things out)
set -eu

config="${RELAY_CONFIG:-/data/relay.toml}"

if [ ! -f "$config" ]; then
    : "${RELAY_HOSTNAME:?set RELAY_HOSTNAME to the DNS name of the relay, or mount a config at $config}"
    config=/tmp/relay.toml
    {
        echo 'enable_relay = true'
        echo 'http_bind_addr = "[::]:8080"'
        echo 'enable_quic_addr_discovery = true'
        echo 'enable_metrics = false'
        echo '[tls]'
        echo 'https_bind_addr = "[::]:8443"'
        echo 'quic_bind_addr = "[::]:7842"'
        echo "hostname = \"$RELAY_HOSTNAME\""
        if [ -n "${RELAY_CERT:-}" ] || [ -n "${RELAY_KEY:-}" ]; then
            : "${RELAY_CERT:?RELAY_KEY is set, RELAY_CERT is not}"
            : "${RELAY_KEY:?RELAY_CERT is set, RELAY_KEY is not}"
            echo 'cert_mode = "Manual"'
            echo "manual_cert_path = \"$RELAY_CERT\""
            echo "manual_key_path = \"$RELAY_KEY\""
        else
            : "${RELAY_CONTACT:?set RELAY_CONTACT to an e-mail address for Let's Encrypt, or RELAY_CERT and RELAY_KEY}"
            echo 'cert_mode = "LetsEncrypt"'
            echo "contact = \"$RELAY_CONTACT\""
            echo 'cert_dir = "/data/certs"'
            if [ "${RELAY_STAGING:-0}" = 1 ]; then
                echo 'prod_tls = false'
            else
                echo 'prod_tls = true'
            fi
        fi
    } > "$config"
    mkdir -p /data/certs
fi

exec iroh-relay --config-path "$config" "$@"
