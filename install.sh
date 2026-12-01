#!/bin/sh
# WireShock installer for Linux with Docker Compose v2.
set -eu
umask 077

fail() {
    printf 'WireShock: %s\n' "$*" >&2
    exit 1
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
    printf 'Domain for HTTPS (e.g. mail.example.com), or press Enter for localhost: '
    if ! IFS= read -r domain </dev/tty; then
        fail 'Run the installer in an interactive terminal.'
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
        public_url=https://$domain
    else
        public_url=http://localhost:8080
    fi
    setup_code=$(od -An -N24 -tx1 /dev/urandom | tr -d '[:space:]')
    [ "${#setup_code}" -eq 48 ] || fail 'Could not generate a setup code.'
    {
        printf 'WIRESHOCK_DOMAIN=%s\n' "$domain"
        printf 'WIRESHOCK_PUBLIC_URL=%s\n' "$public_url"
        printf 'WIRESHOCK_SETUP_CODE=%s\n' "$setup_code"
    } > installer.env.tmp
    mv -- installer.env.tmp installer.env
fi

# Keep the first claim behind a setup code even when Caddy is already online.
# Clear inherited settings so the persistent install config remains authoritative.
unset WIRESHOCK_DOMAIN WIRESHOCK_PUBLIC_URL WIRESHOCK_SETUP_CODE
domain=$(sed -n 's/^WIRESHOCK_DOMAIN=//p' installer.env)
public_url=$(sed -n 's/^WIRESHOCK_PUBLIC_URL=//p' installer.env)
setup_code=$(sed -n 's/^WIRESHOCK_SETUP_CODE=//p' installer.env)
[ "${#setup_code}" -eq 48 ] && [ -n "$public_url" ] || fail 'installer.env is incomplete.'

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
    environment:
      WIRESHOCK_DOMAIN: ${WIRESHOCK_DOMAIN:-localhost}
    command: ["caddy", "reverse-proxy", "--from", "https://${WIRESHOCK_DOMAIN:-localhost}", "--to", "wireshock:8080"]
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

printf '\nWireShock is running at %s.\n' "$public_url"
if [ -n "$domain" ]; then
    printf 'For HTTPS, point your DNS record at this server and allow inbound ports 80 and 443.\n'
else
    printf 'For remote access, forward port 8080 over SSH, then open the localhost address in your browser.\n'
fi
if [ "$needs_setup" = true ]; then
    printf 'Open the address above to create your administrator account.\nSetup code: %s\n' "$setup_code"
fi
printf 'Installation directory: %s\n' "$install_dir"
