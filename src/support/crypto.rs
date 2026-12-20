use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// RS256 JWT for a GitHub App: `base64url(header).base64url(payload).sig`,
/// backdated 60s and valid 600s (GitHub's maximum).
pub fn sign_rs256_jwt(app_id: &str, private_key_pem: &str, now_sec: i64) -> Result<String, String> {
    if private_key_pem.trim().is_empty() {
        return Err("GitHub App private key is required".to_string());
    }
    let header = base64url(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = base64url(
        format!(
            r#"{{"iat":{},"exp":{},"iss":"{}"}}"#,
            now_sec - 60,
            now_sec + 600,
            app_id
        )
        .as_bytes(),
    );
    let signing_input = format!("{header}.{payload}");
    let b64: String = private_key_pem
        .lines()
        .filter(|line| !line.trim_start().starts_with("-----"))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("");
    let der = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|err| format!("invalid GitHub App private key: {err}"))?;
    let key = RsaKeyPair::from_pkcs8(&der).map_err(|err| format!("invalid GitHub App private key: {err}"))?;
    let rng = SystemRandom::new();
    let mut signature = vec![0u8; key.public().modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut signature)
        .map_err(|err| format!("could not sign GitHub App JWT: {err}"))?;
    Ok(format!("{signing_input}.{}", base64url(&signature)))
}
