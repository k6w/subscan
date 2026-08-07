use clap::Parser;
use std::io::Write;
use subscan_cli::Cli;

const EXIT_OK: i32 = 0;
const EXIT_USAGE: i32 = 2;
const EXIT_RATE_LIMITED: i32 = 3;

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    std::process::exit(real_main(&cli).await);
}

async fn real_main(cli: &Cli) -> i32 {
    match subscan_cli::run_search(cli).await {
        Ok(outcome) => {
            let mut sink: Box<dyn Write> = match cli.output() {
                Some(path) => match std::fs::File::create(path) {
                    Ok(f) => Box::new(f),
                    Err(e) => {
                        eprintln!("subscan: cannot create {path}: {e}");
                        return EXIT_USAGE;
                    }
                },
                None => Box::new(std::io::stdout()),
            };

            match outcome.status {
                200 | 204 => {
                    let _ = sink.write_all(&outcome.body);
                    let _ = sink.flush();
                    EXIT_OK
                }
                429 => {
                    eprintln!(
                        "subscan: daily rate limit exceeded; the quota resets at UTC midnight"
                    );
                    if let Ok(body) = String::from_utf8(outcome.body.clone()) {
                        eprintln!("{}", body.trim());
                    }
                    EXIT_RATE_LIMITED
                }
                400 => {
                    eprintln!(
                        "subscan: server rejected the request — apex must be an eTLD+1 like example.com"
                    );
                    if let Ok(body) = String::from_utf8(outcome.body.clone()) {
                        eprintln!("{}", body.trim());
                    }
                    EXIT_USAGE
                }
                other => {
                    eprintln!("subscan: server error (HTTP {other})");
                    EXIT_USAGE
                }
            }
        }
        Err(e) => {
            eprintln!("subscan: {e}");
            eprintln!("subscan: is the server URL correct? try --server or SUBSCAN_API_URL");
            EXIT_USAGE
        }
    }
}
