# iZone: common tasks. Run `just` to list them.
#
#   just up          set up anything missing (controller address, port, database passwords), then start in Docker
#   just fresh       start over: remove the containers and volumes (password, saved locations), rebuild, start
#   just clean       remove containers, image, volumes, local web data and build output (keeps the metrics)
#   just grafana     where the dashboards are (just dashboards regenerates them)
#   just backup-metrics / just delete-metrics
#   just install     build and install the izone command (~/.cargo/bin or ~/.local/bin; asks before sudo)
#   just uninstall   remove everything izone installed, except the metrics
#
# Metrics live in data/postgres (or IZONE_DATA_DIR in .env). Only `just delete-metrics` removes them.

set shell := ["bash", "-euo", "pipefail", "-c"]

# List available tasks
default:
    @just --list --unsorted

# Set up anything missing, then build and start the web UI in Docker
up: _ensure-env
    docker compose up -d --build
    @just _sync-db-passwords
    @just _wait
    @just _first-login

# Start over in Docker: remove the containers and volumes (Settings password, saved locations), then rebuild and start
fresh: _ensure-env
    #!/usr/bin/env bash
    set -euo pipefail
    echo "This removes the containers and their volumes: your Settings password, saved weather location and inverter,"
    echo "the automation switch, and Grafana's users and preferences. The metrics in data/ are kept."
    echo "Then it rebuilds from the current code and starts again (you'll choose a new Settings password in the browser)."
    read -rp "Continue? [y/N] " ok
    [[ "$ok" =~ ^[Yy]([Ee][Ss])?$ ]] || { echo "Cancelled. Nothing was removed."; exit 0; }
    # -v removes the project's named volume (izone_izone-data), whatever the project is called.
    docker compose down -v
    docker compose up -d --build
    just _sync-db-passwords
    just _wait
    just _first-login

