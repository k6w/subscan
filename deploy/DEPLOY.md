# Deploying subscan

Target: a single Linux VPS (Debian/Ubuntu assumed). Everything runs as an
unprivileged `subscan` user under systemd, fronted by a Cloudflare tunnel.

## 1. Build & upload

On your machine:

```sh
cargo build --release -p subscan-api -p subscan-ingest -p subscan-backfill
```

Copy binaries + this deploy/ folder to the server:

```sh
ssh you@vps "sudo useradd -r -s /usr/sbin/nologin subscan && \
              sudo mkdir -p /opt/subscan/bin /opt/subscan/data"
scp target/release/{subscan-api,subscan-ingest,subscan-backfill} you@vps:/tmp/
scp deploy/* you@vps:/tmp/
ssh you@vps "sudo mv /tmp/subscan-* /opt/subscan/bin/ && \
             sudo chown -R subscan:subscan /opt/subscan"
```

## 2. Install services

```sh
ssh you@vps
sudo cp /tmp/subscan-*.service /tmp/cloudflared.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now subscan-ingest
sleep 5   # let the ingester land some names first (optional)
sudo systemctl enable --now subscan-api
curl -s http://127.0.0.1:8080/healthz
```

## 3. Nightly top artifact

```sh
sudo systemctl enable --now subscan-top-walk.timer
```

## 4. Public exposure via cloudflared

Quick tunnel (free, random URL, no account):

```sh
# install cloudflared from https://github.com/cloudflare/cloudflared/releases
sudo mv cloudflared /usr/local/bin/
sudo cp /tmp/cloudflared.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now cloudflared
journalctl -u cloudflared | grep trycloudflare   # grab the printed URL
```

That `https://<random>.trycloudflare.com` URL is your public endpoint — put it
into the CLI config on client machines (`SUBSCAN_API_URL` env or
`~/.config/subscan/config.toml`).

When you register a real domain, create a named tunnel instead (see comments
in cloudflared.service) and point `api.<domain>` at it.

## 5. Long-running backfills

Interactive sessions are fine for testing; for multi-day IA replays use tmux,
or the template unit:

```sh
sudo systemctl start 'subscan-backfill@ia-replay\x20--data-dir\x20/opt/subscan/data\x20--log-url\x20<retired-log-url>'
journalctl -u 'subscan-backfill@*' -f
```

## 6. Verify

```sh
curl -s https://<tunnel-url>/healthz
curl -s "https://<tunnel-url>/v1/search?apex=example.com" | head
curl -s "https://<tunnel-url>/v1/top?n=5"
```
