/// Minimal VESA EDID 1.3/1.4 summary extracted from a display's base 128-byte block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdidSummary {
    pub manufacturer_id: [u8; 3],
    pub product_code: u16,
    pub preferred_resolution: Option<(u16, u16)>,
    pub raw_len: usize,
}

impl EdidSummary {
    #[must_use]
    pub fn manufacturer_str(&self) -> &str {
        core::str::from_utf8(&self.manufacturer_id).unwrap_or("???")
    }
}

/// Parses the base 128-byte EDID block if header and checksum are valid.
#[must_use]
pub fn parse_edid(bytes: &[u8]) -> Option<EdidSummary> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if bytes.len() < 128 || bytes[0..8] != HEADER {
        return None;
    }
    let sum = bytes[..128].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    if sum != 0 {
        return None;
    }

    let packed_mfg = u16::from_be_bytes([bytes[8], bytes[9]]);
    let decode_letter = |bits: u16| -> u8 {
        let code = (bits & 0x1F) as u8;
        if (1..=26).contains(&code) {
            b'@' + code
        } else {
            b'?'
        }
    };
    let manufacturer_id = [
        decode_letter(packed_mfg >> 10),
        decode_letter(packed_mfg >> 5),
        decode_letter(packed_mfg),
    ];
    let product_code = u16::from_le_bytes([bytes[10], bytes[11]]);

    let pixel_clock = u16::from_le_bytes([bytes[54], bytes[55]]);
    let preferred_resolution = if pixel_clock != 0 {
        let h_active = u16::from(bytes[56]) | (u16::from(bytes[58] >> 4) << 8);
        let v_active = u16::from(bytes[59]) | (u16::from(bytes[61] >> 4) << 8);
        if h_active > 0 && v_active > 0 {
            Some((h_active, v_active))
        } else {
            None
        }
    } else {
        None
    };

    Some(EdidSummary {
        manufacturer_id,
        product_code,
        preferred_resolution,
        raw_len: bytes.len(),
    })
}
