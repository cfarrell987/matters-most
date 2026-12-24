use thiserror::Error;

/// Error id the server returns (with a 401) when a second factor is needed.
pub const MFA_REQUIRED_ERROR_ID: &str = "mfa.validate_token.authenticate.app_error";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApiError {
    #[error("server error {status} ({id}): {message}")]
    Http {
        status: u16,
        id: String,
        message: String,
    },
    #[error("multi-factor authentication required")]
    MfaRequired,
    #[error("unauthorized")]
    Unauthorized,
    #[error("network error: {0}")]
    Network(String),
    #[error("could not decode response: {0}")]
    Decode(String),
    #[error("invalid server url: {0}")]
    InvalidUrl(String),
}
