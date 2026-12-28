//! PE32+ layout checks shared by discovery and the privileged helper.
//! The prefix must contain the complete headers. Raw section bounds are
//! checked against the directory entry so UKIs need no full kernel read.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutError {
    IncompleteHeaders,
    InvalidSections,
    InvalidEntry,
}

/// Validate a PE32+ application after checking DOS, COFF and subsystem magic.
pub fn check_layout(
    bytes: &[u8],
    file_size: u64,
    opt: usize,
    opt_size: usize,
) -> Result<&[u8], LayoutError> {
    use LayoutError::*;
    if opt < 24 || opt_size < 112 {
        return Err(InvalidSections);
    }
    let start = opt.checked_add(opt_size).ok_or(InvalidSections)?;
    let headers = bytes.get(..start).ok_or(IncompleteHeaders)?;
    let count = usize::from(u16::from_le_bytes([headers[opt - 18], headers[opt - 17]]));
    let end = start.checked_add(40 * count).ok_or(InvalidSections)?;
    let sections = bytes.get(start..end).ok_or(IncompleteHeaders)?;
    let field = |b: &[u8], i| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let entry = field(headers, opt + 16);
    let image_size = field(headers, opt + 56);
    let header_size = field(headers, opt + 60);
    if count == 0
        || headers[opt - 2] & 2 == 0
        || (header_size as usize) < end
        || u64::from(header_size) > file_size
        || image_size <= header_size
        || field(headers, opt + 108) as usize > (opt_size - 112) / 8
    {
        return Err(InvalidSections);
    }
    let mut executable = false;
    for sec in sections.as_chunks::<40>().0 {
        let virtual_size = field(sec, 8);
        let rva = field(sec, 12);
        let raw_size = field(sec, 16);
        let raw_offset = field(sec, 20);
        let mapped_size = if virtual_size == 0 {
            raw_size
        } else {
            virtual_size
        };
        if (raw_size != 0
            && (raw_offset < header_size
                || u64::from(raw_offset) + u64::from(raw_size) > file_size))
            || rva
                .checked_add(mapped_size)
                .is_none_or(|end| end > image_size)
        {
            return Err(InvalidSections);
        }
        if field(sec, 36) & 0x2000_0000 != 0
            && rva >= header_size
            && entry
                .checked_sub(rva)
                .is_some_and(|offset| offset < mapped_size.min(raw_size))
        {
            executable = true;
        }
    }
    if !executable {
        return Err(InvalidEntry);
    }
    Ok(sections)
}
