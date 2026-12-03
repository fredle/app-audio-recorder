//! The one-off unlock. A licence key is the buyer's email signed with
//! Ed25519 by the licence server; it is checked here offline against the
//! embedded public key, so the app never phones home.
//!
//! Key format: `AAR1.<base64url email>.<base64url signature>`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};

/// Where "Buy" sends people. While this is empty the app has no paid tier at
/// all: the limit is off, so a build can never ship a paywall that nobody can
/// pay. Fill in this and `PUBLIC_KEY` together when the licence server exists.
pub const BUY_URL: &str = "https://recorder.highbough.org/buy";

/// Seconds a recording may last without a licence.
pub const FREE_SECONDS: u64 = 10 * 60;

/// Public half of the licence server's signing key (base64url, 32 bytes).
const PUBLIC_KEY: &str = "Z7HoOdcy6NbGYtsnNy7aHuwfx1y0DcDx3GfTyTNaWq4";

const PREFIX: &str = "AAR1";

pub fn paid_tier_enabled() -> bool {
    !BUY_URL.is_empty() && !PUBLIC_KEY.is_empty()
}

/// Returns the licensed email if `key` is genuine.
pub fn verify(key: &str) -> Option<String> {
    let public = URL_SAFE_NO_PAD.decode(PUBLIC_KEY).ok()?;
    verify_with(public.as_slice().try_into().ok()?, key)
}

fn verify_with(public_key: &[u8; 32], key: &str) -> Option<String> {
    // Keys get pasted from emails and web pages: tolerate stray whitespace.
    let key: String = key.chars().filter(|c| !c.is_whitespace()).collect();
    let mut parts = key.split('.');
    let (prefix, email, signature) = (parts.next()?, parts.next()?, parts.next()?);
    if prefix != PREFIX || parts.next().is_some() {
        return None;
    }
    let email = URL_SAFE_NO_PAD.decode(email).ok()?;
    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    let signature = Signature::from_slice(&signature).ok()?;
    let verifying_key = VerifyingKey::from_bytes(public_key).ok()?;
    verifying_key.verify_strict(&email, &signature).ok()?;
    String::from_utf8(email).ok()
}

/// The longest a recording may run, in seconds, or `None` for no limit.
pub fn recording_limit(licensed: bool) -> Option<u64> {
    if licensed || !paid_tier_enabled() { None } else { Some(FREE_SECONDS) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn issue(signing_key: &SigningKey, email: &str) -> String {
        let signature = signing_key.sign(email.as_bytes());
        format!(
            "{PREFIX}.{}.{}",
            URL_SAFE_NO_PAD.encode(email),
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        )
    }

    #[test]
    fn accepts_a_genuine_key_and_returns_the_email() {
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let public = signing_key.verifying_key().to_bytes();
        let key = issue(&signing_key, "buyer@example.com");
        assert_eq!(verify_with(&public, &key).as_deref(), Some("buyer@example.com"));
        let messy = format!("  {}\n{} ", &key[..20], &key[20..]);
        assert_eq!(verify_with(&public, &messy).as_deref(), Some("buyer@example.com"));
    }

    #[test]
    fn rejects_forged_altered_and_malformed_keys() {
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let public = signing_key.verifying_key().to_bytes();
        let other = SigningKey::from_bytes(&[8u8; 32]);
        assert_eq!(verify_with(&public, &issue(&other, "a@b.c")), None);

        let key = issue(&signing_key, "a@b.c");
        let signature = key.rsplit('.').next().unwrap();
        let swapped = format!("{PREFIX}.{}.{signature}", URL_SAFE_NO_PAD.encode("z@b.c"));
        assert_eq!(verify_with(&public, &swapped), None);

        for bad in ["", "AAR1", "AAR1..", "AAR2.YQ.YQ", "not a key", &format!("{key}.x")] {
            assert_eq!(verify_with(&public, bad), None, "{bad}");
        }
    }

    #[test]
    fn embedded_public_key_is_well_formed() {
        let bytes = URL_SAFE_NO_PAD.decode(PUBLIC_KEY).unwrap();
        let bytes: [u8; 32] = bytes.as_slice().try_into().unwrap();
        assert!(VerifyingKey::from_bytes(&bytes).is_ok());
        assert_eq!(verify("AAR1.YQ.YQ"), None);
    }

    /// A key made by the server's issueKey logic (server/src/app.ts) with the
    /// real signing key, for a dummy email: proves server and app agree.
    #[test]
    fn accepts_a_key_issued_by_the_server() {
        let key = "AAR1.dGVzdC12ZWN0b3JAZXhhbXBsZS5jb20.nYo_Yj9jyaCj1HfgezqnnjFOXYlopKi484KGDZHdogCWdZ04gBil2-djCFvJuSImboIbozp8lgSy3bReJqcrCg";
        assert_eq!(verify(key).as_deref(), Some("test-vector@example.com"));
    }

    #[test]
    fn limit_applies_to_unlicensed_only() {
        assert_eq!(recording_limit(true), None);
        assert!(paid_tier_enabled());
        assert_eq!(recording_limit(false), Some(FREE_SECONDS));
    }
}
