//! `daemonone-security` — peer identity and request authentication.
//!
//! * Every device owns an Ed25519 key pair. The hex-encoded public key is the
//!   **device id**, so an id cannot be claimed without the private key.
//! * Every message travels in an [`Envelope`] signed by the sender. The
//!   receiver verifies the signature, the timestamp window and (for requests)
//!   that the nonce was not seen before — authentication + replay protection.
//! * *Authorization* (is this device trusted?) is a separate decision made by
//!   the daemon against the `peers.trusted` flag in SQLite.
//!
//! Note: envelopes are signed, not encrypted. See docs/ARCHITECTURE.md.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use daemonone_core::time::now;
use daemonone_core::{Error, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};

/// The local device's key pair.
pub struct Identity {
    signing: SigningKey,
    device_id: String,
}

impl Identity {
    pub fn generate() -> Identity {
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        Identity::from_seed(seed)
    }

    pub fn from_seed(seed: [u8; 32]) -> Identity {
        let signing = SigningKey::from_bytes(&seed);
        let device_id = hex::encode(signing.verifying_key().to_bytes());
        Identity { signing, device_id }
    }

    /// Hex public key = device id.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Load the key from `path`, or create it (mode 0600 on Unix).
    pub fn load_or_create(path: &Path) -> Result<Identity> {
        if path.exists() {
            let text = std::fs::read_to_string(path)?;
            let bytes = hex::decode(text.trim())
                .map_err(|e| Error::Security(format!("corrupt identity key file: {e}")))?;
            let seed: [u8; 32] = bytes
                .try_into()
                .map_err(|_| Error::Security("identity key must be 32 bytes".into()))?;
            return Ok(Identity::from_seed(seed));
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let id = Identity::generate();
        write_secret(path, hex::encode(id.signing.to_bytes()).as_bytes())?;
        Ok(id)
    }

    /// Sign `body`. `nonce` is generated unless given (responses reuse the
    /// request's nonce so the client can bind reply to request).
    pub fn sign(&self, name: &str, body: String, nonce: Option<String>) -> Envelope {
        let nonce = nonce.unwrap_or_else(random_nonce);
        let mut env = Envelope {
            sender_id: self.device_id.clone(),
            sender_name: name.to_string(),
            timestamp: now(),
            nonce,
            body,
            signature: String::new(),
        };
        let sig = self.signing.sign(&env.signing_bytes());
        env.signature = hex::encode(sig.to_bytes());
        env
    }
}

#[cfg(unix)]
fn write_secret(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_secret(path: &Path, data: &[u8]) -> Result<()> {
    std::fs::write(path, data)?;
    Ok(())
}

/// Random 128-bit hex string.
pub fn random_nonce() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

/// A signed message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub sender_id: String,
    pub sender_name: String,
    pub timestamp: i64,
    pub nonce: String,
    pub body: String,
    pub signature: String,
}

impl Envelope {
    fn signing_bytes(&self) -> Vec<u8> {
        format!(
            "daemonone-v1\n{}\n{}\n{}\n{}\n{}",
            self.sender_id, self.sender_name, self.timestamp, self.nonce, self.body
        )
        .into_bytes()
    }

    /// Check that `signature` was produced by the key named in `sender_id`.
    pub fn verify_signature(&self) -> Result<()> {
        let key_bytes: [u8; 32] = hex::decode(&self.sender_id)
            .map_err(|_| Error::Security("sender id is not hex".into()))?
            .try_into()
            .map_err(|_| Error::Security("sender id has wrong length".into()))?;
        let key = VerifyingKey::from_bytes(&key_bytes)
            .map_err(|_| Error::Security("sender id is not a valid public key".into()))?;
        let sig_bytes: [u8; 64] = hex::decode(&self.signature)
            .map_err(|_| Error::Security("signature is not hex".into()))?
            .try_into()
            .map_err(|_| Error::Security("signature has wrong length".into()))?;
        let sig = Signature::from_bytes(&sig_bytes);
        key.verify(&self.signing_bytes(), &sig)
            .map_err(|_| Error::Security("invalid signature".into()))
    }

    /// Reject messages whose timestamp is too far from local time.
    pub fn check_fresh(&self, max_skew_secs: i64) -> Result<()> {
        let skew = (now() - self.timestamp).abs();
        if skew > max_skew_secs {
            return Err(Error::Security(format!(
                "message timestamp is {skew}s away from local time (max {max_skew_secs}s); \
                 check that both clocks are synchronised"
            )));
        }
        Ok(())
    }
}

/// Remembers recently seen `(sender, nonce)` pairs to stop replays.
pub struct NonceCache {
    seen: Mutex<HashMap<String, i64>>,
    ttl_secs: i64,
}

impl NonceCache {
    /// `ttl_secs` should exceed twice the allowed clock skew.
    pub fn new(ttl_secs: i64) -> NonceCache {
        NonceCache { seen: Mutex::new(HashMap::new()), ttl_secs }
    }

    /// `true` if the nonce is new (and is now remembered); `false` on replay.
    pub fn check_and_insert(&self, sender: &str, nonce: &str, at: i64) -> bool {
        let mut seen = match self.seen.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let ttl = self.ttl_secs;
        seen.retain(|_, t| at - *t <= ttl);
        let key = format!("{sender}:{nonce}");
        if seen.contains_key(&key) {
            return false;
        }
        seen.insert(key, at);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        let id = Identity::generate();
        let env = id.sign("laptop", "{\"type\":\"Ping\"}".into(), None);
        env.verify_signature().unwrap();
        env.check_fresh(60).unwrap();
        assert_eq!(env.sender_id, id.device_id());
        assert_eq!(id.device_id().len(), 64);
    }

    #[test]
    fn tampering_is_detected() {
        let id = Identity::generate();
        let mut env = id.sign("a", "body".into(), None);
        env.body = "other".into();
        assert!(env.verify_signature().is_err());
        let mut env = id.sign("a", "body".into(), None);
        env.sender_name = "mallory".into();
        assert!(env.verify_signature().is_err());
        let mut env = id.sign("a", "body".into(), None);
        env.nonce = "00".into();
        assert!(env.verify_signature().is_err());
    }

    #[test]
    fn cannot_claim_someone_elses_id() {
        let alice = Identity::generate();
        let mallory = Identity::generate();
        let mut env = mallory.sign("mallory", "x".into(), None);
        env.sender_id = alice.device_id().to_string();
        assert!(env.verify_signature().is_err());
    }

    #[test]
    fn stale_messages_are_rejected() {
        let id = Identity::generate();
        let mut env = id.sign("a", "b".into(), None);
        env.timestamp -= 1000;
        // signature no longer matches, but freshness is checked independently
        assert!(env.check_fresh(120).is_err());
    }

    #[test]
    fn nonce_replay_blocked_and_expires() {
        let c = NonceCache::new(100);
        assert!(c.check_and_insert("a", "n1", 1000));
        assert!(!c.check_and_insert("a", "n1", 1001));
        assert!(c.check_and_insert("b", "n1", 1001)); // different sender
        assert!(c.check_and_insert("a", "n1", 1200)); // expired
    }

    #[test]
    fn key_file_roundtrip_is_stable() {
        let dir = std::env::temp_dir().join(format!("daemonone-key-{}", std::process::id()));
        let path = dir.join("id.key");
        let a = Identity::load_or_create(&path).unwrap();
        let b = Identity::load_or_create(&path).unwrap();
        assert_eq!(a.device_id(), b.device_id());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
