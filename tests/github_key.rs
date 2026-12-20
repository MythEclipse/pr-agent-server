use app::support::crypto::{rsa_key_pair_from_pem, sign_rs256_jwt};

#[test]
fn signs_github_app_jwt_with_pkcs1_pem() {
    let pem = include_str!("fixtures/github-app-pkcs1.pem");
    assert!(rsa_key_pair_from_pem(pem).is_ok());
    let jwt = sign_rs256_jwt("12345", pem, 1_700_000_000).expect("pkcs1 key must sign");
    assert_eq!(jwt.split('.').count(), 3);
}

#[test]
fn signs_github_app_jwt_with_pkcs8_pem() {
    let pem = include_str!("fixtures/github-app-pkcs8.pem");
    assert!(rsa_key_pair_from_pem(pem).is_ok());
    let jwt = sign_rs256_jwt("12345", pem, 1_700_000_000).expect("pkcs8 key must sign");
    assert_eq!(jwt.split('.').count(), 3);
}

#[test]
fn rejects_garbage_key() {
    assert!(rsa_key_pair_from_pem("-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----").is_err());
}
