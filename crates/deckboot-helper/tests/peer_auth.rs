use deckboot_helper::{HelperError, PeerAuthPolicy, PeerCredentials};

#[test]
fn root_uid_is_always_allowed() {
    let policy = PeerAuthPolicy::root_only();
    let creds = PeerCredentials {
        uid: 0,
        gid: 0,
        supplementary_gids: vec![],
        pid: Some(1234),
    };
    assert!(policy.authorize(&creds).is_ok());
}

#[test]
fn configured_uid_is_allowed_and_other_uids_are_denied() {
    let policy = PeerAuthPolicy::new([1000], []);
    let deck_user = PeerCredentials {
        uid: 1000,
        gid: 1000,
        supplementary_gids: vec![998],
        pid: Some(4321),
    };
    let stranger = PeerCredentials {
        uid: 65534,
        gid: 65534,
        supplementary_gids: vec![],
        pid: Some(9999),
    };

    assert!(policy.authorize(&deck_user).is_ok());
    let err = policy.authorize(&stranger).unwrap_err();
    assert!(matches!(err, HelperError::PermissionDenied { .. }));
}

#[test]
fn configured_gid_and_supplementary_gid_allowed_while_unauthorized_denied() {
    let policy = PeerAuthPolicy::new([], [998]);
    let wheel_primary = PeerCredentials {
        uid: 1001,
        gid: 998,
        supplementary_gids: vec![],
        pid: None,
    };
    let wheel_supp = PeerCredentials {
        uid: 1002,
        gid: 1002,
        supplementary_gids: vec![100, 998],
        pid: Some(500),
    };
    let unprivileged = PeerCredentials {
        uid: 1003,
        gid: 1003,
        supplementary_gids: vec![100],
        pid: Some(501),
    };

    assert!(policy.authorize(&wheel_primary).is_ok());
    assert!(policy.authorize(&wheel_supp).is_ok());
    assert!(matches!(
        policy.authorize(&unprivileged).unwrap_err(),
        HelperError::PermissionDenied { .. }
    ));
}

#[test]
fn empty_allowlist_permits_only_root() {
    let policy = PeerAuthPolicy::root_only();
    let non_root = PeerCredentials {
        uid: 1000,
        gid: 1000,
        supplementary_gids: vec![0, 998],
        pid: Some(100),
    };
    assert!(matches!(
        policy.authorize(&non_root).unwrap_err(),
        HelperError::PermissionDenied { .. }
    ));
}
