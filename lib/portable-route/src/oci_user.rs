//! The explicit numeric execution identity of an OCI route.

use anyhow::{Context, Result, ensure};

/// An explicitly requested numeric identity inside the OCI sandbox. This does
/// not grant host ownership or authorize initialization of a state directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OciUser {
    pub uid: u32,
    pub gid: u32,
}
impl OciUser {
    pub fn validate(self) -> Result<Self> {
        ensure!(
            (1..u32::MAX).contains(&self.uid) && (1..u32::MAX).contains(&self.gid),
            "oci_user_unauthorized: OCI execution identity must have nonzero mapped UID and GID"
        );
        Ok(self)
    }
}
impl std::str::FromStr for OciUser {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        let (uid, gid) = value
            .split_once(':')
            .context("oci_user_invalid: use numeric UID:GID")?;
        ensure!(
            !uid.is_empty()
                && !gid.is_empty()
                && uid
                    .bytes()
                    .chain(gid.bytes())
                    .all(|byte| byte.is_ascii_digit()),
            "oci_user_invalid: use numeric UID:GID"
        );
        Self {
            uid: uid.parse()?,
            gid: gid.parse()?,
        }
        .validate()
    }
}
