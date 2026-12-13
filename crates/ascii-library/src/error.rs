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
    TrustRootTooLarge,
    TrustRootMalformed,
    TrustRootInvalid,
    InvalidNamespace,
    NamespaceMismatch,
    RootVersionNotSequential,
    RootExpired,
    ThresholdNotMet,
    RevokedKey,
    WrongKeyRole,
    UnauthorizedCatalog,
    UnauthorizedOrigin,
    ExecutableUrl,
    SequenceReuse,
    LifetimeTooLong,
    SizeMismatch,
    HashMismatch,
    MetadataNotFresh,
    NotInCatalog,
    TrustStateCorrupt,
    TrustStateVersion,
    TrustStateIo,
    TrustStateConflict,
    RecoveryInvalid,
    ReceiptInvalid,
    StagedReceipt,
    ReceiptNotCommitted,
    IdentityConflict,
    IndexCorrupt,
    IndexVersion,
    IndexIo,
    IndexLocked,
    IndexTooLarge,
    TagInvalid,
    EntryNotFound,
    QueryInvalid,
    ConsentRequired,
    PrivateAddress,
    RedirectRejected,
    TlsFailure,
    NetworkFailure,
    ResponseTooLarge,
    ContentTypeRejected,
    HttpStatus,
    Cancelled,
    DownloadIo,
    DownloadBusy,
    ResumeInvalid,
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
            Self::TrustRootTooLarge => "trust_root_too_large",
            Self::TrustRootMalformed => "trust_root_malformed",
            Self::TrustRootInvalid => "trust_root_invalid",
            Self::InvalidNamespace => "invalid_namespace",
            Self::NamespaceMismatch => "namespace_mismatch",
            Self::RootVersionNotSequential => "root_version_not_sequential",
            Self::RootExpired => "root_expired",
            Self::ThresholdNotMet => "threshold_not_met",
            Self::RevokedKey => "revoked_key",
            Self::WrongKeyRole => "wrong_key_role",
            Self::UnauthorizedCatalog => "unauthorized_catalog",
            Self::UnauthorizedOrigin => "unauthorized_origin",
            Self::ExecutableUrl => "executable_url",
            Self::SequenceReuse => "sequence_reuse",
            Self::LifetimeTooLong => "lifetime_too_long",
            Self::SizeMismatch => "size_mismatch",
            Self::HashMismatch => "hash_mismatch",
            Self::MetadataNotFresh => "metadata_not_fresh",
            Self::NotInCatalog => "not_in_catalog",
            Self::TrustStateCorrupt => "trust_state_corrupt",
            Self::TrustStateVersion => "trust_state_version",
            Self::TrustStateIo => "trust_state_io",
            Self::TrustStateConflict => "trust_state_conflict",
            Self::RecoveryInvalid => "recovery_invalid",
            Self::ReceiptInvalid => "receipt_invalid",
            Self::StagedReceipt => "staged_receipt",
            Self::ReceiptNotCommitted => "receipt_not_committed",
            Self::IdentityConflict => "identity_conflict",
            Self::IndexCorrupt => "index_corrupt",
            Self::IndexVersion => "index_version",
            Self::IndexIo => "index_io",
            Self::IndexLocked => "index_locked",
            Self::IndexTooLarge => "index_too_large",
            Self::TagInvalid => "tag_invalid",
            Self::EntryNotFound => "entry_not_found",
            Self::QueryInvalid => "query_invalid",
            Self::ConsentRequired => "consent_required",
            Self::PrivateAddress => "private_address",
            Self::RedirectRejected => "redirect_rejected",
            Self::TlsFailure => "tls_failure",
            Self::NetworkFailure => "network_failure",
            Self::ResponseTooLarge => "response_too_large",
            Self::ContentTypeRejected => "content_type_rejected",
            Self::HttpStatus => "http_status",
            Self::Cancelled => "cancelled",
            Self::DownloadIo => "download_io",
            Self::DownloadBusy => "download_busy",
            Self::ResumeInvalid => "resume_invalid",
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
