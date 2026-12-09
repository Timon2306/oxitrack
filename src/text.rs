//! Text normalization for stylized Unicode Telegram display names (e.g.
//! Mathematical Bold / Script / Fraktur / Sans-Serif / Letterlike glyphs
//! that software rasterizers lack fallback fonts for) and clean initials.

fn map_math_alpha(cp: u32) -> Option<char> {
    // 13 contiguous A-Z / a-z blocks starting at U+1D400 (52 codepoints each).
    const RANGES: [(u32, bool); 13] = [
        (0x1D400, true), // Bold
        (0x1D434, true), // Italic
        (0x1D468, true), // Bold Italic
        (0x1D49C, true), // Script
        (0x1D4D0, true), // Bold Script
        (0x1D504, true), // Fraktur
        (0x1D538, true), // Double-Struck
        (0x1D56C, true), // Bold Fraktur
        (0x1D5A0, true), // Sans-Serif
        (0x1D5D4, true), // Sans-Serif Bold
        (0x1D608, true), // Sans-Serif Italic
        (0x1D63C, true), // Sans-Serif Bold Italic
        (0x1D670, true), // Monospace
    ];
    for (start, _) in RANGES {
        if (start..start + 26).contains(&cp) {
            return char::from_u32(b'A' as u32 + (cp - start));
        }
        if (start + 26..start + 52).contains(&cp) {
            return char::from_u32(b'a' as u32 + (cp - start - 26));
        }
    }
    // 5 mathematical digit blocks (Bold, Double-Struck, Sans, Sans Bold, Monospace)
    for start in [0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6] {
        if (start..start + 10).contains(&cp) {
            return char::from_u32(b'0' as u32 + (cp - start));
        }
    }
    None
}

fn map_special_char(c: char) -> char {
    let cp = c as u32;
    if let Some(mapped) = map_math_alpha(cp) {
        return mapped;
    }
    // Fullwidth ASCII variants
    if (0xFF01..=0xFF5E).contains(&cp)
        && let Some(ascii) = char::from_u32(cp - 0xFEE0)
    {
        return ascii;
    }
    match c {
        // Unicode Letterlike Symbols filling gaps in the Mathematical blocks
        'ℬ' => 'B',
        'ℂ' => 'C',
        'ℰ' => 'E',
        'ℯ' => 'e',
        'ℱ' => 'F',
        'ℊ' => 'g',
        'ℋ' | 'ℌ' | 'ℍ' => 'H',
        'ℐ' | 'ℑ' => 'I',
        'ℒ' => 'L',
        'ℓ' => 'l',
        'ℳ' => 'M',
        'ℕ' => 'N',
        'ℴ' => 'o',
        'ℙ' => 'P',
        'ℚ' => 'Q',
        'ℛ' | 'ℜ' | 'ℝ' => 'R',
        'ℤ' => 'Z',
        // Common Latin small caps used in aesthetic names
        'ᴀ' => 'A',
        'ʙ' => 'B',
        'ᴄ' => 'C',
        'ᴅ' => 'D',
        'ᴇ' => 'E',
        'ғ' => 'F',
        'ɢ' => 'G',
        'ʜ' => 'H',
        'ɪ' => 'I',
        'ᴊ' => 'J',
        'ᴋ' => 'K',
        'ʟ' => 'L',
        'ᴍ' => 'M',
        'ɴ' => 'N',
        'ᴏ' => 'O',
        'ᴘ' => 'P',
        'ʀ' => 'R',
        'ѕ' => 'S',
        'ᴛ' => 'T',
        'ᴜ' => 'U',
        'ᴠ' => 'V',
        'ᴡ' => 'W',
        'ʏ' => 'Y',
        'ᴢ' => 'Z',
        other => other,
    }
}

/// Converts stylized Unicode letters (e.g. `𝐋𝐨𝐯𝐞𝐥𝐲`, `ℒℴ𝓋ℯℓ𝓎`) into readable
/// characters so software font rasterizers never render blank holes in names.
pub fn normalize_display_name(raw: &str) -> String {
    raw.chars().map(map_special_char).collect()
}

/// Extracts up to 2 readable initials, skipping decorative symbols/emojis.
pub fn initials(name: &str) -> String {
    let norm = normalize_display_name(name);
    let mut out = String::new();
    for word in norm.split_whitespace() {
        if let Some(ch) = word.chars().find(|c| c.is_alphabetic() || c.is_ascii_digit()) {
            out.extend(ch.to_uppercase());
            if out.chars().count() >= 2 {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_math_and_letterlike_names() {
        assert_eq!(normalize_display_name("˚₊‧ 𝐋𝐨𝐯𝐞𝐥𝐲 .. ♡"), "˚₊‧ Lovely .. ♡");
        assert_eq!(normalize_display_name("ℒℴ𝓋ℯℓ𝓎"), "Lovely");
        assert_eq!(normalize_display_name("Ａｌｉｃｅ 𝟏𝟐𝟑"), "Alice 123");
    }

    #[test]
    fn initials_skip_decorative_glyphs() {
        assert_eq!(initials("˚₊‧ 𝐋𝐨𝐯𝐞𝐥𝐲 .. ♡"), "L");
        assert_eq!(initials("Иван Петров"), "ИП");
        assert_eq!(initials("♡ ˚"), "");
    }
}
