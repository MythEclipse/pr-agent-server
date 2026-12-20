use app::support::crypto::{rsa_key_pair_from_pem, sign_rs256_jwt};
use base64::{Engine, engine::general_purpose::STANDARD as base64};
use rand::rng;
use rsa::{PrivateKey, pkcs1::EncodeRsaPrivateKey, pkcs8::EncodePrivateKey};

/// Generate a fresh RSA key and PEM-encode it with the requested tag
/// (`RSA PRIVATE KEY` for PKCS#1, `PRIVATE KEY` for PKCS#8).
fn pem_pair(tag: &str) -> String {
    let mut rng = rng();
    let key = PrivateKey::new(&mut rng, 2048).expect("failed to generate test RSA key");
    let der = match tag {
        "RSA PRIVATE KEY" => key
            .to_pkcs1_der()
            .expect("failed to serialize PKCS#1 key")
            .as_bytes()
            .to_vec(),
        "PRIVATE KEY" => key
            .to_pkcs8_der()
            .expect("failed to serialize PKCS#8 key")
            .as_bytes()
            .to_vec(),
        _ => panic!("unsupported PEM tag: {tag}"),
    };
    let encoded = base64.encode(&der);
    let mut pem = format!("-----BEGIN {tag}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str(&format!("-----END {tag}-----\n"));
    pem
}

#[test]
fn signs_github_app_jwt_with_pkcs1_pem() {
    let pem = pem_pair("RSA PRIVATE KEY");
    assert!(rsa_key_pair_from_pem(&pem).is_ok());
    let jwt = sign_rs256_jwt("12345", &pem, 1_700_000_000).expect("pkcs1 key must sign");
    assert_eq!(jwt.split('.').count(), 3);
}

#[test]
fn signs_github_app_jwt_with_pkcs8_pem() {
    let pem = pem_pair("PRIVATE KEY");
    assert!(rsa_key_pair_from_pem(&pem).is_ok());
    let jwt = sign_rs256_jwt("12345", &pem, 1_700_000_000).expect("pkcs8 key must sign");
    assert_eq!(jwt.split('.').count(), 3);
}

#[test]
fn rejects_garbage_key() {
    assert!(rsa_key_pair_from_pem("[REDACTED PRIVATE KEY]").is_err());
}
