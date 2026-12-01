#!/bin/sh
# WireShock installer for Linux with Docker Compose v2.
set -eu
umask 077

fail() {
    printf 'WireShock: %s\n' "$*" >&2
    exit 1
}

requested_domain=
requested_ip=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --domain|--public-ip)
            [ "$#" -ge 2 ] && [ -n "$2" ] || fail "$1 needs a value."
            if [ "$1" = --domain ]; then requested_domain=$2; else requested_ip=$2; fi
            shift 2
            ;;
        -h|--help)
            printf 'Usage: sh install.sh [--domain mail.example.com [--public-ip PUBLIC_IPV4]]\n'
            exit 0
            ;;
        *) fail "Unknown option: $1. Run with --help for usage." ;;
    esac
done

validate_ip() {
    printf '%s\n' "$1" | awk -F. '
        NF == 4 && /^[0-9.]+$/ {
            for (i = 1; i <= 4; i++)
                if ($i !~ /^(0|[1-9][0-9]*)$/ || $i > 255) exit 1
            if ($1 == 0 || $1 == 10 || $1 == 127 || $1 >= 224 ||
                ($1 == 100 && $2 >= 64 && $2 <= 127) ||
                ($1 == 169 && $2 == 254) ||
                ($1 == 172 && $2 >= 16 && $2 <= 31) ||
                ($1 == 192 && $2 == 168) ||
                ($1 == 198 && ($2 == 18 || $2 == 19))) exit 1
            valid = 1
        }
        END { if (!valid) exit 1 }
    ' || fail 'Enter a public static IPv4 address. For an IPv6-only server, leave this blank and configure an AAAA record.'
}

[ "$(uname -s)" = Linux ] || fail 'This installer runs on Linux.'
case "$(uname -m)" in
    x86_64|aarch64|arm64) ;;
    *) fail 'Use an x86-64 or ARM64 Linux host.' ;;
esac
for program in curl docker tar od tr awk sed mktemp; do
    command -v "$program" >/dev/null 2>&1 || fail "Install $program and run this command again."
done
docker compose version >/dev/null 2>&1 || fail 'Install the Docker Compose v2 plugin and try again.'
docker info >/dev/null 2>&1 || fail 'Start Docker and run this command from an account that can use Docker.'

install_dir=${WIRESHOCK_INSTALL_DIR:-"${XDG_DATA_HOME:-$HOME/.local/share}/wireshock"}
mkdir -p -- "$install_dir"
cd -- "$install_dir"
install_dir=$(pwd -P)
mkdir .install-lock 2>/dev/null || fail "Another install is running, or $install_dir/.install-lock remains from an interrupted install."
work_dir=
cleanup() {
    if [ -n "$work_dir" ]; then rm -rf -- "$work_dir"; fi
    rmdir .install-lock
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
work_dir=$(mktemp -d)

if [ ! -e installer.env ]; then
    domain=$requested_domain
    public_ip=$requested_ip
    if [ -z "$domain" ]; then
        [ -z "$public_ip" ] || fail 'Use --domain together with --public-ip.'
        printf 'Domain for HTTPS (e.g. mail.example.com), or press Enter for localhost: '
        if ! IFS= read -r domain </dev/tty; then
            fail 'Run in an interactive terminal or pass --domain.'
        fi
    fi
    if [ -n "$domain" ]; then
        if ! printf '%s\n' "$domain" | awk '
            length <= 253 && /^[A-Za-z0-9.-]+$/ && /\.[A-Za-z]*[A-Za-z][A-Za-z0-9-]*$/ {
                count = split($0, labels, ".")
                for (i = 1; i <= count; i++)
                    if (length(labels[i]) > 63 || labels[i] !~ /^[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?$/) exit 1
                valid = 1
            }
            END { if (!valid) exit 1 }
        '; then
            fail 'Enter a DNS hostname such as mail.example.com, without https://, a port, or a path.'
        fi
        domain=$(printf '%s' "$domain" | tr '[:upper:]' '[:lower:]')
        case "$domain" in
            *.localhost|*.local|*.internal|*.home.arpa|*.invalid|*.test|*.example)
                fail 'Enter a public DNS hostname for automatic HTTPS.'
                ;;
        esac
        if [ -z "$requested_domain" ]; then
            printf 'Public static IPv4 (press Enter to skip the DNS record check): '
            IFS= read -r public_ip </dev/tty || fail 'Could not read the public IPv4 address.'
        fi
        public_url=https://$domain
    else
        public_url=http://localhost:8080
    fi
    if [ -n "$public_ip" ]; then validate_ip "$public_ip"; fi
    setup_code=$(od -An -N24 -tx1 /dev/urandom | tr -d '[:space:]')
    [ "${#setup_code}" -eq 48 ] || fail 'Could not generate a setup code.'
    {
        printf 'WIRESHOCK_PUBLIC_URL=%s\n' "$public_url"
        printf 'WIRESHOCK_INSTALL_PUBLIC_IP=%s\n' "$public_ip"
        printf 'WIRESHOCK_SETUP_CODE=%s\n' "$setup_code"
    } > installer.env.tmp
    mv -- installer.env.tmp installer.env
fi

# Keep the first claim behind a setup code even when Caddy is already online.
# Clear inherited settings so the persistent install config remains authoritative.
unset WIRESHOCK_DOMAIN WIRESHOCK_PUBLIC_URL WIRESHOCK_SETUP_CODE
public_url=$(sed -n 's/^WIRESHOCK_PUBLIC_URL=//p' installer.env)
case "$public_url" in
    https://*) domain=${public_url#https://} ;;
    http://localhost:8080) domain= ;;
    *) fail 'installer.env is missing a valid WireShock URL.' ;;
