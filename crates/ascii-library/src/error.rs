use std::fmt;

/// Stable, machine-readable rejection reason. Strings never change meaning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    CatalogTooLarge,
    EnvelopeTooLarge,
    EnvelopeMalformed,
    UnsupportedScheme,
    InvalidKeyId,
    UnknownKey,
    InvalidTrustKey,
    SignatureEncoding,
    SignatureLength,
    SignatureInvalid,
    CatalogNotUtf8,
    JsonTooDeep,
    JsonMalformed,
    SchemaViolation,
    TooManyEntries,
    InvalidTimestamp,
    TimestampOrder,
    DuplicateEntry,
    SourceFeatureMismatch,
    InvalidUrl,
    Rollback,
    ManifestMismatch,
}

impl ErrorCode {
    /// Stable code string for logs and UI mapping.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CatalogTooLarge => "catalog_too_large",
            Self::EnvelopeTooLarge => "envelope_too_large",
            Self::EnvelopeMalformed => "envelope_malformed",
            Self::UnsupportedScheme => "unsupported_scheme",
            Self::InvalidKeyId => "invalid_key_id",
            Self::UnknownKey => "unknown_key",
            Self::InvalidTrustKey => "invalid_trust_key",
            Self::SignatureEncoding => "signature_encoding",
            Self::SignatureLength => "signature_length",
            Self::SignatureInvalid => "signature_invalid",
            Self::CatalogNotUtf8 => "catalog_not_utf8",
            Self::JsonTooDeep => "json_too_deep",
            Self::JsonMalformed => "json_malformed",
            Self::SchemaViolation => "schema_violation",
            Self::TooManyEntries => "too_many_entries",
            Self::InvalidTimestamp => "invalid_timestamp",
            Self::TimestampOrder => "timestamp_order",
            Self::DuplicateEntry => "duplicate_entry",
            Self::SourceFeatureMismatch => "source_feature_mismatch",
            Self::InvalidUrl => "invalid_url",
            Self::Rollback => "rollback",
            Self::ManifestMismatch => "manifest_mismatch",
        }
    }
}

/// Sanitized failure: stable code, a JSON-path-like location and a fixed
/// message. Untrusted catalog text is never echoed back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Error {
    pub code: ErrorCode,
    pub location: String,
    pub message: &'static str,
}

impl Error {
    pub(crate) fn new(code: ErrorCode, location: impl Into<String>, message: &'static str) -> Self {
        Self {
            code,
            location: location.into(),
            message,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} at {}: {}",
            self.code.as_str(),
            self.location,
            self.message
        )
    }
}

impl std::error::Error for Error {}
