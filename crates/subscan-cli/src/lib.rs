use clap::{Parser, Subcommand, ValueEnum};

/// Placeholder until the production domain is registered; override via
/// SUBSCAN_API_URL, config file or --server.
pub const DEFAULT_SERVER: &str = "https://subscan.example";

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
    Csv,
}

impl Format {
    pub fn as_param(self) -> &'static str {
        match self {
            Format::Text => "text",
            Format::Json => "json",
            Format::Csv => "csv",
        }
    }
}

#[derive(Parser)]
#[command(
    name = "subscan",
    version,
    about = "Fast subdomain enumeration via the subscan Certificate Transparency index",
    after_help = "Server URL precedence: --server flag > SUBSCAN_API_URL env > ~/.config/subscan/config.toml > built-in default."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// API server base URL
    #[arg(long, global = true)]
    pub server: Option<String>,

    /// Show request diagnostics on stderr
    #[arg(long, global = true)]
    pub verbose: bool,

    /// Request timeout in seconds
    #[arg(long, global = true, default_value_t = 120)]
    pub timeout: u64,
}

#[derive(Subcommand)]
pub enum Command {
    /// List every known subdomain for an apex domain (eTLD+1)
    Search {
        /// Apex domain to search, e.g. example.com
        pub_apex: String,

        /// Output format
        #[arg(short, long, value_enum, default_value_t = Format::Text)]
        format: Format,

        /// Maximum number of names to fetch
        #[arg(short, long)]
        limit: Option<usize>,

        /// Write output to file instead of stdout
        #[arg(short, long)]
        output: Option<String>,
    },
}

impl Cli {
    pub fn apex(&self) -> &str {
        match &self.command {
            Command::Search { pub_apex, .. } => pub_apex,
        }
    }

    pub fn format(&self) -> Format {
        match &self.command {
            Command::Search { format, .. } => *format,
        }
    }

    pub fn limit(&self) -> Option<usize> {
        match &self.command {
            Command::Search { limit, .. } => *limit,
        }
    }

    pub fn output(&self) -> Option<&String> {
        match &self.command {
            Command::Search { output, .. } => output.as_ref(),
        }
    }
}

pub fn resolve_server(cli: &Cli) -> String {
    if let Some(s) = &cli.server {
        return normalize_server(s);
    }
    if let Ok(env) = std::env::var("SUBSCAN_API_URL") {
        let env = env.trim();
        if !env.is_empty() {
            return normalize_server(env);
        }
    }
    if let Some(path) = config_path().filter(|p| p.exists())
        && let Ok(content) = std::fs::read_to_string(&path)
    {
        for line in content.lines() {
            if let Some(value) = line.strip_prefix("server = ") {
                let value = value.trim().trim_matches('"');
                if !value.is_empty() {
                    return normalize_server(value);
                }
            }
        }
    }
    DEFAULT_SERVER.to_string()
}

fn normalize_server(s: &str) -> String {
    s.trim().trim_end_matches('/').to_string()
}

fn config_path() -> Option<std::path::PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(
        std::path::Path::new(&home)
            .join(".config")
            .join("subscan")
            .join("config.toml"),
    )
}

pub struct RequestOutcome {
    pub status: u16,
    pub body: Vec<u8>,
    pub remaining: Option<String>,
}

pub async fn run_search(cli: &Cli) -> Result<RequestOutcome, String> {
    let server = resolve_server(cli);
    let mut url = format!(
        "{}/v1/search?apex={}&format={}",
        server,
        urlencode(cli.apex()),
        cli.format().as_param()
    );
    if let Some(limit) = cli.limit() {
        url.push_str(&format!("&limit={limit}"));
    }

    if cli.verbose {
        eprintln!("[subscan] GET {url}");
    }

    let client = reqwest::Client::builder()
        .user_agent(concat!("subscan-cli/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(cli.timeout))
        .build()
        .map_err(|e| format!("client build failed: {e}"))?;

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;

    let remaining = resp
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if cli.verbose
        && let Some(r) = &remaining
    {
        eprintln!("[subscan] quota remaining today: {r}");
    }

    let status = resp.status().as_u16();
    let body = resp
        .bytes()
        .await
        .map_err(|e| format!("body read failed: {e}"))?;

    Ok(RequestOutcome {
        status,
        body: body.to_vec(),
        remaining,
    })
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
