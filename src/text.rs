//! Text normalization for stylized Unicode Telegram display names (e.g.
//! Mathematical Bold / Script / Fraktur / Sans-Serif / Letterlike / aesthetic
//! Tai Viet / Tai Le / Limbu / IPA lookalikes that software rasterizers lack
//! fallback fonts for) and clean initials.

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

fn is_aesthetic_marker(c: char) -> bool {
    let cp = c as u32;
    (0x1D400..=0x1D7FF).contains(&cp)
        || (0x1900..=0x197F).contains(&cp) // Limbu / Tai Le
        || (0xAA80..=0xAADF).contains(&cp) // Tai Viet
        || matches!(c, 'ⱺ' | 'ꪖ' | 'ꪗ' | 'ꫀ' | 'ꫝ' | 'ꫛ' | '⚊' | '♡' | '˚' | '₊' | '‧')
}

fn is_stray_mark(c: char) -> bool {
    let cp = c as u32;
    matches!(c, '\u{02BE}' | '\u{02BF}' | '\u{0338}' | '\u{0362}' | '\u{200D}' | '\u{FE0E}' | '\u{FE0F}')
        || (0x0591..=0x05C7).contains(&cp) // Hebrew combining marks
        || (0x06D6..=0x06ED).contains(&cp) // Arabic annotation marks
        || (0x08D3..=0x08FF).contains(&cp) // Arabic extended tone marks
}

fn map_special_char(c: char, aesthetic_context: bool) -> char {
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
    let mapped = match c {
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
        // Common Latin small caps & aesthetic Latin extensions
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
        'ᴏ' | 'ⱺ' => 'O',
        'ᴘ' => 'P',
        'ʀ' => 'R',
        'ѕ' => 'S',
        'ᴛ' => 'T',
        'ᴜ' => 'U',
        'ᴠ' => 'V',
        'ᴡ' => 'W',
        'ʏ' => 'Y',
        'ᴢ' => 'Z',
        // Aesthetic Tai Viet / Tai Le / Limbu characters used by fancy font generators
        'ꪖ' | '᥀' => 'a',
        'ꪚ' | '᥁' => 'b',
        'ᥴ' | '᥃' => 'c',
        'ᦔ' | '᥄' => 'd',
        'ꫀ' | 'ꪵ' | 'ᥥ' => 'e',
        'ꪉ' | '᥌' => 'g',
        'ꪭ' | 'ꪬ' | 'ꫝ' | '᥍' => 'h',
        'ꪱ' | 'ꪸ' | 'ꪼ' | 'ꪳ' | '᥇' => 'i',
        'ᠻ' | 'ᥐ' => 'k',
        'ᥣ' => 'l',
        'ꪑ' | 'ꪣ' => 'm',
        'ꪀ' | 'ꪘ' => 'n',
        'ꪻ' | 'ꪽ' | 'ꪷ' => 'o',
        'ꪡ' | 'ᥓ' => 'p',
        'ꪧ' | 'ꪥ' | 'ꪦ' | '᥅' => 'r',
        '᧕' | 'ᥔ' => 's',
        'ꪕ' | 'ᥖ' => 't',
        'ꪹ' | 'ꪴ' => 'u',
        '᥎' | 'ꪜ' => 'v',
        'ꪝ' | 'ꪫ' => 'w',
        'ꪗ' | 'ꪤ' | 'ᥡ' => 'y',
        'ᥢ' => 'z',
        other => other,
    };
    if mapped != c {
        return mapped;
    }
    if aesthetic_context {
        match c {
            // Georgian lookalikes commonly mixed into English aesthetic nicks (e.g. ყ -> y)
            'ყ' => 'y',
            'ო' => 'o',
            'ა' => 'a',
            'ი' => 'i',
            'ე' => 'e',
            'ს' => 's',
            'ნ' => 'n',
            'რ' => 'r',
            'თ' => 't',
            'ლ' => 'l',
            'ვ' => 'v',
            other => other,
        }
    } else {
        c
    }
}

/// Converts stylized Unicode letters (e.g. `𝐋𝐨𝐯𝐞𝐥𝐲`, `ℒℴ𝓋ℯℓ𝓎`, `𝕷ⱺ᥎ꫀ̸ᥣყ`) into
/// readable characters and trims invisible combining noise so software
/// font rasterizers never render blank holes in names.
pub fn normalize_display_name(raw: &str) -> String {
    let aesthetic = raw.chars().any(is_aesthetic_marker);
    let out: String = raw
        .chars()
        .filter(|c| !(aesthetic && is_stray_mark(*c)))
        .map(|c| {
            let m = map_special_char(c, aesthetic);
            if c == 'ⱺ' { 'o' } else { m }
        })
        .collect();
    out.split_whitespace().collect::<Vec<_>>().join(" ")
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
    fn normalizes_aesthetic_tai_and_georgian_lookalikes() {
        let raw = "\u{2be}\u{6eb}\u{5c4} \u{268a} \u{1d577}\u{2c7a}\u{194e}\u{aac0}\u{338}\u{1963}\u{10e7} .. \u{2661}\u{362} \u{8ea}";
        assert_eq!(normalize_display_name(raw), "⚊ Lovely .. ♡");
        assert_eq!(initials(raw), "L");
    }

    #[test]
    fn initials_skip_decorative_glyphs() {
        assert_eq!(initials("˚₊‧ 𝐋𝐨𝐯𝐞𝐥𝐲 .. ♡"), "L");
        assert_eq!(initials("Иван Петров"), "ИП");
        assert_eq!(initials("♡ ˚"), "");
    }
}
