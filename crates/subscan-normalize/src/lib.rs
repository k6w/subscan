use addr::psl;

#[derive(Debug, thiserror::Error)]
pub enum NormalizeError {
    #[error("empty hostname")]
    Empty,
    #[error("hostname exceeds {max} bytes")]
    TooLong { max: usize },
    #[error("label is empty or invalid: {0}")]
    BadLabel(String),
}

const MAX_HOSTNAME_LEN: usize = 253;
const MAX_LABEL_LEN: usize = 63;

fn is_valid_label_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CandidateName {
    name: String,
}

impl CandidateName {
    pub fn as_str(&self) -> &str {
        &self.name
    }

    pub fn into_string(self) -> String {
        self.name
    }
}

/// Strip URL decoration (scheme, userinfo, port, path, query, fragment),
/// lowercase, convert IDN to punycode, validate structure. Does not touch the PSL.
pub fn canonicalize(input: &str) -> Result<CandidateName, NormalizeError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(NormalizeError::Empty);
    }

    let after_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };

    let without_userinfo = match after_scheme.rfind('@') {
        Some(pos) => &after_scheme[pos + 1..],
        None => after_scheme,
    };

    let host = without_userinfo
        .split(['/', '?', '#', ':'])
        .next()
        .unwrap_or("");

    let host = host.strip_suffix('.').unwrap_or(host);
    let lowered = host.to_lowercase();

    if lowered.is_empty() {
        return Err(NormalizeError::Empty);
    }

    let ascii = if lowered.is_ascii() {
        lowered.clone()
    } else {
        match idna::domain_to_ascii(&lowered) {
            Ok(d) => d,
            Err(_) => return Err(NormalizeError::BadLabel(lowered)),
        }
    };

    if ascii.len() > MAX_HOSTNAME_LEN {
        return Err(NormalizeError::TooLong {
            max: MAX_HOSTNAME_LEN,
        });
    }
    if ascii.starts_with('-') || ascii.ends_with('-') {
        return Err(NormalizeError::BadLabel(ascii));
    }

    for label in ascii.split('.') {
        if label.is_empty() || label.len() > MAX_LABEL_LEN {
            return Err(NormalizeError::BadLabel(label.to_string()));
        }
        if !label.bytes().all(is_valid_label_char) {
            return Err(NormalizeError::BadLabel(label.to_string()));
        }
    }

    Ok(CandidateName { name: ascii })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitName {
    pub apex: String,
    pub subdomain: Option<String>,
}

/// Split a canonicalized candidate into (apex, subdomain) via the PSL.
/// Returns None for names whose suffix is not on the list.
pub fn split(candidate: &CandidateName) -> Option<SplitName> {
    let parsed = psl::parse_domain_name(candidate.as_str()).ok()?;
    if !parsed.has_known_suffix() {
        return None;
    }
    let apex = parsed.root()?.to_lowercase();

    if apex == candidate.as_str() {
        return Some(SplitName {
            apex,
            subdomain: None,
        });
    }

    let prefix = parsed.prefix().unwrap_or_default();
    let sub_len = candidate.as_str().len() - apex.len() - 1;
    let mut subdomain = String::with_capacity(sub_len);
    subdomain.push_str(&candidate.as_str()[..sub_len]);

    debug_assert_eq!(prefix, subdomain);

    Some(SplitName {
        apex,
        subdomain: Some(subdomain),
    })
}

pub fn normalize(input: &str) -> Result<Option<SplitName>, NormalizeError> {
    let candidate = canonicalize(input)?;
    Ok(split(&candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(input: &str) -> Option<SplitName> {
        normalize(input).unwrap()
    }

    #[test]
    fn basic_split() {
        assert_eq!(
            n("mail.example.com"),
            Some(SplitName {
                apex: "example.com".into(),
                subdomain: Some("mail".into())
            })
        );
    }

    #[test]
    fn apex_alone_has_no_subdomain() {
        assert_eq!(
            n("example.com"),
            Some(SplitName {
                apex: "example.com".into(),
                subdomain: None
            })
        );
    }

    #[test]
    fn multi_level_subdomain_keeps_full_prefix() {
        assert_eq!(
            n("a.b.c.example.com").unwrap().subdomain,
            Some("a.b.c".into())
        );
    }

    #[test]
    fn multi_label_tld() {
        assert_eq!(n("shop.co.uk").unwrap().apex, "shop.co.uk");
        assert_eq!(n("a.shop.co.uk").unwrap().subdomain, Some("a".into()));
    }

    #[test]
    fn private_psl_section_is_an_apex_boundary() {
        assert_eq!(n("foo.blogspot.com").unwrap().apex, "foo.blogspot.com");
        assert_eq!(n("x.foo.blogspot.com").unwrap().apex, "foo.blogspot.com");
        assert_eq!(n("x.foo.blogspot.com").unwrap().subdomain, Some("x".into()));
    }

    #[test]
    fn scheme_port_path_userinfo_stripped() {
        assert_eq!(
            n("https://user:pw@Mail.Example.COM:8443/a/b?q=1#f")
                .unwrap()
                .subdomain,
            Some("mail".into())
        );
    }

    #[test]
    fn uppercase_and_trailing_dot_normalized() {
        assert_eq!(n("WWW.EXAMPLE.COM.").unwrap().apex, "example.com");
    }

    #[test]
    fn unicode_idn_converted_to_ascii_form() {
        let split = n("Bücher.example.com").unwrap();
        assert_eq!(split.apex, "example.com");
        assert!(split.subdomain.unwrap().starts_with("xn--"));
    }

    #[test]
    fn rejects_empty_and_garbage() {
        assert!(normalize("").is_err());
        assert!(normalize("   ").is_err());
    }

    #[test]
    fn rejects_oversized_hostname() {
        let long = format!("{}.com", "a".repeat(250));
        assert!(normalize(&long).is_err());
    }

    #[test]
    fn rejects_bad_labels() {
        assert!(normalize("-bad.example.com").is_err());
        assert!(normalize("ba d.example.com").is_err());
        assert!(normalize(format!("{}.example.com", "x".repeat(64)).as_str()).is_err());
    }

    #[test]
    fn unknown_suffix_returns_none() {
        assert_eq!(n("host.notarealtldxyz"), None);
    }
}
