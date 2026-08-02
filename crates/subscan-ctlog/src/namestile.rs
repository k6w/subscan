//! Sunlight names-tiles JSONL parsing (unauthenticated fast path).

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct TrimmedEntry {
    #[serde(rename = "Timestamp", default)]
    pub timestamp: Option<u64>,
    #[serde(rename = "Subject", default)]
    pub subject: Option<TrimmedSubject>,
    #[serde(default, rename = "DNS")]
    pub dns: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct TrimmedSubject {
    #[serde(rename = "CommonName", default)]
    pub common_name: Option<String>,
}

/// Parse one gzip-decompressed names tile body into hostname lists,
/// one vector per line. Malformed lines yield an empty vec rather than
/// failing the whole tile — names tiles are unauthenticated and best-
/// effort by design.
pub fn parse_names_tile(body: &str) -> Vec<Vec<String>> {
    body.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| match serde_json::from_str::<TrimmedEntry>(line) {
            Ok(entry) => {
                let mut names = entry.dns.clone();
                if let Some(cn) = entry.subject.and_then(|s| s.common_name) {
                    let cn = cn.trim();
                    if looks_like_hostname(cn) && !names.iter().any(|n| n == cn) {
                        names.push(cn.to_string());
                    }
                }
                names
            }
            Err(_) => Vec::new(),
        })
        .collect()
}

fn looks_like_hostname(s: &str) -> bool {
    if s.is_empty() || s.contains(' ') || s.contains('/') || s.starts_with('.') {
        return false;
    }
    if s.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    s.contains('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sample_line() {
        let out = parse_names_tile(
            r#"{"Timestamp":1753375092043,"Subject":{"CommonName":"example.com"},"DNS":["example.com","www.example.com"]}"#,
        );
        assert_eq!(
            out,
            vec![vec![
                "example.com".to_string(),
                "www.example.com".to_string()
            ]]
        );
    }

    #[test]
    fn skips_malformed_lines_and_blank_lines() {
        let out = parse_names_tile("{bad json\n\n{\"Timestamp\":1,\"DNS\":[\"a.b\"]}\n");
        assert_eq!(out.len(), 2);
        assert!(out[0].is_empty());
        assert_eq!(out[1], vec!["a.b"]);
    }

    #[test]
    fn cn_fallback_applies() {
        let out = parse_names_tile(r#"{"Subject":{"CommonName":"cn.example.net"},"DNS":[]}"#);
        assert_eq!(out, vec![vec!["cn.example.net".to_string()]]);
    }

    #[test]
    fn ip_literal_cn_rejected_by_shape_check() {
        let out = parse_names_tile(r#"{"Subject":{"CommonName":"192.168.0.1"},"DNS":[]}"#);
        assert!(out[0].is_empty());
    }
}
