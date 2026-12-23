//! The fonts there are on this computer, by name.

use windows::Win32::Foundation::LPARAM;
use windows::Win32::Graphics::Gdi::{EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, RASTER_FONTTYPE, SYMBOL_CHARSET, TEXTMETRICW};

/// In the order of the alphabet. A matter of some milliseconds.
pub fn families() -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        let screen = GetDC(None);
        let all = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
        EnumFontFamiliesExW(screen, &all, Some(take), LPARAM(&raw mut names as isize), 0);
        ReleaseDC(None, screen);
    }
    names.sort_by_key(|name: &String| name.to_lowercase());
    names.dedup();
    names
}

/// Called once for every script a font has.
unsafe extern "system" fn take(font: *const LOGFONTW, _: *const TEXTMETRICW, kind: u32, names: LPARAM) -> i32 {
    // SAFETY: Windows hands over a font it has, and `families` waits with its list until this is over
    let (font, names) = unsafe { (&*font, &mut *(names.0 as *mut Vec<String>)) };
    let end = font.lfFaceName.iter().position(|c| *c == 0).unwrap_or(font.lfFaceName.len());
    let name = String::from_utf16_lossy(&font.lfFaceName[..end]);
    // with an @ they lie on their side; the others can't be scaled, or have no letters
    if !name.is_empty() && !name.starts_with('@') && kind & RASTER_FONTTYPE == 0 && font.lfCharSet != SYMBOL_CHARSET {
        names.push(name);
    }
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn there_are_fonts_and_each_is_listed_once() {
        let names = super::families();
        assert!(names.iter().any(|name| name == "Arial"), "{names:?}");
        assert!(!names.iter().any(|name| name.starts_with('@') || name == "Wingdings"));
        assert!(names.windows(2).all(|two| two[0] != two[1]));
    }
}
