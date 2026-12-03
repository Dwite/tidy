//! The macOS Keychain store. It touches the real login Keychain, which can prompt, so it is
//! `#[ignore]`d: run it by hand with `cargo test -p tidy-chat --test keychain -- --ignored`.
//! It writes one item under a throwaway service name and removes it.
#![cfg(target_os = "macos")]

use tidy_chat::{ChatGptTokens, Credential, KeychainStore, Secret, TokenStore};

#[test]
#[ignore = "touches the real login Keychain"]
fn the_keychain_keeps_a_credential_between_calls() {
    let service = format!("tidy-chat-test-{}", std::process::id());
    let store = KeychainStore::new(service, "credential");
    assert_eq!(store.load().unwrap(), None);
    let c = Credential::ChatGpt(ChatGptTokens {
        access_token: Secret::new("test-access"),
        refresh_token: Secret::new("test-refresh"),
        id_token: None,
        account_id: Some("acct".to_owned()),
        expires_at: Some(1),
    });
    store.save(&c).unwrap();
    assert_eq!(store.load().unwrap(), Some(c));
    let key = Credential::ApiKey {
        key: Secret::new("sk-test"),
    };
    store.save(&key).unwrap();
    assert_eq!(store.load().unwrap(), Some(key), "save replaces");
    store.clear().unwrap();
    assert_eq!(store.load().unwrap(), None);
    store.clear().unwrap();
}
