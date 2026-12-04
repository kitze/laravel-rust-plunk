use std::fmt;
use std::time::Duration;

use laravel::config::Section;
use url::{Host, Url};

pub const DEFAULT_PLUNK_API_URL: &str = "https://next-api.useplunk.com";
pub const DEFAULT_PLUNK_TIMEOUT_SECS: u64 = 15;
pub const MIN_PLUNK_TIMEOUT_SECS: u64 = 1;
pub const MAX_PLUNK_TIMEOUT_SECS: u64 = 120;

/// Configuration for `laravel-rust-plunk`, discovered automatically by [`crate::PlunkServiceProvider`].
///
/// `Debug` always redacts `secret_key` and any embedded URL credentials.
#[derive(Clone, Section)]
#[non_exhaustive]
pub struct PlunkConfig {
    /// Plunk secret API key (`sk_...`), sent as `Authorization: Bearer <key>`.
    #[env("PLUNK_SECRET_KEY", default = "")]
    pub secret_key: String,

    /// Plunk Next API base URL (`https://next-api.useplunk.com` or your self-hosted Plunk URL).
    #[env("PLUNK_API_URL", default = "https://next-api.useplunk.com")]
    pub api_url: String,

    /// Opt-in flag allowing `http://` ONLY for loopback hosts (`localhost`, `127.0.0.1`, `::1`)
    /// during local development or testing.
    #[env("PLUNK_ALLOW_INSECURE_API_URL", default = false)]
    pub allow_insecure_api_url: bool,

    /// Request timeout in seconds (clamped to `1..=120`, default `15`).
    #[env("PLUNK_TIMEOUT_SECS", default = 15)]
    pub timeout_secs: u64,

    /// Mailer name automatically registered on `config.mail` (default `"plunk"`).
    #[env("PLUNK_MAILER_NAME", default = "plunk")]
    pub mailer_name: String,
}

impl fmt::Debug for PlunkConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlunkConfig")
            .field(
                "secret_key",
                &if self.secret_key.trim().is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field("api_url", &sanitize_url_for_debug(&self.api_url))
            .field("allow_insecure_api_url", &self.allow_insecure_api_url)
            .field("timeout_secs", &self.timeout_secs)
            .field("mailer_name", &self.mailer_name)
            .finish()
    }
}

impl PlunkConfig {
    /// Returns a programmatic default configuration for unit tests or manual construction.
    #[must_use]
    pub fn new(secret_key: impl Into<String>) -> Self {
        Self {
            secret_key: secret_key.into(),
            api_url: DEFAULT_PLUNK_API_URL.to_owned(),
            allow_insecure_api_url: false,
            timeout_secs: DEFAULT_PLUNK_TIMEOUT_SECS,
            mailer_name: "plunk".to_owned(),
        }
    }

    /// Returns the trimmed secret key if non-empty and free of control characters.
    pub fn validated_secret_key(&self) -> Result<&str, String> {
        let key = self.secret_key.trim();
        if key.is_empty() {
            return Err("PLUNK_SECRET_KEY is not configured.".into());
        }
        if key.bytes().any(|b| b.is_ascii_control()) {
            return Err("PLUNK_SECRET_KEY must not contain control characters.".into());
        }
        Ok(key)
    }

    /// Validates and returns the normalized API base URL (without trailing slash).
    pub fn validated_api_url(&self) -> Result<String, String> {
        let raw = self.api_url.trim();
        if raw.is_empty() {
            return Err("PLUNK_API_URL must not be empty.".into());
        }
        if raw.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
            return Err("PLUNK_API_URL must not contain control characters or whitespace.".into());
        }
        let parsed = Url::parse(raw).map_err(|err| format!("Invalid PLUNK_API_URL: {err}"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("PLUNK_API_URL must not contain embedded credentials.".into());
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err("PLUNK_API_URL must not contain a query string or fragment.".into());
        }
        if parsed.host_str().is_none() {
            return Err("PLUNK_API_URL must include a host.".into());
        }
        match parsed.scheme() {
            "https" => {}
            "http" if self.allow_insecure_api_url && is_loopback(&parsed) => {}
            "http" => {
                return Err(
                    "PLUNK_API_URL must use https:// (plain http:// is only allowed for loopback hosts when PLUNK_ALLOW_INSECURE_API_URL=true)."
                        .into(),
                );
            }
            other => {
                return Err(format!(
                    "PLUNK_API_URL scheme '{other}' is not allowed; expected https."
                ));
            }
        }
        Ok(parsed.as_str().trim_end_matches('/').to_owned())
    }

    /// Returns the effective HTTP timeout clamped to `1..=120` seconds.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(
            self.timeout_secs
                .clamp(MIN_PLUNK_TIMEOUT_SECS, MAX_PLUNK_TIMEOUT_SECS),
        )
    }

    /// Returns the validated mailer name (`"plunk"` when blank or invalid).
    #[must_use]
    pub fn normalized_mailer_name(&self) -> &str {
        let trimmed = self.mailer_name.trim();
        if !trimmed.is_empty()
            && trimmed.len() <= 64
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            trimmed
        } else {
            "plunk"
        }
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn sanitize_url_for_debug(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match Url::parse(trimmed) {
        Ok(mut parsed) => {
            if !parsed.username().is_empty() || parsed.password().is_some() {
                let _ = parsed.set_username("[REDACTED]");
                let _ = parsed.set_password(None);
            }
            if parsed.query().is_some() {
                parsed.set_query(Some("[REDACTED]"));
            }
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => "[INVALID_URL]".into(),
    }
}
