use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn der_length(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().position(|&b| b != 0).unwrap_or(7);
        out.push(0x80 | (8 - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    der_length(content.len(), &mut out);
    out.extend_from_slice(content);
    out
}

/// Wrap a PKCS#1 `RSAPrivateKey` DER in a PKCS#8 `PrivateKeyInfo` so ring's
/// `from_pkcs8` accepts the legacy `BEGIN RSA PRIVATE KEY` files GitHub Apps
/// still hand out.
pub fn wrap_pkcs1_in_pkcs8(pkcs1: &[u8]) -> Vec<u8> {
    const RSA_ALGORITHM_ID: [u8; 15] = [
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    let mut content = Vec::new();
    content.extend_from_slice(&[0x02, 0x01, 0x00]);
    content.extend_from_slice(&RSA_ALGORITHM_ID);
    content.extend_from_slice(&der_tlv(0x04, pkcs1));
    der_tlv(0x30, &content)
}

/// Parse a GitHub App PEM key (PKCS#1 or PKCS#8) into a ring RSA key pair.
pub fn rsa_key_pair_from_pem(pem: &str) -> Result<RsaKeyPair, String> {
    let b64: String = pem
        .lines()
        .filter(|line| !line.trim_start().starts_with("-----"))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("");
    let der = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|err| format!("invalid GitHub App private key: {err}"))?;
    let pkcs8 = if pem.contains("BEGIN RSA PRIVATE KEY") {
        wrap_pkcs1_in_pkcs8(&der)
    } else {
        der
    };
    RsaKeyPair::from_pkcs8(&pkcs8).map_err(|err| format!("invalid GitHub App private key: {err}"))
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
    let key = rsa_key_pair_from_pem(private_key_pem)?;
    let rng = SystemRandom::new();
    let mut signature = vec![0u8; key.public().modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut signature)
        .map_err(|err| format!("could not sign GitHub App JWT: {err}"))?;
    Ok(format!("{signing_input}.{}", base64url(&signature)))
}
