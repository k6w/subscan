<div align="center">

<img src="crates/subscan-api/assets/favicon.svg" width="72" alt="">

# subscan

**Every subdomain of any domain, from an index on your own machine.**

[Quick start](#quick-start) · [API](#api) · [Sources](#sources) · [Deploy](deploy/DEPLOY.md)

[![CI](https://github.com/k6w/subscan/actions/workflows/ci.yml/badge.svg)](https://github.com/k6w/subscan/actions/workflows/ci.yml)
[![MIT license](https://img.shields.io/badge/license-MIT-111)](LICENSE-MIT)

<br>

<img src="docs/screenshots/subscan-home.png" alt="The subscan home page: a search box above the app, with the Earth at night behind it">

</div>

<br>

Type a domain and see the names public records hold for it. subscan collects them from certificate logs, passive DNS, web archives and more, packs them into one small index, and serves it from a single Rust program. No database server to look after.

## Fast

| | |
|:--|:--|
| **17 µs** | to look up a domain in the index (median, warm; 29 µs at p99) |
| **260,000** | names indexed a second |
| **1.4 GiB** | of disk for 250 million names |
| **25+** | free sources to fill it from |

<img src="docs/screenshots/subscan-speed.png" alt="Average time to search a domain: subscan 6 ms, HackerTarget 0.68 s, Cert Spotter 2.20 s, crt.sh 10.88 s">

<sub>Average time for a whole request, December 2026. subscan was searched on the same PC, for a different domain than the others, which answer over the internet. crt.sh answered 5 of 12 searches that day; only those count.</sub>

## What you get

<img src="docs/screenshots/subscan-search.png" alt="Search results for namecheap.com with the export menu open">

- **Web app.** Search, filter, save the domains you care about, and export as text, JSON or CSV.
- **Command line.** `subscan search example.com`, ready to pipe.
- **HTTP API.** Streams its results, with an OpenAPI spec and Prometheus metrics.
- **AI agents.** A built-in MCP server lets them ask the same index.
- **Live feed.** New names as they are indexed, over server-sent events.

## Quick start

**1. Build**

```sh
cargo build --release
mkdir data
```

**2. Fill the index**

```sh
# Follow the live certificate logs
./target/release/subscan-ingest ./data ./cursors.db --max-logs 4

# Or start with a ready-made list
./target/release/subscan-backfill hagezi --data-dir ./data --list heavy
```

**3. Run it**

```sh
./target/release/subscan-api --data-dir ./data --listen 127.0.0.1:8080
```

Open <http://127.0.0.1:8080>, or ask from the terminal:

```sh
cargo install --path crates/subscan-cli
SUBSCAN_API_URL=http://localhost:8080 subscan search example.com
```

To run it as a service, see the [deployment guide](deploy/DEPLOY.md).

## API

```sh
curl "http://127.0.0.1:8080/v1/search?apex=example.com&format=json"
```

| Endpoint | Method | Description |
|---|---|---|
| `/v1/search?apex=` | GET | All subdomains for an apex (text/json/csv) |
| `/v1/find?q=` | GET | Substring search across all names |
| `/v1/top?n=` | GET | Most-subdomain-rich apexes |
| `/v1/stream?since=` | GET | SSE feed of newly indexed names |
| `/mcp` | POST | MCP server for AI agents |
| `/healthz` | GET | Health check |
| `/metrics` | GET | Prometheus metrics |
| `/openapi.json` | GET | OpenAPI spec |

Requests are limited per IP address. Set your own limit with `--rate-limit`.

<img src="docs/screenshots/subscan-api-docs.png" alt="The built-in documentation page">

## Sources

Certificate logs, passive DNS, web archives, code search, threat intelligence and active DNS probing. Many need no account; the rest take a key or login.

<details>
<summary><b>All sources and their commands</b></summary>

### CT Logs & Certificate Transparency

| Source | Type | Yield | Auth | Command |
|---|---|---|---|---|
| Chrome CT logs (live) | Real-time | ~500M+ names | None | `subscan-ingest` |
| Chrome log list replay | Bulk CT | ~1B names | None | `backfill ct-replay` |
| crt.sh | Bulk CT | ~700M names | None | `backfill crtsh-bulk` |
| CertStream | Real-time CT | Continuous | None | `backfill certstream` |
| CT.FYI static tiles | Bulk CT | Varies | None | (built into ctlog crate) |
| xReverseLabs Open Data | Daily dump | Varies | Free account | `backfill xreverselabs --input FILE` |

### Passive DNS & Bulk DNS

| Source | Type | Yield | Auth | Command |
|---|---|---|---|---|
| Rapid7 FDNS | Bulk DNS | ~3B names | None | `backfill sonar-fdns` |
| OpenINTEL | Bulk DNS | ~500M names | Academic | (manual download) |
| mnemonic PassiveDNS | API | Varies | None | `backfill mnemonic` |
| Robtex | API | Varies | None | `backfill robtex` |
| AlienVault OTX | API | ~200M names | Free key | `backfill otx` |
| ThreatMiner | API | Varies | None | `backfill threatminer` |
| CZDS (ICANN zone files) | Bulk zone | ~400M names | Credentials | `backfill czds` |

### Web Archives & Crawls

| Source | Type | Yield | Auth | Command |
|---|---|---|---|---|
| Common Crawl | Bulk WARC | ~500M names | None | `backfill commoncrawl` |
| Wayback Machine CDX | API | ~300M names | None | `backfill wayback-cdx` |
| Internet Archive replay | Bulk WARC | Varies | None | `backfill ia-replay` |
| URLScan.io | API | ~100M names | Free key | `backfill urlscan` |

### Code Search

| Source | Type | Yield | Auth | Command |
|---|---|---|---|---|
| GitHub code search | API | ~100M names | Free token | `backfill github-dork` |
| GitLab code search | API | ~50M names | Free token | `backfill github-dork` |
| SourceGraph | API | ~50M names | Free token | `backfill github-dork` |

### Threat Intelligence & OSINT

| Source | Type | Yield | Auth | Command |
|---|---|---|---|---|
| Anubis DB (JLDC.me) | API | Varies | None | `backfill anubis` |
| Hudson Rock (Cavalier) | API | Varies | None | `backfill hudsonrock` |
| BeVigil | API | Varies | Free key | `backfill bevigil` |
| FOFA | API | Varies | Free key | `backfill fofa` |
| ZoomEye | API | Varies | Free key | `backfill zoomeye` |
| Netlas.io | API | Varies | Free key | `backfill netlas` |

### DNS Probing (Active)

| Source | Type | Yield | Auth | Command |
|---|---|---|---|---|
| massdns + wordlist | Active DNS | ~500M names | None | `backfill dns-probe` |
| HaGeZi lists | Curated | Varies | None | `backfill hagezi` |
| ProjectDiscovery Chaos | API | Varies | Free key | `backfill chaos` |

</details>

<details>
<summary><b>Backfill examples</b></summary>

```sh
# Build all backfill tools
cargo build --release -p subscan-backfill

# CT & Certificate sources
subscan-backfill ct-replay --data-dir ./data --politeness 1500
subscan-backfill crtsh-bulk --data-dir ./data --politeness 2000
subscan-backfill certstream --data-dir ./data

# Bulk DNS
subscan-backfill sonar-fdns --data-dir ./data --dataset /path/to/file.json.gz
subscan-backfill czds --data-dir ./data          # needs CZDS_USERNAME/PASSWORD

# API-based sources (no auth)
subscan-backfill hagezi --data-dir ./data --list heavy
subscan-backfill anubis --data-dir ./data
subscan-backfill robtex --data-dir ./data
subscan-backfill mnemonic --data-dir ./data
subscan-backfill hudsonrock --data-dir ./data
subscan-backfill threatminer --data-dir ./data

# API-based sources (free keys)
OTX_API_KEY=...            subscan-backfill otx --data-dir ./data
URLSCAN_API_KEY=...        subscan-backfill urlscan --data-dir ./data
BEVIGIL_API_KEY=...        subscan-backfill bevigil --data-dir ./data
FOFA_EMAIL=... FOFA_KEY=.. subscan-backfill fofa --data-dir ./data
ZOOMEYE_API_KEY=...        subscan-backfill zoomeye --data-dir ./data
NETLAS_API_KEY=...         subscan-backfill netlas --data-dir ./data
CHAOS_API_KEY=...          subscan-backfill chaos --data-dir ./data

# Web & code search
subscan-backfill wayback-cdx --data-dir ./data
subscan-backfill github-dork --data-dir ./data --github-token ghp_...

# Active DNS
subscan-backfill dns-probe --data-dir ./data --qps 500
subscan-backfill commoncrawl --data-dir ./data --crawl CC-MAIN-2024-10

# Utilities
subscan-backfill top-walk --data-dir ./data     # regenerate /v1/top artifact
subscan-backfill ia-replay --data-dir ./data --log-url <url>
subscan-backfill xreverselabs --data-dir ./data --input /path/to/extract.txt
```

All commands support `--politeness MS` to control request delay and `--domains FILE` for custom target lists.

</details>

<details>
<summary><b>API keys and settings</b></summary>

| Env Variable | Description |
|---|---|
| `SUBSCAN_API_URL` | API server URL for CLI |
| `CHAOS_API_KEY` | ProjectDiscovery Chaos API key |
| `CZDS_USERNAME` / `CZDS_PASSWORD` | ICANN CZDS credentials |
| `OTX_API_KEY` | AlienVault OTX API key |
| `URLSCAN_API_KEY` | URLScan.io API key |
| `BEVIGIL_API_KEY` | BeVigil API key |
| `FOFA_EMAIL` / `FOFA_KEY` | FOFA credentials |
| `ZOOMEYE_API_KEY` | ZoomEye API key |
| `NETLAS_API_KEY` | Netlas.io API key |
| `GITHUB_TOKEN` | GitHub personal access token |

</details>

<details>
<summary><b>Sources we may add later</b></summary>

The following sources are documented and available for future integration:

| Source | Type | Free Limit | URL |
|---|---|---|---|
| MerkleMap | DNS DB | 4B+ records | merklemap.info |
| DomainsProject.org | Bulk list | 3.2B+ domains | domainsproject.org |
| CIRCL passiveDNS | API | Free | passive.circl.lu |
| DNSArchive | Search | 509M+ domains | dnsarchive.com |
| cert.sh PostgreSQL | DB | Open | cert.sh (port 5432) |
| CertDB (Intrusix) | CT+Scan | 1000/day | certdb.io |
| crtlog.com | CT+IP | 20/day | crtlog.com |
| PhishStats | Feed | 150/day | phishstats.info |
| Enterno.io | CT+DNS | 100/day | enterno.io |
| OTI Labs | TLS | 1000/mo | otilabs.io |
| EdgeDNS CT | CT | 200/mo | edgedns.com |
| C99.nl | CT | Unlimited | c99.nl |
| Reconeer | Recon | 10/day | reconeer.io |
| DomScan | Multi-source | 10K credits/mo | domscan.io |
| Spamhaus DQS | DNS | Non-commercial | spamhaus.org |
| CAIDA Datasets | Bulk | Free (1yr old) | caida.org |
| ip.thc.org | rDNS | Complete IPv4 | ip.thc.org |
| n0kovo wordlist | Wordlist | 3M entries | github.com/n0kovo |
| All-In-One DNS WL | Wordlist | 20.7M entries | github.com/danielmiessler |

</details>

## How it works

```mermaid
flowchart LR
    A[Certificate logs] --> W
    B[Bulk sources] --> W
    C[DNS probing] --> W
    W[Writer<br>removes duplicates, compresses] --> I[(Index<br>memory-mapped)]
    I --> D[Web app]
    I --> E[HTTP API]
    I --> F[MCP server]
    E --> G[Command line]
```

<details>
<summary><b>The crates</b></summary>

| Crate | Purpose |
|---|---|
| `subscan-normalize` | Hostname normalization and splitting |
| `subscan-parse` | Subdomain label parsing and validation |
| `subscan-codec` | Five-codec compression family (FrontZstd, FrontZstdRev, Fsst, Dict, RevAware) |
| `subscan-index` | Ultra-dense segment index with bloom filter |
| `subscan-ctlog` | Certificate Transparency log parsing (RFC 6962, Chrome log list, CT.FYI) |
| `subscan-query` | Query index with apex-level cache and decode_apex |
| `subscan-api` | HTTP API, web UI, MCP server, rate limiting |
| `subscan-cli` | Command-line client |
| `subscan-ingest` | Live CT log ingestion pipeline |
| `subscan-backfill` | 25 backfill data source modules |
| `subscan-bench` | Benchmark harness |

</details>

## License

[MIT](LICENSE-MIT). The bundled fonts, icons and Earth image have [their own licenses](crates/subscan-api/assets/fonts/LICENSES.md).