esac
public_ip=$(sed -n 's/^WIRESHOCK_INSTALL_PUBLIC_IP=//p' installer.env)
if [ -n "$requested_domain" ] && [ "$(printf '%s' "$requested_domain" | tr '[:upper:]' '[:lower:]')" != "$domain" ]; then
    fail 'This installation already has a different URL. Changing origins requires migrating existing passkeys.'
fi
if [ -n "$requested_ip" ]; then
    [ -n "$domain" ] || fail 'Use a domain to configure a public IP.'
    validate_ip "$requested_ip"
    public_ip=$requested_ip
fi
setup_code=$(sed -n 's/^WIRESHOCK_SETUP_CODE=//p' installer.env)
[ "${#setup_code}" -eq 48 ] && [ -n "$public_url" ] || fail 'installer.env is incomplete.'

if [ -n "$domain" ]; then
    printf '\nPoint the DNS records for %s at this server and allow inbound TCP ports 80 and 443.\n' "$domain"
    if [ -n "$public_ip" ]; then
        printf 'DNS record: %s  A  %s\n' "$domain" "$public_ip"
        if command -v getent >/dev/null 2>&1; then
            resolved_ips=$(getent ahostsv4 "$domain" | awk '$2 == "STREAM" { print $1 }')
            if [ "$resolved_ips" = "$public_ip" ]; then
                printf 'DNS A record matches the address you entered.\n'
            else
                printf 'DNS is pending: this server does not resolve %s exclusively to %s yet.\n' "$domain" "$public_ip"
            fi
        fi
    fi
fi

cat > compose.yaml.tmp <<'YAML'
name: wireshock-linux

services:
  wireshock:
    image: wireshock-self-hosted:local
    restart: unless-stopped
    init: true
    environment:
      WIRESHOCK_PUBLIC_URL: ${WIRESHOCK_PUBLIC_URL:?}
      WIRESHOCK_SETUP_CODE: ${WIRESHOCK_SETUP_CODE:?}
      WIRESHOCK_SIGNUPS: invite
    ports:
      - "127.0.0.1:8080:8080"
    volumes:
      - wireshock-data:/data

  caddy:
    image: caddy:2
    profiles: ["tls"]
    restart: unless-stopped
    depends_on:
      wireshock:
        condition: service_healthy
    command: ["caddy", "reverse-proxy", "--from", "${WIRESHOCK_PUBLIC_URL:?}", "--to", "wireshock:8080"]
    ports:
      - "80:80"
      - "443:443"
      - "443:443/udp"
    volumes:
      - caddy-data:/data
      - caddy-config:/config

volumes:
  wireshock-data:
  caddy-data:
  caddy-config:
YAML
mv -- compose.yaml.tmp compose.yaml

# Pull the first installer-compatible image. Build from source if the
# registry package is unavailable or the current image has yet to publish.
installer_image=ghcr.io/fridev/wireshock:linux-installer
if docker pull "$installer_image"; then
    docker tag "$installer_image" wireshock-self-hosted:local
else
    printf '\nDownloading WireShock source…\n'
    curl --proto '=https' -fsSL --retry 3 \
        https://codeload.github.com/FriDev/wireshock/tar.gz/refs/heads/main \
        -o "$work_dir/source.tar.gz"
    tar -xzf "$work_dir/source.tar.gz" -C "$work_dir"
    printf 'Building WireShock. The first build can take several minutes.\n'
    docker build -t wireshock-self-hosted:local "$work_dir/wireshock-main"
fi

compose() {
    if [ -n "$domain" ]; then
        docker compose --project-name wireshock-linux --env-file installer.env --profile tls "$@"
    else
        docker compose --project-name wireshock-linux --env-file installer.env "$@"
    fi
}
if ! compose up -d --wait --wait-timeout 120 wireshock; then
    compose logs --tail 30 >&2 || true
    fail "WireShock could not start. Check the logs and rerun the installer from this terminal."
fi

if ! info=$(curl --noproxy "*" -fsS http://127.0.0.1:8080/api/info); then
    fail "Could not reach WireShock on local port 8080."
fi
case "$info" in
    *'"setup_code_required":true'*) needs_setup=true ;;
    *'"setup_required":false'*) needs_setup=false ;;
    *) fail 'The running server did not confirm setup-code support. Check port 8080 and rerun the installer.' ;;
esac

if [ -n "$domain" ] && ! compose up -d --wait --wait-timeout 120 caddy; then
    compose logs --tail 30 caddy >&2 || true
    fail 'The HTTPS proxy could not start. Check the logs and rerun the installer.'
fi

if [ -n "$domain" ]; then
    printf '\nWaiting up to 60 seconds for Caddy to obtain a trusted certificate…\n'
    if curl --noproxy '*' --proto '=https' --resolve "$domain:443:127.0.0.1" \
        --connect-timeout 3 --max-time 5 --retry 12 --retry-delay 4 --retry-max-time 55 \
        --retry-all-errors -fsS "$public_url/healthz" >/dev/null 2>&1; then
        printf 'HTTPS is ready. Open %s.\n' "$public_url"
    else
        printf 'HTTPS is pending at %s. Caddy will keep retrying.\n' "$public_url"
        printf 'Check the DNS records, remove any stale AAAA record, and confirm ports 80 and 443 reach this server.\n'
        printf 'Caddy logs: cd "%s" && docker compose --env-file installer.env --profile tls logs --tail 50 caddy\n' "$install_dir"
    fi
else
    printf '\nWireShock is running at %s.\n' "$public_url"
    printf 'For remote access, forward port 8080 over SSH, then open the localhost address in your browser.\n'
fi
if [ "$needs_setup" = true ]; then
    printf 'Use this setup code to create your administrator account: %s\n' "$setup_code"
fi
printf 'Installation directory: %s\n' "$install_dir"
