use boot_config::{
    HOST_ESP_DIR, HOST_ESP_EFI_PATH, NVRAM_BOOT_LABEL, PRODUCT_NAME, STEAMOS_HELPER_DIR, VERSION,
    component_banner, version_banner,
};

#[test]
fn canonical_identity_matches_adr_0008_contract() {
    assert_eq!(PRODUCT_NAME, "DeckBoot");
    assert_eq!(NVRAM_BOOT_LABEL, "DeckBoot");
    assert_eq!(HOST_ESP_DIR, "/esp/EFI/deckboot");
    assert_eq!(HOST_ESP_EFI_PATH, "/esp/EFI/deckboot/deckboot.efi");
    assert_eq!(STEAMOS_HELPER_DIR, "/opt/deckboot/");
    assert_eq!(VERSION, "0.1.0");
}

#[test]
fn formats_version_banner_with_product_and_version() {
    assert_eq!(version_banner("0.1.0"), "DeckBoot v0.1.0");
    assert_eq!(version_banner("1.2.3-rc.1"), "DeckBoot v1.2.3-rc.1");
}

#[test]
fn formats_component_banner_for_boot_manager_and_probe() {
    assert_eq!(
        component_banner("boot-manager", "0.1.0"),
        "DeckBoot v0.1.0 [boot-manager]"
    );
    assert_eq!(
        component_banner("uefi-probe", "0.1.0"),
        "DeckBoot v0.1.0 [uefi-probe]"
    );
}
