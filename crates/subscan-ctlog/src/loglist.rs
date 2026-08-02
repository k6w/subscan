//! Log list (Chrome/Apple v3 JSON) types and parsing.

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogDescriptor {
    pub description: String,
    pub log_id: String,
    pub key: String,
    pub url: String,
    pub state: String,
    pub log_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawLogList {
    operators: Vec<RawOperator>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RawOperator {
    #[serde(default)]
    name: String,
    #[serde(default)]
    logs: Vec<RawLog>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RawLog {
    #[serde(default)]
    description: String,
    #[serde(rename = "log_id")]
    log_id: String,
    key: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    mmd: Option<u64>,
    #[serde(default)]
    state: serde_json::Value,
    #[serde(default)]
    log_type: Option<String>,
}

fn extract_state(state: &serde_json::Value) -> String {
    match state {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(map) => map
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "unknown".to_string()),
        _ => "unknown".to_string(),
    }
}

/// Parse a Chrome- or Apple-format CT log list. Both use the same
/// operators/logs shape; unknown fields are ignored for forward
/// compatibility.
pub fn parse_log_list(json: &str) -> Result<Vec<LogDescriptor>, serde_json::Error> {
    let raw: RawLogList = serde_json::from_str(json)?;
    let mut out = Vec::new();
    for op in raw.operators {
        for log in op.logs {
            if log.url.is_empty() {
                continue;
            }
            out.push(LogDescriptor {
                description: log.description,
                log_id: log.log_id,
                key: log.key,
                url: log.url.trim_end_matches('/').to_string(),
                state: extract_state(&log.state),
                log_type: log.log_type,
            });
        }
    }
    Ok(out)
}

/// Logs worth tailing live: usable or readonly, never retired/pending.
pub fn is_tailable(log: &LogDescriptor) -> bool {
    matches!(log.state.as_str(), "usable" | "readonly" | "qualified")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME_SAMPLE: &str = r#"{
        "operators": [
            {
                "name": "Google",
                "logs": [
                    {
                        "description": "Google 'Argon2026h1' log",
                        "log_id": "aBC+/wK5g4hH",
                        "key": "MFkwEwYHKoZI",
                        "url": "https://ct.googleapis.com/logs/argon2026h1/",
                        "mmd": 86400,
                        "state": {"usable": null},
                        "log_type": "prod",
                        "temporal_interval": {"start_inclusive": "2026-01-01T00:00:00Z", "end_inclusive": "2026-07-01T00:00:00Z"}
                    },
                    {
                        "description": "Google 'Xenon2025' log",
                        "log_id": "xEN0n/wK5g",
                        "key": "MFkwEwYH",
                        "url": "https://ct.googleapis.com/logs/xenon2025/",
                        "state": {"retired": null},
                        "log_type": "prod"
                    },
                    {
                        "description": "broken entry without url",
                        "log_id": "zzz",
                        "key": "k",
                        "url": "",
                        "state": {"usable": null}
                    }
                ]
            }
        ]
    }"#;

    #[test]
    fn parses_chrome_format() {
        let logs = parse_log_list(CHROME_SAMPLE).unwrap();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].state, "usable");
        assert_eq!(logs[0].url, "https://ct.googleapis.com/logs/argon2026h1");
        assert_eq!(logs[1].state, "retired");
    }

    #[test]
    fn tailability_filter() {
        let logs = parse_log_list(CHROME_SAMPLE).unwrap();
        assert!(is_tailable(&logs[0]));
        assert!(!is_tailable(&logs[1]));
    }

    #[test]
    fn string_state_supported_apple_style() {
        let apple = r#"{"operators":[{"name":"Sectigo","logs":[{"description":"Dodo","log_id":"d0d0","key":"k","url":"https://dodo.ct.sectigo.com/","state":"usable"}]}]}"#;
        let logs = parse_log_list(apple).unwrap();
        assert_eq!(logs[0].state, "usable");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_log_list("not json").is_err());
    }
}
