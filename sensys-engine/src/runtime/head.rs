//! Tree heads: the commitment a decision is made against, and the signed form
//! an SDK keeps as its trusted head.

use super::KernelError;
use crate::artifact::to_canonical_cbor_value;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

pub const SIGNED_TREE_HEAD_FORMAT: &str = "sensys.sth.v1";

/// Merkle commitment to a run's full history under one bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeHead {
    pub run_id: Option<String>,
    pub bundle_hash: String,
    pub tree_size: u64,
    pub root: String,
}

/// A tree head signed by the SDK's key. `snapshot_digest`, when present, is the
/// SHA-256 of the exact snapshot exported with this head, which authenticates the
/// kernel's retained state (not only the history).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedTreeHead {
    pub format: String,
    pub head: TreeHead,
    pub snapshot_digest: Option<String>,
    pub signature: String,
}

pub trait HeadSigner {
    fn sign(&self, message: &[u8]) -> Vec<u8>;
}

pub trait HeadVerifier {
    fn verify(&self, message: &[u8], signature: &[u8]) -> bool;
}

impl HeadSigner for SigningKey {
    fn sign(&self, message: &[u8]) -> Vec<u8> {
        Signer::sign(self, message).to_bytes().to_vec()
    }
}

impl HeadVerifier for VerifyingKey {
    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        Signature::from_slice(signature)
            .is_ok_and(|signature| Verifier::verify(self, message, &signature).is_ok())
    }
}

fn signing_message(
    head: &TreeHead,
    snapshot_digest: &Option<String>,
) -> Result<Vec<u8>, KernelError> {
    to_canonical_cbor_value(&(SIGNED_TREE_HEAD_FORMAT, head, snapshot_digest))
        .map_err(|err| KernelError::Serialization(err.to_string()))
}

impl SignedTreeHead {
    pub fn sign(
        head: TreeHead,
        snapshot_digest: Option<String>,
        signer: &dyn HeadSigner,
    ) -> Result<Self, KernelError> {
        let signature = hex::encode(signer.sign(&signing_message(&head, &snapshot_digest)?));
        Ok(Self {
            format: SIGNED_TREE_HEAD_FORMAT.into(),
            head,
            snapshot_digest,
            signature,
        })
    }

    pub fn verify(&self, verifier: &dyn HeadVerifier) -> Result<(), KernelError> {
        let signature = hex::decode(&self.signature).map_err(|_| KernelError::InvalidSignedHead)?;
        if self.format != SIGNED_TREE_HEAD_FORMAT
            || !verifier.verify(
                &signing_message(&self.head, &self.snapshot_digest)?,
                &signature,
            )
        {
            return Err(KernelError::InvalidSignedHead);
        }
        Ok(())
    }
}

/// How an imported snapshot relates to the trusted head it was checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadVerification {
    /// Same tree and, when the head carries a snapshot digest, the same snapshot bytes.
    Exact,
    /// The snapshot's history extends the trusted head's history (append-only).
    Extends,
}
