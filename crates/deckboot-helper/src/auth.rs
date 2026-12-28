use std::collections::BTreeSet;

use crate::model::HelperError;

/// Verified local IPC caller credentials (from `SO_PEERCRED` on Linux).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerCredentials {
    pub uid: u32,
    pub gid: u32,
    pub supplementary_gids: Vec<u32>,
    pub pid: Option<u32>,
}

/// Fail-closed peer credential authorization policy for the Privileged Helper IPC surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerAuthPolicy {
    allowed_uids: BTreeSet<u32>,
    allowed_gids: BTreeSet<u32>,
}

impl PeerAuthPolicy {
    /// Creates a policy that permits `root` (`uid == 0`) plus the explicitly listed UIDs and GIDs.
    #[must_use]
    pub fn new(
        allowed_uids: impl IntoIterator<Item = u32>,
        allowed_gids: impl IntoIterator<Item = u32>,
    ) -> Self {
        Self {
            allowed_uids: allowed_uids.into_iter().collect(),
            allowed_gids: allowed_gids.into_iter().collect(),
        }
    }

    /// Creates a strictest policy permitting only `root` (`uid == 0`).
    #[must_use]
    pub fn root_only() -> Self {
        Self::new([], [])
    }

    /// SteamOS default production policy: permits `root` (0) and the Steam Deck local console
    /// user `deck` (UID 1000).
    #[must_use]
    pub fn steamos_default() -> Self {
        Self::new([1000], [])
    }

    /// A privileged server must never open an arbitrary EFI path chosen by an
    /// ordinary console peer. An unprivileged sandbox may serve its own UID.
    pub fn authorize_install(
        &self,
        creds: &PeerCredentials,
        service_uid: u32,
    ) -> Result<(), HelperError> {
        self.authorize(creds)?;
        if creds.uid != 0 && creds.uid != service_uid {
            return Err(HelperError::PermissionDenied {
                detail: "only an elevated installer can select a host EFI source".into(),
            });
        }
        Ok(())
    }

    /// Authorizes `creds`, returning [`HelperError::PermissionDenied`] on any unauthorized peer.
    pub fn authorize(&self, creds: &PeerCredentials) -> Result<(), HelperError> {
        if creds.uid == 0 {
            return Ok(());
        }
        if self.allowed_uids.contains(&creds.uid) {
            return Ok(());
        }
        if self.allowed_gids.contains(&creds.gid)
            || creds
                .supplementary_gids
                .iter()
                .any(|g| self.allowed_gids.contains(g))
        {
            return Ok(());
        }
        Err(HelperError::PermissionDenied {
            detail: format!(
                "unauthorized peer credentials (uid={}, gid={}, pid={:?})",
                creds.uid, creds.gid, creds.pid
            ),
        })
    }
}
