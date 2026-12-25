//! Domain error hierarchy.

use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Storage(String),
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FeedError {
    #[error("{0}")]
    Generic(String),

    #[error("Impossibile analizzare il feed {url}: {message}")]
    Parse { url: String, message: String },

    #[error("Errore di rete per {url}: {cause}")]
    Fetch {
        url: String,
        cause: String,
        status_code: Option<u16>,
    },

    #[error("Risposta oltre il limite di {max_bytes} byte per {url}")]
    TooLarge { url: String, max_bytes: usize },

    #[error("Feed non trovato: {0}")]
    NotFound(String),

    #[error("Feed già presente: {0}")]
    Duplicate(String),

    #[error("Aggiornamento annullato")]
    Cancelled,
}

impl FeedError {
    pub fn parse(url: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Parse {
            url: url.into(),
            message: message.into(),
        }
    }

    pub fn fetch(
        url: impl Into<String>,
        cause: impl Into<String>,
        status_code: Option<u16>,
    ) -> Self {
        Self::Fetch {
            url: url.into(),
            cause: cause.into(),
            status_code,
        }
    }

    /// True when retrying later may succeed and cached discovery/validators stay valid.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Fetch { status_code, .. } => {
                status_code.is_none() || matches!(status_code, Some(429) | Some(500..=599))
            }
            Self::TooLarge { .. } => true,
            _ => false,
        }
    }

    /// True when the next discovery candidate would likely fail the same way
    /// (host unreachable, rate limited), so probing must stop.
    pub fn stops_discovery(&self) -> bool {
        match self {
            Self::Cancelled => true,
            Self::Fetch { status_code, .. } => matches!(status_code, None | Some(429)),
            _ => false,
        }
    }

    pub fn status_code(&self) -> Option<u16> {
        match self {
            Self::Fetch { status_code, .. } => *status_code,
            _ => None,
        }
    }

    /// Only a gone URL (404/410) or non-feed content justifies redoing auto-discovery.
    pub fn invalidates_cached_url(&self) -> bool {
        matches!(
            self,
            Self::Parse { .. }
                | Self::Fetch {
                    status_code: Some(404 | 410),
                    ..
                }
        )
    }

    /// True when stripping conditional request validators (`If-None-Match` /
    /// `If-Modified-Since`) and retrying the exact URL once may recover.
    ///
    /// Auth/WAF/missing/server errors (403, 404, 410, 429, 5xx) and transport
    /// failures are never caused by validators and must not trigger retries.
    pub fn should_retry_without_validators(&self) -> bool {
        match self {
            Self::Fetch {
                status_code: Some(304 | 400 | 412),
                ..
            } => true,
            Self::Fetch {
                status_code: Some(200),
                cause,
                ..
            } => cause == "risposta vuota",
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FeedError;

    #[test]
    fn validator_retry_policy_only_allows_validator_specific_failures() {
        assert!(
            FeedError::fetch("https://a", "HTTP 412", Some(412)).should_retry_without_validators()
        );
        assert!(
            FeedError::fetch("https://a", "HTTP 400", Some(400)).should_retry_without_validators()
        );
        assert!(
            FeedError::fetch("https://a", "HTTP 304", Some(304)).should_retry_without_validators()
        );
        assert!(
            FeedError::fetch("https://a", "risposta vuota", Some(200))
                .should_retry_without_validators()
        );

        assert!(
            !FeedError::fetch("https://a", "HTTP 403", Some(403)).should_retry_without_validators()
        );
        assert!(
            !FeedError::fetch("https://a", "HTTP 404", Some(404)).should_retry_without_validators()
        );
        assert!(
            !FeedError::fetch("https://a", "HTTP 410", Some(410)).should_retry_without_validators()
        );
        assert!(
            !FeedError::fetch("https://a", "HTTP 503", Some(503)).should_retry_without_validators()
        );
        assert!(
            !FeedError::fetch("https://a", "Cloudflare JS challenge", Some(200))
                .should_retry_without_validators()
        );
        assert!(!FeedError::fetch("https://a", "timeout", None).should_retry_without_validators());
        assert!(!FeedError::parse("https://a", "bad xml").should_retry_without_validators());
        assert!(!FeedError::Cancelled.should_retry_without_validators());
    }
}
