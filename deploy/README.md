# Deploying Napkin Canvas on Linux / Cloud VMs

`napkin-canvas` builds as a single headless Linux binary (its own HTML and CSS engine and CPU Skia, no X11/Wayland/Chromium/Electron) that serves:

- **Embedded multi-device Web UI** at `GET /` (Mac, Windows, Linux, iPad, iPhone — sign-in screen, project switcher, live SSE sync, Artboard Edit mode, vector PDF download)
- **HTTP + SSE collaboration API** at `POST /api/{op}` and `GET /api/events`
- **Unauthenticated health probe** at `GET /health` (`{"ok":true,...}`)

> **Native app vs. Web UI:** The native 120 fps Metal desktop app (`napkin open`) runs locally on macOS. When `napkin-canvas` runs on a Linux VM, every device (Mac, Windows, iPad, iPhone) connects through the embedded Web UI, which renders artboards server-side with the same engine.

---

## 1. Generate a strong access token

Whenever `NAPKIN_HOST` is non-loopback (such as `0.0.0.0` in Docker or on a VM), `napkin-canvas` requires `NAPKIN_TOKEN` (unless `NAPKIN_ALLOW_INSECURE_NO_AUTH=true` is explicitly set). Generate a 256-bit token:

```bash
openssl rand -hex 32
```

Create your environment file from the template:

```bash
cp deploy/.env.example deploy/.env
chmod 600 deploy/.env
```

Edit `deploy/.env` and paste the generated token into `NAPKIN_TOKEN`.

---

## 2. Choose a deployment option

### Option A: Tailscale Serve (fastest private cloud — recommended)

Zero open firewall ports, automatic HTTPS certificates, and private access across your Mac, Windows PC, iPad, and iPhone over your tailnet.

