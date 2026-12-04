# iZone: common tasks. Run `just` to list them.
#
#   just up          set up anything missing (controller address, port), then start the web UI in Docker
#   just fresh       start over: remove the container and data volume (password, weather location), rebuild, start
#   just clean       remove everything: container, image, data volume (web password), .env, local web data, build output

set shell := ["bash", "-euo", "pipefail", "-c"]

# List available tasks
default:
    @just --list --unsorted

# Set up anything missing, then build and start the web UI in Docker
up: _ensure-env
    docker compose up -d --build
    @just _wait

# Start over in Docker: remove the container and its data volume (web password, weather location), then rebuild and start
fresh: _ensure-env
    #!/usr/bin/env bash
    set -euo pipefail
    echo "This removes the izone-web container and its data volume: your web password and saved weather location."
    echo "Then it rebuilds from the current code and starts again (you'll choose a new Settings password in the browser)."
    read -rp "Continue? [y/N] " ok
    [[ "$ok" =~ ^[Yy]([Ee][Ss])?$ ]] || { echo "Cancelled. Nothing was removed."; exit 0; }
    # -v removes the project's named volume (izone_izone-data), whatever the project is called.
    docker compose down -v
    docker compose up -d --build
    just _wait

# Set the controller address and web port (saved in .env, which docker compose reads)
configure:
    #!/usr/bin/env bash
    set -euo pipefail
    cur_ip=$(grep -s '^IZONE_IP=' .env | cut -d= -f2- || true)
    cur_port=$(grep -s '^IZONE_WEB_PORT=' .env | cut -d= -f2- || true)
    read -rp "iZone controller address [${cur_ip:-http://192.168.1.50}]: " ip
    ip=${ip:-${cur_ip:-http://192.168.1.50}}
    [[ "$ip" =~ ^https?:// ]] || ip="http://$ip"
    while true; do
      read -rp "Web UI port [${cur_port:-8080}]: " port
      port=${port:-${cur_port:-8080}}
      [[ "$port" =~ ^[0-9]+$ ]] && (( port >= 1 && port <= 65535 )) && break
      echo "Enter a number from 1 to 65535."
    done
    printf 'IZONE_IP=%s\nIZONE_WEB_PORT=%s\n' "$ip" "$port" > .env
    echo "✓ Saved to .env (controller $ip, port $port)"

# Stop the web UI (keeps your web password)
down:
    docker compose down

# Restart the web UI
restart:
    docker compose restart
    @just _wait

# Follow the web UI logs
logs:
    docker compose logs -f

# Show whether the web UI is running
status:
    @docker compose ps
    @just _url

# Forget the Settings password; the next person to open Settings chooses a new one
reset-password:
    docker compose exec izone-web izone web reset-password -y

# Build the CLI (release)
build:
    cargo build --release

# Run the tests
test:
    cargo test

# Remove EVERYTHING: container, image, data volume (web password + key), .env, local web data, build output
clean:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "This removes:"
    echo "  - the izone-web container, its image and the data volume (your web password and its key)"
    echo "  - .env (controller address and port)"
    echo "  - anything 'izone web' stored on this computer outside Docker (service, password, key)"
    echo "  - the build output (target/)"
    echo "It keeps the source code."
    read -rp "Continue? [y/N] " ok
    [[ "$ok" =~ ^[Yy]([Ee][Ss])?$ ]] || { echo "Cancelled. Nothing was removed."; exit 0; }
    docker compose down -v --rmi local --remove-orphans || true
    rm -f .env && echo "✓ removed .env"
    if [[ -x target/release/izone ]]; then bin=target/release/izone
    elif [[ -x target/debug/izone ]]; then bin=target/debug/izone
    else bin=""; fi
    if [[ -n "$bin" ]]; then "$bin" web uninstall -y || true; fi
    cargo clean && echo "✓ removed target/"
    echo "✓ Clean."

# Same as clean
uninstall: clean

# --- helpers ---------------------------------------------------------------

_ensure-env:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! grep -qs '^IZONE_IP=' .env; then just configure; fi

_url:
    #!/usr/bin/env bash
    port=$(grep -s '^IZONE_WEB_PORT=' .env | cut -d= -f2- || true)
    echo "Web UI: http://localhost:${port:-8080}"

_wait:
    #!/usr/bin/env bash
    set -uo pipefail
    port=$(grep -s '^IZONE_WEB_PORT=' .env | cut -d= -f2- || true); port=${port:-8080}
    for _ in $(seq 1 30); do
      if curl -fs -o /dev/null "http://localhost:$port/api/auth/status"; then
        echo "✓ iZone web UI is running: http://localhost:$port"
        if curl -fs "http://localhost:$port/api/auth/status" | grep -q '"setup_required":true'; then
          echo "  No Settings password is set yet: open Settings now and choose one."
        fi
        exit 0
      fi
      sleep 1
    done
    echo "The web UI didn't come up. Recent logs:" >&2
    docker compose logs --tail 20 >&2
    exit 1
