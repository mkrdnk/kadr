//! Each Kadr profile uses a separate native credential item.
use crate::{Result, rutracker_credentials::platform};
pub fn load(profile: &str) -> Result<Option<Vec<u8>>> {
    platform::load(&format!("trakt:{profile}"))
}
pub fn store(profile: &str, bytes: &[u8]) -> Result<()> {
    platform::store(&format!("trakt:{profile}"), bytes, || true)
}
pub fn forget(profile: &str) -> Result<()> {
    platform::forget(&format!("trakt:{profile}"))
}