1. Start `napkin-canvas` bound to loopback `127.0.0.1:4318`:
   - **With Docker Compose** (already binds `127.0.0.1:4318:4318` by default):
     ```bash
     # In deploy/.env, set NAPKIN_TOKEN and optionally:
     # NAPKIN_PUBLIC_URL=https://<machine>.<tailnet>.ts.net
     docker compose up -d --build
     ```
   - **Or natively on the VM** (see [Option C](#option-c-bare-metal-ubuntu-2404-or-debian-13-or-newer--systemd), with `NAPKIN_HOST=127.0.0.1` in `/etc/napkin-canvas.env`).

2. Publish it privately on your tailnet with automatic TLS:
   ```bash
   tailscale serve --bg http://127.0.0.1:4318
   tailscale serve status
   ```

3. Set `NAPKIN_PUBLIC_URL=https://<machine>.<tailnet>.ts.net` in your `.env` and restart the container/service.

---

### Option B: Docker Compose + Caddy (public HTTPS domain)

Automatic Let's Encrypt TLS on a public domain with SSE streaming (`flush_interval -1`) and 64 MB upload support (`request_body { max_size 64MB }`).

1. Point your domain's DNS `A` (and/or `AAAA`) record to the VM's public IP and allow inbound TCP ports `80` and `443`.
2. Edit `deploy/.env`:
   ```dotenv
   NAPKIN_TOKEN=<output-of-openssl-rand-hex-32>
   NAPKIN_DOMAIN=canvas.example.com
   NAPKIN_PUBLIC_URL=https://canvas.example.com
   ```
3. Build and start both `canvas` and `caddy`:
   ```bash
   docker compose --profile https up -d --build
   ```
4. Verify health:
   ```bash
   curl -fsS https://canvas.example.com/health
   ```

> **Direct LAN / Tailscale IP without Caddy:** Keep the default `docker compose up -d --build` (no `--profile https`) and change `ports` in [`docker-compose.yml`](../docker-compose.yml) from `"127.0.0.1:4318:4318"` to `"4318:4318"`.

---

### Option C: Bare-metal Ubuntu 24.04 or Debian 13 (or newer) + systemd

1. **Install build dependencies (clang 16 or newer), runtime font libraries, and fonts:**
   ```bash
   sudo apt-get update
   sudo apt-get install -y --no-install-recommends \
     build-essential ca-certificates clang curl git \
     libfontconfig1 libfontconfig1-dev libfreetype6 libfreetype6-dev \
     xz-utils \
     fontconfig fonts-dejavu-core fonts-liberation fonts-noto-core
   sudo fc-cache -f
   ```

2. **Install Blood** (the version named in `workspace.blood`):
   ```bash
   curl -fsSLO https://github.com/anomalyco/blood/raw/HEAD/tools/install/install.sh
   sh install.sh --version 0.0.19
   export PATH="$HOME/.blood/bin:$PATH"
   ```

3. **Build the binary** (on Linux it has no window: CPU Skia and PDF, no X11 or Wayland):
   ```bash
   scripts/build.sh
   sudo install -m 0755 target/release/napkin /usr/local/bin/napkin
   ```

4. **Create the service user, workspace directory, and environment file:**
   ```bash
   sudo useradd --system --home-dir /var/lib/napkin-canvas --shell /usr/sbin/nologin --create-home canvas
   sudo mkdir -p /var/lib/napkin-canvas/.canvas-data
   sudo chown -R canvas:canvas /var/lib/napkin-canvas

   sudo cp deploy/.env.example /etc/napkin-canvas.env
   sudo chmod 600 /etc/napkin-canvas.env
   sudo nano /etc/napkin-canvas.env
   ```
   In `/etc/napkin-canvas.env`, set `NAPKIN_TOKEN`, set `NAPKIN_DATA_DIR=/var/lib/napkin-canvas/.canvas-data`, and set `NAPKIN_HOST=127.0.0.1` (if behind Tailscale Serve or Caddy) or `0.0.0.0` (if listening directly).

5. **Install and start the systemd unit:**
   ```bash
   sudo cp deploy/napkin-canvas.service /etc/systemd/system/napkin-canvas.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now napkin-canvas
   sudo systemctl status napkin-canvas
   ```

6. **Verify:**
   ```bash
   curl -fsS http://127.0.0.1:4318/health
   journalctl -u napkin-canvas -f
   ```

---

## 3. Opening the Web UI on Mac, Windows, iPad & iPhone

Open your server URL (`https://canvas.example.com` or `https://<machine>.<tailnet>.ts.net`) in any modern browser:

- **Sign in:** Enter your `NAPKIN_TOKEN` on the sign-in screen.
- **Navigation:**
  - **Desktop (Mac / Windows / Linux):** Trackpad or wheel pan/zoom, click-drag pan, keyboard shortcuts.
  - **iPad & iPhone:** Single-finger pan, two-finger pinch-to-zoom, tap to select cards and elements.
- **Projects:** Switch boards or create new projects from the **project switcher** in the top bar.
- **Artboard Edit mode:** Double-click (or double-tap) an artboard to inspect elements, nudge/resize, edit text inline, and apply lossless byte-range patches directly on the server workspace.
- **Live collaboration:** All connected browsers and agents stay in sync over Server-Sent Events (`/api/events`).
- **PDF export:** Click **PDF** in the toolbar to download a multi-page vector PDF with selectable text rendered by Skia.

---

## 4. Connecting remote coding agents (MCP & CLI)

Remote agents connect over HTTPS using `NAPKIN_URL` and `NAPKIN_TOKEN`. **No SSH or shared filesystem is required** — agents can read, create, and edit remote artboards and assets directly via `file_read`, `file_write`, `artboard_create`, `artboard_patch`, `artboard_shot`, and `export_pdf`.

Make sure the `napkin` CLI binary is installed locally on the machine running your agent (`scripts/build.sh`, then copy `target/release/napkin` to a folder on your `PATH`).

### Claude Code

```bash
claude mcp add napkin \
  -e NAPKIN_URL="https://canvas.example.com" \
  -e NAPKIN_TOKEN="your-token-here" \
  -- napkin mcp --agent Claude
```

Or in `.mcp.json`:

```json
{
  "mcpServers": {
    "napkin": {
      "command": "napkin",
      "args": ["mcp", "--agent", "Claude"],
      "env": {
        "NAPKIN_URL": "https://canvas.example.com",
        "NAPKIN_TOKEN": "your-token-here",
        "NAPKIN_PROJECT": "default"
      }
    }
  }
}
```

### Codex

In `~/.codex/config.toml`:

```toml
[mcp_servers.napkin]
command = "napkin"
args = ["mcp", "--agent", "Codex"]
env = { NAPKIN_URL = "https://canvas.example.com", NAPKIN_TOKEN = "your-token-here", NAPKIN_PROJECT = "default" }
```

### Gemini CLI / T3 Code / generic stdio MCP clients

```json
{
  "command": "napkin",
  "args": ["mcp", "--agent", "Gemini"],
  "env": {
    "NAPKIN_URL": "https://canvas.example.com",
    "NAPKIN_TOKEN": "your-token-here",
    "NAPKIN_PROJECT": "default"
  }
}
```

### CLI & HTTP API

```bash
export NAPKIN_URL="https://canvas.example.com"
export NAPKIN_TOKEN="your-token-here"

# Query the remote board through the CLI
napkin api board.get --agent Builder

# Or call the HTTP API directly
curl -fsS -X POST "${NAPKIN_URL}/api/board.get?project=default" \
  -H "Authorization: Bearer ${NAPKIN_TOKEN}" \
  -H "Content-Type: application/json" \
  -H "X-Canvas-Agent: Builder" \
  -d '{}'
```

---

## 5. Operations & backups

- **Persistent data:** All `.html` artboards, assets, and `.canvas-data/` (`board.json`, media, exports) live in the `canvas-data` Docker volume (`/data`) or `/var/lib/napkin-canvas` on bare-metal VMs.
- **Health check:** `GET /health` returns HTTP `200` with JSON status and requires no token, making it suitable for Docker, uptime monitors, and load balancers.
- **Extra browser origins:** If you embed or access the API from another origin, set `NAPKIN_ALLOWED_ORIGINS` to a comma-separated list of origins in your `.env`.
- **Upgrading (Docker):**
  ```bash
  git pull
  docker compose up -d --build
  # Or with Caddy:
  docker compose --profile https up -d --build
  ```
