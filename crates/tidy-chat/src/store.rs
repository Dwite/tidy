//! Where the credential lives: the macOS Keychain in the app, memory in tests.

use std::sync::{Mutex, PoisonError};

use crate::creds::Credential;

/// The store failed. The message names the kind only: the Keychain's own text can carry an
/// account name, and a store never prints a secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("the credential store refused: {0}")]
    Refused(&'static str),
    #[error("the stored credential does not parse")]
    Corrupt,
}

/// One credential, kept between runs. Calls may block (the Keychain may ask the user), so
/// [`Auth`](crate::Auth) calls them on a blocking thread.
pub trait TokenStore: Send + Sync + 'static {
    /// The credential, or `None` when nothing is stored.
    fn load(&self) -> Result<Option<Credential>, StoreError>;
    /// Replace the credential.
    fn save(&self, credential: &Credential) -> Result<(), StoreError>;
    /// Remove the credential. Removing nothing is not an error.
    fn clear(&self) -> Result<(), StoreError>;
}

/// A store in memory: tests, and a run that must not touch the Keychain.
#[derive(Default)]
pub struct MemTokenStore(Mutex<Option<Credential>>);

impl MemTokenStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(credential: Credential) -> Self {
        Self(Mutex::new(Some(credential)))
    }
}

impl std::fmt::Debug for MemTokenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemTokenStore(<redacted>)")
    }
}

impl TokenStore for MemTokenStore {
    fn load(&self) -> Result<Option<Credential>, StoreError> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone())
    }

    fn save(&self, credential: &Credential) -> Result<(), StoreError> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(credential.clone());
        Ok(())
    }

    fn clear(&self) -> Result<(), StoreError> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub use keychain::KeychainStore;

#[cfg(target_os = "macos")]
mod keychain {
    use security_framework::base::Error;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    use super::{Credential, StoreError, TokenStore};

    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    /// The credential as one generic password in the macOS login Keychain, as JSON.
    #[derive(Clone, Debug)]
    pub struct KeychainStore {
        service: String,
        account: String,
    }

    impl KeychainStore {
        /// The item `service` and `account` name. The app picks them once; changing them signs
        /// the user out.
        pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
            Self {
                service: service.into(),
                account: account.into(),
            }
        }
    }

    fn refused(e: Error) -> StoreError {
        // The status code says what went wrong; the message may name the item.
        match e.code() {
            -128 => StoreError::Refused("the user cancelled"),
            -25293 => StoreError::Refused("authorization failed"),
            -25308 => StoreError::Refused("user interaction is not allowed"),
            _ => StoreError::Refused("the Keychain failed"),
        }
    }

    impl TokenStore for KeychainStore {
        fn load(&self) -> Result<Option<Credential>, StoreError> {
            match get_generic_password(&self.service, &self.account) {
                Ok(bytes) => serde_json::from_slice(&bytes)
                    .map(Some)
                    .map_err(|_| StoreError::Corrupt),
                Err(e) if e.code() == NOT_FOUND => Ok(None),
                Err(e) => Err(refused(e)),
            }
        }

        fn save(&self, credential: &Credential) -> Result<(), StoreError> {
            let bytes =
                serde_json::to_vec(credential).map_err(|_| StoreError::Refused("not encodable"))?;
            set_generic_password(&self.service, &self.account, &bytes).map_err(refused)
        }

        fn clear(&self) -> Result<(), StoreError> {
            match delete_generic_password(&self.service, &self.account) {
                Ok(()) => Ok(()),
                Err(e) if e.code() == NOT_FOUND => Ok(()),
                Err(e) => Err(refused(e)),
            }
        }
    }
}
