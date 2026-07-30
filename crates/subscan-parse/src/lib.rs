use x509_parser::certificate::X509Certificate;
use x509_parser::der_parser::asn1_rs::FromDer;
use x509_parser::der_parser::oid::Oid;
use x509_parser::extensions::{GeneralName, ParsedExtension};
use x509_parser::prelude::TbsCertificate;

/// 2.5.29.17 — Subject Alternative Name
fn san_oid() -> Oid<'static> {
    Oid::from(&[2u64, 5, 29, 17]).expect("static SAN oid")
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("invalid DER certificate: {0}")]
    InvalidDer(String),
}

/// Extract candidate hostnames from a full X.509 certificate DER:
/// every DNS SAN entry, falling back to the subject CommonName when
/// no DNS SANs exist. IP/email/URI SANs are ignored.
pub fn extract_names(der: &[u8]) -> Result<Vec<String>, ParseError> {
    let (_, cert) =
        X509Certificate::from_der(der).map_err(|e| ParseError::InvalidDer(e.to_string()))?;
    Ok(names_from_tbs(&cert.tbs_certificate))
}

/// Same as extract_names but for the TBSCertificate of an RFC 6962
/// precert entry (the signed TBS, not a full certificate).
pub fn extract_names_from_tbs(tbs_der: &[u8]) -> Result<Vec<String>, ParseError> {
    let (_, tbs) =
        TbsCertificate::from_der(tbs_der).map_err(|e| ParseError::InvalidDer(e.to_string()))?;
    Ok(names_from_tbs(&tbs))
}

fn names_from_tbs(tbs: &TbsCertificate<'_>) -> Vec<String> {
    let mut names = Vec::new();

    let san = tbs
        .get_extension_unique(&san_oid())
        .ok()
        .flatten()
        .and_then(|ext| match ext.parsed_extension() {
            ParsedExtension::SubjectAlternativeName(san) => Some(san),
            _ => None,
        });

    if let Some(san) = san {
        for gn in &san.general_names {
            if let GeneralName::DNSName(dns) = gn {
                names.push((*dns).to_string());
            }
        }
    }

    if names.is_empty() {
        for cn in tbs.subject.iter_common_name() {
            if let Ok(cn) = cn.as_str() {
                let cn = cn.trim();
                if !cn.is_empty() && looks_like_hostname(cn) {
                    names.push(cn.to_string());
                }
            }
        }
    }

    names.sort_unstable();
    names.dedup();
    names
}

fn looks_like_hostname(s: &str) -> bool {
    !s.contains(' ') && s.contains('.') && !s.starts_with('.') && !s.ends_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_pem(name: &str) -> Vec<u8> {
        use std::path::Path;
        let pem = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("testdata")
                .join(name),
        )
        .unwrap();
        let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(body.replace('\n', ""))
            .unwrap()
    }

    #[test]
    fn extracts_dns_sans_only() {
        let der = load_pem("subsans.pem");
        let names = extract_names(&der).unwrap();
        assert_eq!(
            names,
            vec![
                "*.wild.example.com",
                "api.staging.example.com",
                "example.com",
                "mail.example.com",
                "www.example.com"
            ]
        );
    }

    #[test]
    fn falls_back_to_common_name() {
        let der = load_pem("nosan.pem");
        assert_eq!(extract_names(&der).unwrap(), vec!["cnfallback.example.org"]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(extract_names(b"not a cert").is_err());
        assert!(extract_names(&[]).is_err());
    }
}
