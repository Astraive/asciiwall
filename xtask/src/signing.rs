//! Detached Ed25519 signing hooks and verification (REL-006, REL-007, REL-003).
//!
//! The release pipeline signs the exact bytes of a release manifest or a Windows payload
//! `inventory.json` with a protected Ed25519 key; consumers verify the detached signature against
//! a pinned public key before trusting anything the document lists. Which key is the production
//! key is a release-owner decision: these hooks take the key from a file chosen by the protected
//! signing environment and never embed one.
//!
//! Key and signature files hold either raw bytes (32-byte secret/public key, 64-byte signature) or
//! the same bytes as hex text.

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::release::{
    Error as ReleaseError, ReleaseManifest, ReleaseReceipt, Signature as ManifestSignature,
    verify_release,
};
use crate::update::SignatureState;

/// Typed signing failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigningError {
    /// A key file is not 32 raw bytes or 64 hex digits.
    MalformedKey,
    /// A signature file is not 64 raw bytes or 128 hex digits.
    MalformedSignature,
    /// The signature does not verify for this message and key.
    BadSignature,
    /// The manifest itself failed verification.
    Release(ReleaseError),
}

impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedKey => f.write_str("key must be 32 raw bytes or 64 hex digits"),
            Self::MalformedSignature => {
                f.write_str("signature must be 64 raw bytes or 128 hex digits")
            }
            Self::BadSignature => f.write_str("detached signature does not verify"),
            Self::Release(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SigningError {}

fn decode<const N: usize>(raw: &[u8]) -> Option<[u8; N]> {
    if raw.len() == N {
        return raw.try_into().ok();
    }
    let text = std::str::from_utf8(raw).ok()?.trim();
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0_u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Parses a 32-byte key (raw or hex).
pub fn parse_key(raw: &[u8]) -> Result<[u8; 32], SigningError> {
    decode::<32>(raw).ok_or(SigningError::MalformedKey)
}

/// Parses a 64-byte signature (raw or hex).
pub fn parse_signature(raw: &[u8]) -> Result<[u8; 64], SigningError> {
    decode::<64>(raw).ok_or(SigningError::MalformedSignature)
}

/// Lowercase hex.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Signing hook: the detached signature of `message` under `secret_key` (hex-encodable).
pub fn sign_detached(message: &[u8], secret_key: &[u8; 32]) -> [u8; 64] {
    SigningKey::from_bytes(secret_key).sign(message).to_bytes()
}

/// The public key for `secret_key`.
pub fn public_key(secret_key: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(secret_key)
        .verifying_key()
        .to_bytes()
}

/// Verifies a detached signature over the exact `message` bytes (strict: no malleable forms).
pub fn verify_detached(
    message: &[u8],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> Result<(), SigningError> {
    let key = VerifyingKey::from_bytes(public_key).map_err(|_| SigningError::MalformedKey)?;
    key.verify_strict(message, &Signature::from_bytes(signature))
        .map_err(|_| SigningError::BadSignature)
}

/// The [`SignatureState`] an update may rely on, derived cryptographically: `Missing` without a
/// signature, `Invalid` for a malformed or failing one, `Verified` only after verification.
pub fn signature_state(
    message: &[u8],
    signature: Option<&[u8]>,
    public_key: &[u8; 32],
) -> SignatureState {
    let Some(raw) = signature else {
        return SignatureState::Missing;
    };
    match parse_signature(raw).and_then(|sig| verify_detached(message, &sig, public_key)) {
        Ok(()) => SignatureState::Verified,
        Err(_) => SignatureState::Invalid,
    }
}

/// Verifies the manifest policy *and* the detached signature over the exact manifest bytes.
///
/// The verified detached signature is authoritative: it replaces any embedded `signature` record
/// (which cannot cover its own bytes) with one naming the verifying key and the digest of exactly
/// the bytes that were verified. A development manifest stays labelled development even with a
/// valid signature.
pub fn verify_release_signed(
    raw: &[u8],
    signature: &[u8],
    public_key: &[u8; 32],
) -> Result<ReleaseReceipt, SigningError> {
    let mut manifest = ReleaseManifest::from_bytes(raw).map_err(SigningError::Release)?;
    let signature = parse_signature(signature)?;
    verify_detached(raw, &signature, public_key)?;
    manifest.signature = Some(ManifestSignature {
        signer: format!("ed25519:{}", to_hex(public_key)),
        signed_manifest_sha256: manifest.raw_sha256.clone().unwrap_or_default(),
    });
    let mut receipt = verify_release(&manifest).map_err(SigningError::Release)?;
    receipt.signature_verified = true;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_signatures_parse_raw_or_hex_only() {
        assert_eq!(parse_key(&[1; 32]).unwrap(), [1; 32]);
        assert_eq!(parse_key(to_hex(&[2; 32]).as_bytes()).unwrap(), [2; 32]);
        assert_eq!(parse_key(b"short"), Err(SigningError::MalformedKey));
        assert_eq!(
            parse_signature(&[0; 63]),
            Err(SigningError::MalformedSignature)
        );
        let secret = [9_u8; 32];
        let sig = sign_detached(b"m", &secret);
        assert_eq!(parse_signature(to_hex(&sig).as_bytes()).unwrap(), sig);
        verify_detached(b"m", &sig, &public_key(&secret)).unwrap();
        assert_eq!(
            verify_detached(b"n", &sig, &public_key(&secret)),
            Err(SigningError::BadSignature)
        );
    }

    #[test]
    fn update_signature_state_comes_from_verification() {
        let secret = [5_u8; 32];
        let public = public_key(&secret);
        let sig = sign_detached(b"binary", &secret);
        assert_eq!(
            signature_state(b"binary", Some(&sig), &public),
            SignatureState::Verified
        );
        assert_eq!(
            signature_state(b"binarz", Some(&sig), &public),
            SignatureState::Invalid
        );
        assert_eq!(
            signature_state(b"binary", Some(b"junk"), &public),
            SignatureState::Invalid
        );
        assert_eq!(
            signature_state(b"binary", None, &public),
            SignatureState::Missing
        );
    }
}
