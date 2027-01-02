//! Where the node gets the pass it shows to Relay.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;

use crate::deviceauth;

pub type AccessToken<'a> = Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;

/// A source of Relay access tokens. The node asks before every connection and
/// about every 30 seconds while connected, so a source keeps its token until it
/// is close to expiring.
///
/// An error that starts with `auth_required:` stops the node until the person
/// signs in again. Any other error is retried.
pub trait RelayAuth: Send + Sync {
    fn access_token(&self) -> AccessToken<'_>;

    /// Forget a sign-in that Relay refused.
    fn forget(&self) {}
}

/// The node app's own sign-in, kept in a file only this user can read.
pub struct SavedSignIn(pub PathBuf);

impl SavedSignIn {
    pub fn shared(path: PathBuf) -> Arc<dyn RelayAuth> {
        Arc::new(Self(path))
    }
}

impl RelayAuth for SavedSignIn {
    fn access_token(&self) -> AccessToken<'_> {
        Box::pin(async { Ok(deviceauth::load_fresh(&self.0).await?.access_token) })
    }

    fn forget(&self) {
        deviceauth::clear(&self.0);
    }
}
