//! Reads out of a font how its capitals stand in the line, for the systems whose fonts aren't known beforehand.

/// egui centres a line by its ascent and descent, which leaves capitals too high or too low by this much, in heights of the font.
pub fn rise(font: &[u8], index: u32) -> Option<f32> {
    let u16_at = |at: usize| Some(u16::from_be_bytes(font.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_be_bytes(font.get(at..at + 4)?.try_into().ok()?) as usize);
    let i16_at = |at: usize| u16_at(at).map(|n| f32::from(n as i16));
    let start = if font.starts_with(b"ttcf") { u32_at(12 + 4 * index as usize)? } else { 0 };
    let table = |name: &[u8; 4]| {
        let mut entries = (0..usize::from(u16_at(start + 4)?)).map(|i| start + 12 + 16 * i);
        entries.find(|at| font.get(*at..at + 4) == Some(name)).and_then(|at| u32_at(at + 8))
    };
    let (head, hhea, os2) = (table(b"head")?, table(b"hhea")?, table(b"OS/2")?);
    let em = f32::from(u16_at(head + 18)?);
    let capitals = if u16_at(os2)? >= 2 { i16_at(os2 + 88)? } else { 0.7 * em };
    const USE_TYPO: u16 = 1 << 7;
    let at = if u16_at(os2 + 62)? & USE_TYPO != 0 { os2 + 68 } else { hhea + 4 };
    let (ascent, descent) = (i16_at(at)?, i16_at(at + 2)?);
    (em > 0.0).then(|| (capitals - ascent - descent) / 2.0 / em)
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_is_no_font_has_no_capitals() {
        assert_eq!(super::rise(b"no font", 0), None);
    }
}
