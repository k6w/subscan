# subscan

Fast, fully free subdomain enumeration via **Certificate Transparency**.
Give it an apex domain and you get every subdomain on file — no token,
no account, no paid plans.

```
$ subscan search example.com
api
mail
www
...
```

## How it works

subscan tails every usable CT log in Chrome's and Apple's programs (static
CT / tlog-tiles and legacy RFC 6962), parses each certificate in memory for
SAN hostnames, and packs the names into a custom compressed index
(reversed-label front-coding + zstd, measured at ~2.4–3.0 bytes/name across corpus shapes) that
answers apex queries in single-digit microseconds warm.

Measured on the reference corpus and 15M-name synthetic load:

| metric | value |
|---|---|
| query latency | warm p50 = 2µs, cold p99 = 226µs @ 15M names |
| density | 3.0 B/name (18 names/apex mix) → ~8B names fit in 25 GiB |
| cert parsing | ~730k certs/sec/core |
| writer | ~260k names/sec incl. bloom dedup |
| index open time | 9ms at 500k records, 1.2s at 37M records |
| **capacity (measured)** | **250M names = 1.4 GiB disk / ~0 GiB RAM (mmap idx)** |
| capacity (extrapolated) | 5.3B names ~ 9 GiB disk, RAM flat at ~0.2 GiB |

Bulk sources (Common Crawl, ICANN CZDS zone files,
ProjectDiscovery Chaos, HaGeZi lists) and an active DNS prober round out
coverage; retired logs are replayed from Internet Archive snapshots.

## Features

- **Live CT ingestion** with <5 min log lag
- **`GET /v1/search?apex=`** — one name per line (text), or `json`/`csv`; free,
  100 requests/day/IP
- **`GET /v1/find?q=`** — substring search across all names
- **`GET /v1/top?n=`** — most-subdomain-rich apexes
- **`GET /v1/stream`** — SSE feed of newly indexed names
- **`POST /mcp`** — MCP server (one tool: `search`) for agent clients
- **Web UI** — instant search, live ticker, docs; works without JavaScript
- **CLI** — `subscan search example.com`

## Quickstart

Build:

```sh
cargo build --release -p subscan-api -p subscan-ingest
```

Run the ingester (tails real CT logs):

```sh
mkdir data
./target/release/subscan-ingest ./data ./cursors.db --max-logs 4
```

Serve the API in another terminal:

```sh
./target/release/subscan-api --data-dir ./data --listen 127.0.0.1:8080
curl "http://127.0.0.1:8080/v1/search?apex=example.com"
```

Point your browser at <http://127.0.0.1:8080> for the web UI.

## CLI

```sh
cargo install --path crates/subscan-cli
SUBSCAN_API_URL=http://localhost:8080 subscan search example.com
```

Server URL precedence: `--server` flag > `SUBSCAN_API_URL` env >
`~/.config/subscan/config.toml` (`server = "https://..."`) > built-in default.

## Backfill sources

```sh
cargo build --release -p subscan-backfill
./target/release/subscan-backfill hagezi --data-dir ./data            # works now
./target/release/subscan-backfill commoncrawl --data-dir ./data       # sampled
CHAOS_API_KEY=...   ./target/release/subscan-backfill chaos ...
CZDS_USERNAME=.. CZDS_PASSWORD=.. ./target/release/subscan-backfill czds ...
./target/release/subscan-backfill ia-replay --data-dir ./data --log-url <url>
./target/release/subscan-backfill dns-probe --data-dir ./data --qps 500
./target/release/subscan-backfill top-walk --data-dir ./data          # /v1/top artifact
```

## Deployment

See [deploy/DEPLOY.md](deploy/DEPLOY.md) for hardened systemd units and a
cloudflared tunnel bring-up guide.

## API surface

`/v1/search` · `/v1/find?q=` · `/v1/top?n=` · `/v1/stream` (SSE) · `/mcp`
(MCP streamable HTTP) · `/healthz` · `/metrics` (Prometheus) · `/openapi.json`

Rate limits: 100 requests/day/IP across search/find/MCP — abuse protection
only; the service is free.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option.
