# Install GitNotify

GitNotify publishes a container image and standalone Linux binaries for AMD64 and ARM64. Get the Compose file and environment template by cloning the repository, then run the commands below from its root. [GitNotify on GitHub](https://github.com/bts-io/gitnotify)

## Docker Compose

The Compose file uses `ghcr.io/bts-io/gitnotify:latest`. To stay on a specific release, replace `latest` with its version, such as `1.0.0`.

Copy the environment template and add your settings. [Configuration reference](self-hosting-configuration.md)

```bash
cp selfhosted/.env.example selfhosted/.env
chmod 600 selfhosted/.env
```

Keep this file out of version control and readable only by the account that runs GitNotify.

Pull the image and start the service.

```bash
docker compose -f selfhosted/docker-compose.yml pull gitnotify
docker compose -f selfhosted/docker-compose.yml up -d gitnotify
```

The Compose service stores SQLite at `/data/gitnotify.db` in a persistent volume and publishes GitNotify on `127.0.0.1:8000`. It also has an optional `tunnel` profile for Cloudflare Tunnel. [Public URL](self-hosting-public-url.md)

After any change to `selfhosted/.env`, apply it with `docker compose -f selfhosted/docker-compose.yml up -d gitnotify`. `docker compose restart` keeps the old environment. Without Compose, remove the container and run the `docker run` command again.

Check the service.

```bash
docker compose -f selfhosted/docker-compose.yml ps
curl -fsS http://127.0.0.1:8000/health
```

The health response is JSON with `ok` set to `true` and the running version.

## Run the Linux binary with systemd

Pick a version from GitHub Releases. Set `version` to that number without the leading `v`. Use `amd64` for `x86_64` or `arm64` for `aarch64`. The commands download the binary and install it if its checksum matches `SHA256SUMS`. [GitHub Releases](https://github.com/bts-io/gitnotify/releases)

```bash
version=1.0.0
arch=amd64
asset="gitnotify-$version-linux-$arch"
release="https://github.com/bts-io/gitnotify/releases/download/v$version"

curl -fsSLO "$release/$asset" &&
  curl -fsSLO "$release/SHA256SUMS" &&
  awk -v asset="$asset" '$2 == asset' SHA256SUMS | sha256sum --check --strict &&
  sudo install -m 0755 "$asset" /usr/local/bin/gitnotify
```

Create a dedicated service user and install the same environment template used by Compose.

```bash
sudo useradd --system --user-group --home-dir /var/lib/gitnotify \
  --shell /usr/sbin/nologin gitnotify
sudo install -d -m 0750 /etc/gitnotify
sudo install -m 0600 selfhosted/.env.example /etc/gitnotify/gitnotify.env
```

Edit `/etc/gitnotify/gitnotify.env` with your settings, including the database path and listen address below. If you already have a `selfhosted/.env`, copy its settings first. The unit creates `/var/lib/gitnotify` and gives the service user access to it. [Configuration reference](self-hosting-configuration.md)

```dotenv
DATABASE_URL=sqlite:///var/lib/gitnotify/gitnotify.db
BIND=127.0.0.1:8000
```

Save this unit as `/etc/systemd/system/gitnotify.service`.

```ini
[Unit]
Description=GitNotify
After=network.target

[Service]
User=gitnotify
Group=gitnotify
StateDirectory=gitnotify
StateDirectoryMode=0750
WorkingDirectory=/var/lib/gitnotify
EnvironmentFile=/etc/gitnotify/gitnotify.env
ExecStart=/usr/local/bin/gitnotify
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

Enable the service and check the local health endpoint.

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now gitnotify
curl -fsS http://127.0.0.1:8000/health
```

When following the integration guides, use `/etc/gitnotify/gitnotify.env` wherever they refer to `selfhosted/.env`. Apply changes with `sudo systemctl restart gitnotify` and use your admin credentials from that environment file for local admin requests.

## Build the container locally

To build with Compose, replace the `image:` line for `gitnotify` with `build: .` and run `docker compose -f selfhosted/docker-compose.yml up -d --build gitnotify`.

To build and run it with Docker directly, prepare `selfhosted/.env` as above and run these commands.

```bash
docker build -t gitnotify:local selfhosted
docker volume create gitnotify-data
docker run -d \
  --name gitnotify \
  --restart unless-stopped \
  --env-file selfhosted/.env \
  -p 127.0.0.1:8000:8000 \
  -v gitnotify-data:/data \
  gitnotify:local
```

Check the local health endpoint.

```bash
curl -fsS http://127.0.0.1:8000/health
```

## Build the binary with Cargo

To build from source, use a current Rust toolchain. Prepare `selfhosted/.env` as above and set `DATABASE_URL=sqlite://./gitnotify.db` to keep the database in the source directory.

```bash
cd selfhosted
cargo build --release --locked
./target/release/gitnotify
```

GitNotify reads `selfhosted/.env` when it starts from this directory. To run the build under systemd, install `selfhosted/target/release/gitnotify` as `/usr/local/bin/gitnotify` and use the unit and configuration above. The process handles `SIGTERM` and closes its background tasks and database pool before exiting.