# Set the controller address and web port (saved in .env, which docker compose reads)
configure:
    #!/usr/bin/env bash
    set -euo pipefail
    cur_ip=$(grep -s '^IZONE_IP=' .env | cut -d= -f2- || true)
    cur_port=$(grep -s '^IZONE_WEB_PORT=' .env | cut -d= -f2- || true)
    if [[ -z "$cur_ip" ]]; then
      cur_ip=$(just _discover)
      [[ -n "$cur_ip" ]] && echo "Found an iZone controller on your network: $cur_ip"
    fi
    while true; do
      if [[ -n "$cur_ip" ]]; then read -rp "iZone controller address [$cur_ip]: " ip; else read -rp "iZone controller address: " ip; fi
      ip=${ip:-$cur_ip}
      [[ -n "$ip" ]] && break
      echo "Enter the controller's IP address (izone discover looks for it)."
    done
    [[ "$ip" =~ ^https?:// ]] || ip="http://$ip"
    while true; do
      read -rp "Web UI port [${cur_port:-8080}]: " port
      port=${port:-${cur_port:-8080}}
      [[ "$port" =~ ^[0-9]+$ ]] && (( port >= 1 && port <= 65535 )) && break
      echo "Enter a number from 1 to 65535."
    done
    # Update just these two keys: .env also holds the database passwords, which must be kept.
    touch .env && chmod 600 .env
    for kv in "IZONE_IP=$ip" "IZONE_WEB_PORT=$port"; do
      k=${kv%%=*}
      grep -v "^$k=" .env > .env.tmp || true
      printf '%s\n' "$kv" >> .env.tmp
      mv .env.tmp .env
    done
    chmod 600 .env
    echo "✓ Saved to .env (controller $ip, port $port)"

# Show the Grafana address and login (the admin password is in .env)
grafana:
    #!/usr/bin/env bash
    port=$(grep -s '^GRAFANA_PORT=' .env | cut -d= -f2- || true)
    echo "Grafana: http://localhost:${port:-3000}  (viewing needs no login; to edit: user admin, password GRAFANA_ADMIN_PASSWORD in .env)"

# Regenerate the Grafana dashboards from contrib/grafana/dashboards.py (Grafana reloads them within a minute)
dashboards:
    python3 contrib/grafana/dashboards.py

# Save a backup of the metrics database to data/backups/
backup-metrics:
    #!/usr/bin/env bash
    set -euo pipefail
    dir=$(grep -s '^IZONE_DATA_DIR=' .env | cut -d= -f2- || true); dir="${dir:-./data}/backups"
    mkdir -p "$dir"
    f="$dir/izone-metrics-$(date +%Y%m%d-%H%M%S).dump"
    docker compose exec -T timescaledb pg_dump -U izone -d izone -Fc > "$f"
    echo "✓ Backup saved: $f ($(du -h "$f" | cut -f1))"

# Delete ALL metrics history (asks you to type DELETE)
delete-metrics:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "This permanently deletes all metrics history in the database (data/postgres). Backups in data/backups are kept."
    read -rp "Type DELETE to continue: " ok
    [[ "$ok" == "DELETE" ]] || { echo "Cancelled. Nothing was removed."; exit 0; }
    docker compose rm -sf timescaledb
    # The files belong to the database's user, so remove them from inside its image.
    docker compose run --rm --no-deps --entrypoint sh timescaledb -c 'rm -rf /var/lib/postgresql/data/* /var/lib/postgresql/data/.[!.]* 2>/dev/null || true'
    docker compose up -d timescaledb
    echo "✓ Metrics deleted. izone creates the tables again when it reconnects."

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

# Remove containers, image, volumes (Settings password + key), local web data, build output. Keeps the metrics.
clean:
    #!/usr/bin/env bash
    set -euo pipefail
    dir=$(grep -s '^IZONE_DATA_DIR=' .env | cut -d= -f2- || true); dir="${dir:-./data}"
    keep_env=no; [[ -n "$(ls -A "$dir/postgres" 2>/dev/null)" ]] && keep_env=yes
    echo "This removes:"
    echo "  - the containers, the izone image and the volumes (your Settings password and its key, Grafana's users)"
    if [[ $keep_env == yes ]]; then
      echo "  - (not .env: it holds the passwords for the metrics database in $dir/postgres, which is kept)"
    else
      echo "  - .env (controller address, port and database passwords)"
    fi
    echo "  - anything 'izone web' stored on this computer outside Docker (service, password, key)"
    echo "  - the build output (target/)"
    echo "It keeps the source code and the metrics history (just delete-metrics removes that)."
    read -rp "Continue? [y/N] " ok
    [[ "$ok" =~ ^[Yy]([Ee][Ss])?$ ]] || { echo "Cancelled. Nothing was removed."; exit 0; }
    # Removing containers doesn't need the real passwords; stand-ins let Compose run even without them.
    IZONE_IP=- POSTGRES_PASSWORD=- GRAFANA_DB_PASSWORD=- GRAFANA_ADMIN_PASSWORD=- \
      docker compose down -v --rmi local --remove-orphans || true
    if [[ $keep_env == no ]]; then rm -f .env && echo "✓ removed .env"; fi
    if [[ -x target/release/izone ]]; then bin=target/release/izone
    elif [[ -x target/debug/izone ]]; then bin=target/debug/izone
    else bin=""; fi
    if [[ -n "$bin" ]]; then "$bin" web uninstall -y || true; fi
    cargo clean && echo "✓ removed target/"
    echo "✓ Clean."

# Where: ~/.cargo/bin (cargo install) or ~/.local/bin if on PATH, else /usr/local/bin (asks before sudo).
# Build and install the izone command (or into a folder: just install ~/bin)
install dest="":
    #!/usr/bin/env bash
    set -euo pipefail
    on_path() { case ":$PATH:" in *":$1:"*) return 0 ;; esac; return 1; }
    cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
    local_bin="$HOME/.local/bin"
    if [[ -n "{{dest}}" ]]; then target="{{dest}}"
    elif command -v cargo >/dev/null && on_path "$cargo_bin"; then target=cargo
    elif on_path "$local_bin"; then target="$local_bin"
    else target=/usr/local/bin
    fi
    if [[ $target == cargo ]]; then
      echo "Installing with cargo install (to $cargo_bin; the first build takes a few minutes)…"
      cargo install --path . --locked --force --quiet
      installed="$cargo_bin/izone"
    else
      echo "Building (release; the first build takes a few minutes)…"
      cargo build --release --locked --quiet
      mkdir -p "$target" 2>/dev/null || true
      if [[ -w "$target" ]]; then
        install -m 755 target/release/izone "$target/izone"
      else
        echo "$target needs administrator rights (neither $cargo_bin nor $local_bin is on your PATH)."
        read -rp "Install to $target with sudo? [y/N] " ok
        if ! [[ "$ok" =~ ^[Yy]([Ee][Ss])?$ ]]; then
          echo "Cancelled. Or add $local_bin to your PATH and run 'just install' again (no sudo needed)."
          exit 1
        fi
        sudo install -m 755 target/release/izone "$target/izone"
      fi
      installed="$target/izone"
    fi
    echo "✓ Installed $installed ($("$installed" --version))"
    first=$(command -v izone || true)
    if [[ -z "$first" ]]; then
      echo "Note: $(dirname "$installed") isn't on your PATH, so 'izone' won't be found. Add it to your PATH."
    elif [[ "$(realpath "$first")" != "$(realpath "$installed")" ]]; then
      echo "Note: another izone comes first on your PATH: $first ($("$first" --version 2>/dev/null || echo "unknown version"))."
      echo "      Remove it, or put $(dirname "$installed") earlier in your PATH. ('just uninstall' removes every copy.)"
    fi

# Removes: containers, images, volumes, ~/.config/izone (settings, Settings password),
# caches and every installed izone command. Keeps data/ (metrics, backups), target/ (quick reinstall), and .env while
# metrics exist (it holds their passwords).
# Remove everything izone installed, except the metrics
uninstall:
    #!/usr/bin/env bash
    set -euo pipefail
    data=$(grep -s '^IZONE_DATA_DIR=' .env | cut -d= -f2- || true); data="${data:-./data}"
    keep_env=no; [[ -n "$(ls -A "$data/postgres" 2>/dev/null)" ]] && keep_env=yes
    if [[ "$(uname)" == Darwin ]]; then
      cfg="$HOME/Library/Application Support/izone"; share="$cfg"; cache="$HOME/Library/Caches/izone"
    else
      cfg="${XDG_CONFIG_HOME:-$HOME/.config}/izone"; share="${XDG_DATA_HOME:-$HOME/.local/share}/izone"; cache="${XDG_CACHE_HOME:-$HOME/.cache}/izone"
    fi
    cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
    # Every izone command: those on PATH plus the usual install places.
    mapfile -t bins < <({ type -aP izone 2>/dev/null || true
      for d in "$cargo_bin" "$HOME/.local/bin" /usr/local/bin /usr/bin; do [[ -x "$d/izone" ]] && echo "$d/izone"; done
    } | while read -r b; do realpath "$b"; done | awk '!seen[$0]++')
    echo "This removes:"
    echo "  - the izone containers, their images and volumes (Settings password, saved locations, Grafana's users)"
    echo "  - a local izone-web systemd service left by an older version, if any"
    echo "  - settings and caches: $cfg, $cache, $share"
    if ((${#bins[@]})); then for b in "${bins[@]}"; do echo "  - the izone command: $b"; done; else echo "  - (no installed izone command found)"; fi
    [[ $keep_env == no ]] && echo "  - .env"
    echo "It keeps: $data/ (metrics and backups)$([[ $keep_env == yes ]] && echo ", .env (the metrics' passwords)"), the source code and the build output (target/, for a quick reinstall)."
    read -rp "Continue? [y/N] " ok
    [[ "$ok" =~ ^[Yy]([Ee][Ss])?$ ]] || { echo "Cancelled. Nothing was removed."; exit 0; }

    # 1. Containers, images (built and downloaded), volumes. The metrics in $data/ are a folder, not a volume.
    IZONE_IP=- POSTGRES_PASSWORD=- GRAFANA_DB_PASSWORD=- GRAFANA_ADMIN_PASSWORD=- \
      docker compose down -v --rmi all --remove-orphans 2>/dev/null && echo "✓ removed containers, images and volumes" || true
    # 2. The service, Settings password and key, while an izone command still exists to do it.
    for b in "${bins[@]}" target/release/izone target/debug/izone; do
      if [[ -x "$b" ]] && "$b" web uninstall -y >/dev/null 2>&1; then echo "✓ removed the web service and Settings password"; break; fi
    done
    # 3. Settings and caches. Unsent metrics waiting in the spool are kept.
    for d in "$cfg" "$cache"; do
      [[ "$d" == */izone && -e "$d" ]] && rm -rf "$d" && echo "✓ removed $d"
    done
    if [[ "$share" != "$cfg" && "$share" == */izone && -e "$share" ]]; then
      if [[ -n "$(ls -A "$share/metrics-spool" 2>/dev/null)" ]]; then
        find "$share" -mindepth 1 -maxdepth 1 ! -name metrics-spool -exec rm -rf {} + && echo "✓ removed $share (kept unsent metrics in $share/metrics-spool)"
      else
        rm -rf "$share" && echo "✓ removed $share"
      fi
    fi
    # 4. The izone commands.
    # Physical path of cargo's bin folder (portable: macOS realpath has no -m).
    cargo_bin_real=$( (CDPATH= cd "$cargo_bin" 2>/dev/null && pwd -P) || printf '%s' "$cargo_bin")
    for b in "${bins[@]}"; do
      dir=$(dirname "$b")
      if [[ "$dir" == "$cargo_bin_real" ]] && command -v cargo >/dev/null && cargo install --list | grep -q '^izone '; then
        cargo uninstall izone --quiet && echo "✓ removed $b (cargo uninstall)"
      elif [[ "$dir" == /usr/bin ]] && command -v dpkg >/dev/null && dpkg -S "$b" >/dev/null 2>&1; then
        echo "  kept $b: it belongs to a system package (remove it with your package manager)"
      elif [[ -w "$dir" ]]; then
        rm -f "$b" && echo "✓ removed $b"
      else
        read -rp "Remove $b with sudo? [y/N] " ok
        if [[ "$ok" =~ ^[Yy]([Ee][Ss])?$ ]]; then sudo rm -f "$b" && echo "✓ removed $b"; else echo "  kept $b"; fi
      fi
    done
    # 5. .env (the build output in target/ is kept, so reinstalling is quick; just clean removes it).
    if [[ $keep_env == no ]]; then rm -f .env && echo "✓ removed .env"; fi
    echo "✓ Uninstalled. Kept: $data/$([[ $keep_env == yes ]] && echo " and .env")."

# --- helpers ---------------------------------------------------------------

_ensure-env:
    #!/usr/bin/env bash
    set -euo pipefail
    # First run: find the controller on the network and use it without asking (just configure
    # changes it); ask only if nothing answers.
    if ! grep -qs '^IZONE_IP=' .env; then
      found=$(just _discover)
      if [[ -n "$found" ]]; then
        touch .env
        grep -v '^IZONE_IP=' .env > .env.tmp || true; printf 'IZONE_IP=%s\n' "$found" >> .env.tmp; mv .env.tmp .env
        grep -qs '^IZONE_WEB_PORT=' .env || printf 'IZONE_WEB_PORT=8080\n' >> .env
        echo "✓ Found your iZone controller at $found (change it with: just configure)"
      else
        echo "No iZone controller answered on the network."
        just configure
      fi
    fi
    # Database and Grafana passwords: created once, kept in .env (gitignored, readable only by you).
    # .env is the source of truth: each start sets them in the database (_sync-db-passwords), so an
    # existing database (whose files only the database can read) follows .env too.
    dir=$(grep -s '^IZONE_DATA_DIR=' .env | cut -d= -f2- || true); dir="${dir:-./data}"
    for k in POSTGRES_PASSWORD GRAFANA_DB_PASSWORD GRAFANA_ADMIN_PASSWORD; do
      if ! grep -qs "^$k=" .env; then
        printf '%s=%s\n' "$k" "$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')" >> .env
        echo "✓ created $k in .env"
        # Show the Grafana login once, after this first start.
        [[ $k == GRAFANA_ADMIN_PASSWORD ]] && mkdir -p "$dir" && touch "$dir/.grafana-first-login"
      fi
    done
    # This computer's time zone, for "per day" figures on the dashboards and weather place matches.
    if ! grep -qs '^TZ=' .env; then
      tz=$(timedatectl show -p Timezone --value 2>/dev/null || true)
      [[ -n "$tz" ]] || tz=$(readlink /etc/localtime 2>/dev/null | sed -n 's|.*zoneinfo/||p')
      if [[ -n "$tz" ]]; then printf 'TZ=%s\n' "$tz" >> .env; echo "✓ time zone $tz saved in .env"; fi
    fi
    chmod 600 .env
    mkdir -p "$dir"

# Find the iZone controller on the network (prints its URL, or nothing). Uses izone if a version
# with `discover` is available, else the same broadcast in Python.
_discover:
    #!/usr/bin/env bash
    set -uo pipefail
    for bin in target/release/izone target/debug/izone "$(command -v izone || true)"; do
      [[ -n "$bin" && -x "$bin" ]] || continue
      if out=$("$bin" discover --env 2>/dev/null) || [[ -n "$out" ]]; then
        ip=$(printf '%s\n' "$out" | sed -n 's/^IZONE_IP=//p' | head -1)
        [[ -n "$ip" ]] && { echo "$ip"; exit 0; }
      fi
    done
    command -v python3 >/dev/null || exit 0
    python3 -I -c '
    import ipaddress, socket
    def answer(s):
        try:
            reply = s.recvfrom(1024)[0].decode(errors="ignore").split(",")
        except OSError:
            return None
        ip = [p[3:] for p in reply if p.startswith("IP_")]
        return "http://" + ip[0] if reply[0].startswith("ASPort_") and ip else None
    # 1. Broadcast (the normal way).
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    s.settimeout(2)
    found = None
    try:
        s.sendto(b"IASD", ("255.255.255.255", 12107))
        found = answer(s)
    except OSError:
        pass
    # 2. Fallback, only if nothing answered: ask each address of this /24 network from a fresh
    #    socket (a firewall blocking incoming connections drops replies to a broadcast).
    if not found:
        try:
            probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            probe.connect(("1.1.1.1", 53))
            me = probe.getsockname()[0]
            probe.close()
            if ipaddress.ip_address(me).is_private:
                s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                s.settimeout(2)
                for host in ipaddress.ip_network(me + "/24", strict=False).hosts():
                    if str(host) != me:
                        try:
                            s.sendto(b"IASD", (str(host), 12107))
                        except OSError:
                            pass
                found = answer(s)
        except OSError:
            pass
    if found:
        print(found)
    '

# After the first start: show the Grafana login once.
_first-login:
    #!/usr/bin/env bash
    dir=$(grep -s '^IZONE_DATA_DIR=' .env | cut -d= -f2- || true); dir="${dir:-./data}"
    [[ -f "$dir/.grafana-first-login" ]] || exit 0
    gport=$(grep -s '^GRAFANA_PORT=' .env | cut -d= -f2- || true)
    pw=$(grep -s '^GRAFANA_ADMIN_PASSWORD=' .env | cut -d= -f2- || true)
    echo "✓ Grafana: http://localhost:${gport:-3000}  (open to view; to edit, user: admin  password: $pw)"
    echo "  (saved in .env as GRAFANA_ADMIN_PASSWORD; shown only this once; 'just grafana' shows where it is)"
    rm -f "$dir/.grafana-first-login"

_url:
    #!/usr/bin/env bash
    port=$(grep -s '^IZONE_WEB_PORT=' .env | cut -d= -f2- || true)
    echo "Web UI: http://localhost:${port:-8080}"
    gport=$(grep -s '^GRAFANA_PORT=' .env | cut -d= -f2- || true)
    echo "Grafana: http://localhost:${gport:-3000}"

# Make the database's passwords match .env (Postgres only applies them when it first creates the
# database). Runs inside the container, where local connections need no password; the values
# come from the container's environment, so they never appear on a command line.
_sync-db-passwords:
    #!/usr/bin/env bash
    set -uo pipefail
    for _ in $(seq 1 60); do
      docker compose exec -T timescaledb pg_isready -q -U izone -d izone 2>/dev/null && break
      sleep 1
    done
    docker compose exec -T timescaledb sh -c 'psql -q -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" \
        -v pw="$POSTGRES_PASSWORD" -v gpw="$GRAFANA_DB_PASSWORD" -v db="$POSTGRES_DB" -v owner="$POSTGRES_USER"' <<'SQL' \
      || { echo "Couldn't update the database passwords. Recent database logs:" >&2; docker compose logs --tail 20 timescaledb >&2; exit 1; }
    ALTER ROLE :"owner" PASSWORD :'pw';
    SELECT NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'grafana_reader') AS missing \gset
    \if :missing
      CREATE ROLE grafana_reader LOGIN;
      GRANT CONNECT ON DATABASE :"db" TO grafana_reader;
      GRANT USAGE ON SCHEMA public TO grafana_reader;
      GRANT SELECT ON ALL TABLES IN SCHEMA public TO grafana_reader;
      ALTER DEFAULT PRIVILEGES FOR ROLE :"owner" IN SCHEMA public GRANT SELECT ON TABLES TO grafana_reader;
    \endif
    ALTER ROLE grafana_reader PASSWORD :'gpw';
    SQL
    echo "✓ database passwords match .env"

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
