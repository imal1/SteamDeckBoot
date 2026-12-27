use uefi_probe::edid::parse_edid;

fn build_edid_block(mfg_code: [u8; 2], product_code: u16, pref_w: u16, pref_h: u16) -> [u8; 128] {
    let mut block = [0u8; 128];
    block[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    block[8..10].copy_from_slice(&mfg_code);
    block[10..12].copy_from_slice(&product_code.to_le_bytes());
    // EDID 1.4
    block[18] = 1;
    block[19] = 4;
    // Detailed Timing Descriptor 1 (non-zero pixel clock)
    block[54] = 0x01;
    block[55] = 0x1D;
    block[56] = (pref_w & 0xFF) as u8;
    block[58] = ((pref_w >> 8) as u8 & 0x0F) << 4;
    block[59] = (pref_h & 0xFF) as u8;
    block[61] = ((pref_h >> 8) as u8 & 0x0F) << 4;
    let sum: u8 = block[..127].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    block[127] = 0u8.wrapping_sub(sum);
    block
}

#[test]
fn parses_valid_edid_manufacturer_product_and_preferred_resolution() {
    // "VLV": V=22, L=12, V=22 -> (22 << 10) | (12 << 5) | 22 = 0x5996
    let block = build_edid_block([0x59, 0x96], 0x3001, 800, 1280);
    let summary = parse_edid(&block).expect("valid 128-byte EDID");
    assert_eq!(summary.manufacturer_str(), "VLV");
    assert_eq!(summary.product_code, 0x3001);
    assert_eq!(summary.preferred_resolution, Some((800, 1280)));
    assert_eq!(summary.raw_len, 128);
}

#[test]
fn rejects_truncated_or_bad_checksum_edid() {
    let mut block = build_edid_block([0x59, 0x96], 0x3001, 1920, 1080);
    assert!(parse_edid(&block[..64]).is_none());

    block[127] ^= 0xFF;
    assert!(parse_edid(&block).is_none());
}
