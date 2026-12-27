#[test]
fn reports_companion_manager_banner() {
    assert_eq!(deckboot_ui::banner(), "DeckBoot v0.1.0 [companion-manager]");
}

#[test]
fn constructs_shared_render_preview_surface() {
    let surface = deckboot_ui::blank_preview(16, 8).expect("16x8 preview surface should allocate");
    assert_eq!(surface.width(), 16);
    assert_eq!(surface.height(), 8);
    assert_eq!(surface.pixels().len(), 16 * 8 * 4);
}
