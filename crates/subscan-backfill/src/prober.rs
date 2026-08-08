use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hickory_resolver::TokioResolver;
use hickory_resolver::config::{NameServerConfigGroup, ResolverConfig};
use hickory_resolver::name_server::TokioConnectionProvider;
use subscan_query::QueryIndex;

use crate::{Ingestor, write_progress_line};

/// Built-in starter wordlist; extend with --wordlist <file> (one
/// label per line).
const BUILTIN_LABELS: &[&str] = &[
    "www",
    "mail",
    "email",
    "webmail",
    "smtp",
    "pop",
    "imap",
    "ftp",
    "cpanel",
    "whm",
    "webdisk",
    "autodiscover",
    "autoconfig",
    "api",
    "app",
    "apps",
    "dev",
    "staging",
    "stage",
    "test",
    "qa",
    "uat",
    "prod",
    "admin",
    "administrator",
    "portal",
    "vpn",
    "remote",
    "gateway",
    "ns1",
    "ns2",
    "dns",
    "cdn",
    "assets",
    "static",
    "media",
    "img",
    "images",
    "blog",
    "shop",
    "store",
    "pay",
    "billing",
    "account",
    "accounts",
    "auth",
    "login",
    "sso",
    "oauth",
    "git",
    "gitlab",
    "jenkins",
    "ci",
    "jira",
    "confluence",
    "wiki",
    "docs",
    "support",
    "help",
    "status",
    "monitor",
    "grafana",
    "kibana",
    "elastic",
    "db",
    "database",
    "mysql",
    "postgres",
    "redis",
    "cache",
    "mq",
    "rabbitmq",
    "kafka",
    "backup",
    "old",
    "new",
    "beta",
    "alpha",
    "demo",
    "sandbox",
    "internal",
    "intranet",
    "corp",
    "office",
    "vpn2",
    "mx",
    "mx1",
    "mx2",
    "relay",
    "smpt2",
    "cloud",
    "aws",
    "azure",
    "gcp",
    "k8s",
    "kube",
    "docker",
    "registry",
    "nexus",
    "sonar",
    "sentry",
    "prometheus",
    "metrics",
    "logs",
    "logging",
    "splunk",
    "proxy",
    "lb",
    "loadbalancer",
    "edge",
    "origin",
    "www2",
    "www3",
    "preview",
    "rc",
    "release",
    "feature",
    "hotfix",
    "partner",
    "vendor",
];

/// Active DNS prober: candidate labels × known apexes, resolved via
/// public recursive resolvers at a hard QPS cap. Hits feed the index.
///
/// Note (documented deviation from the original authoritative-direct
/// plan): v1 probes through configurable recursive resolvers instead
/// of querying each apex's authoritative servers directly. This is far
/// simpler, still rate-capped and polite; authoritative-direct is a
/// follow-up optimization.
pub async fn run(ingestor: Arc<Ingestor>, opts: &crate::Options) -> Result<(), String> {
    let qps: u32 = opts
        .flags
        .get("qps")
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let max_apexes: usize = opts
        .flags
        .get("max-apexes")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50_000);

    let mut labels: Vec<String> = BUILTIN_LABELS.iter().map(|s| s.to_string()).collect();
    if let Some(path) = opts.flags.get("wordlist") {
        let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        for line in content.lines() {
            let line = line.trim().to_lowercase();
            if !line.is_empty()
                && line.len() <= 63
                && line
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                labels.push(line);
            }
        }
    }
    labels.sort_unstable();
    labels.dedup();
    write_progress_line(format!("{} candidate labels, qps cap {qps}", labels.len()));

    let resolver = build_resolver()?;
    let index = QueryIndex::open(
        &opts.data_dir,
        Box::new(subscan_codec::FrontZstd::new(3)),
        100_000,
    )
    .map_err(|e| e.to_string())?;

    let mut apexes = index.known_apexes().map_err(|e| e.to_string())?;
    apexes.truncate(max_apexes);
    if apexes.is_empty() {
        write_progress_line("no known apexes in the index yet; nothing to probe");
        return Ok(());
    }
    write_progress_line(format!("probing {} apexes", apexes.len()));

    let queries_sent = Arc::new(AtomicU64::new(0));
    let window_start = Arc::new(Mutex::new(std::time::Instant::now()));

    let interval = Duration::from_micros(1_000_000u64.saturating_div(u64::from(qps.max(1))));

    for apex in &apexes {
        for label in &labels {
            // QPS gate: scoped lock so the guard never crosses an await.
            loop {
                {
                    let mut start = window_start.lock().unwrap();
                    let elapsed = start.elapsed();
                    if elapsed >= Duration::from_secs(1) {
                        *start = std::time::Instant::now();
                        queries_sent.store(0, Ordering::Relaxed);
                        break;
                    }
                    if queries_sent.load(Ordering::Relaxed) < u64::from(qps) {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            let candidate = format!("{label}.{apex}");
            let resolver = resolver.clone();
            let counter = queries_sent.clone();

            let ingestor = ingestor.clone();
            tokio::spawn(async move {
                counter.fetch_add(1, Ordering::Relaxed);
                if resolver.lookup_ip(&candidate).await.is_ok() {
                    ingestor.ingest(&candidate);
                }
            });

            tokio::time::sleep(interval).await;
        }
    }

    // Allow in-flight lookups to land.
    tokio::time::sleep(Duration::from_secs(3)).await;
    write_progress_line(format!(
        "probe round complete: {} names total",
        ingestor.names.load(Ordering::Relaxed)
    ));
    Ok(())
}

fn build_resolver() -> Result<TokioResolver, String> {
    let ips: Vec<IpAddr> = vec!["1.1.1.1".parse().unwrap(), "8.8.8.8".parse().unwrap()];
    let group = NameServerConfigGroup::from_ips_clear(&ips, 53, true);
    let config = ResolverConfig::from_parts(None, Vec::new(), group);
    let mut builder =
        TokioResolver::builder_with_config(config, TokioConnectionProvider::default());
    builder.options_mut().num_concurrent_reqs = 4;
    Ok(builder.build())
}
