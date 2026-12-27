#[test]
fn reports_privileged_helper_banner() {
    assert_eq!(
        deckboot_helper::banner(),
        "DeckBoot v0.1.0 [privileged-helper]"
    );
}
