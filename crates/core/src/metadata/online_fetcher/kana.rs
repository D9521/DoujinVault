//! Lightweight pure-Rust Hiragana/Katakana -> Hepburn Romaji transliteration for
//! nhentai artist/group recall when local names are written in Kana without a DB alias.

use crate::metadata::filename_parser::to_halfwidth_ascii;

/// Convert a Kana (or Kana + ASCII) name into lowercase Hepburn Romaji.
/// Returns `None` if the input has no Kana characters or contains non-Kana CJK (e.g. Kanji).
pub fn kana_to_romaji(input: &str) -> Option<String> {
    let chars: Vec<char> = input.trim().chars().map(to_halfwidth_ascii).collect();
    if !chars.iter().copied().any(is_kana) {
        return None;
    }

    let mut out = String::with_capacity(chars.len() * 2);
    let mut idx = 0usize;
    let mut pending_sokuon = false;

    while idx < chars.len() {
        let raw_ch = chars[idx];
        let hira = katakana_to_hiragana(raw_ch);

        if hira == 'っ' {
            pending_sokuon = true;
            idx += 1;
            continue;
        }
        if raw_ch == 'ー' {
            append_prolonged_vowel(&mut out);
            pending_sokuon = false;
            idx += 1;
            continue;
        }

        if let Some(&next_raw) = chars.get(idx + 1) {
            let next_hira = katakana_to_hiragana(next_raw);
            if let Some(digraph) = lookup_digraph(hira, next_hira) {
                push_syllable(&mut out, digraph, &mut pending_sokuon);
                idx += 2;
                continue;
            }
        }

        if let Some(syllable) = lookup_single_kana(hira) {
            push_syllable(&mut out, syllable, &mut pending_sokuon);
            idx += 1;
            continue;
        }

        if raw_ch.is_ascii_alphanumeric() || matches!(raw_ch, ' ' | '-' | '_' | '.') {
            pending_sokuon = false;
            out.push(raw_ch.to_ascii_lowercase());
            idx += 1;
            continue;
        }

        // Contains Kanji or unsupported symbols: refuse partial broken transliteration.
        return None;
    }

    let collapsed = collapse_spaces(&out);
    if collapsed.len() >= 2 && collapsed.is_ascii() {
        Some(collapsed)
    } else {
        None
    }
}

/// Generate up to 2 nhentai-friendly Romaji spellings for a Kana artist name:
/// primary Hepburn (e.g. `きょくちょ` -> `kyokucho`, `むなしむじょう` -> `munashimujou`)
/// plus one common alternate spelling (`ou`/`uu` shortened or `tch` -> `cch`) when distinct.
pub fn kana_to_romaji_variants(input: &str) -> Vec<String> {
    let Some(primary) = kana_to_romaji(input) else {
        return Vec::new();
    };
    let mut variants = vec![primary.clone()];

    let shortened = shorten_long_vowels(&primary);
    if shortened != primary && shortened.len() >= 2 {
        variants.push(shortened);
        return variants;
    }

    if primary.contains("tch") {
        let alt = primary.replace("tch", "cch");
        if alt != primary {
            variants.push(alt);
        }
    }
    variants
}

fn push_syllable(out: &mut String, syllable: &str, pending_sokuon: &mut bool) {
    if *pending_sokuon {
        if syllable.starts_with("ch") {
            out.push('t');
        } else if let Some(first) = syllable.chars().next()
            && is_ascii_consonant(first)
        {
            out.push(first);
        }
        *pending_sokuon = false;
    }
    out.push_str(syllable);
}

fn append_prolonged_vowel(out: &mut String) {
    if let Some(last) = out.chars().last()
        && matches!(last, 'a' | 'i' | 'u' | 'e' | 'o')
    {
        out.push(last);
    }
}

fn shorten_long_vowels(s: &str) -> String {
    s.replace("ou", "o")
        .replace("uu", "u")
        .replace("aa", "a")
        .replace("ee", "e")
        .replace("oo", "o")
}

fn is_ascii_consonant(c: char) -> bool {
    c.is_ascii_alphabetic() && !matches!(c, 'a' | 'i' | 'u' | 'e' | 'o')
}

fn is_kana(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x3096 | 0x30A1..=0x30FA) || c == 'ー'
}

fn katakana_to_hiragana(c: char) -> char {
    let code = c as u32;
    if (0x30A1..=0x30F6).contains(&code) {
        char::from_u32(code - 0x60).unwrap_or(c)
    } else {
        c
    }
}

fn collapse_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn lookup_digraph(first: char, second: char) -> Option<&'static str> {
    match (first, second) {
        ('き', 'ゃ') => Some("kya"),
        ('き', 'ゅ') => Some("kyu"),
        ('き', 'ょ') => Some("kyo"),
        ('ぎ', 'ゃ') => Some("gya"),
        ('ぎ', 'ゅ') => Some("gyu"),
        ('ぎ', 'ょ') => Some("gyo"),
        ('し', 'ゃ') => Some("sha"),
        ('し', 'ゅ') => Some("shu"),
        ('し', 'ぇ') => Some("she"),
        ('し', 'ょ') => Some("sho"),
        ('じ', 'ゃ') => Some("ja"),
        ('じ', 'ゅ') => Some("ju"),
        ('じ', 'ぇ') => Some("je"),
        ('じ', 'ょ') => Some("jo"),
        ('ち', 'ゃ') => Some("cha"),
        ('ち', 'ゅ') => Some("chu"),
        ('ち', 'ぇ') => Some("che"),
        ('ち', 'ょ') => Some("cho"),
        ('に', 'ゃ') => Some("nya"),
        ('に', 'ゅ') => Some("nyu"),
        ('に', 'ょ') => Some("nyo"),
        ('ひ', 'ゃ') => Some("hya"),
        ('ひ', 'ゅ') => Some("hyu"),
        ('ひ', 'ょ') => Some("hyo"),
        ('び', 'ゃ') => Some("bya"),
        ('び', 'ゅ') => Some("byu"),
        ('び', 'ょ') => Some("byo"),
        ('ぴ', 'ゃ') => Some("pya"),
        ('ぴ', 'ゅ') => Some("pyu"),
        ('ぴ', 'ょ') => Some("pyo"),
        ('み', 'ゃ') => Some("mya"),
        ('み', 'ゅ') => Some("myu"),
        ('み', 'ょ') => Some("myo"),
        ('り', 'ゃ') => Some("rya"),
        ('り', 'ゅ') => Some("ryu"),
        ('り', 'ょ') => Some("ryo"),
        ('ふ', 'ぁ') => Some("fa"),
        ('ふ', 'ぃ') => Some("fi"),
        ('ふ', 'ぇ') => Some("fe"),
        ('ふ', 'ぉ') => Some("fo"),
        ('て', 'ぃ') => Some("ti"),
        ('て', 'ゅ') => Some("tyu"),
        ('で', 'ぃ') => Some("di"),
        ('で', 'ゅ') => Some("dyu"),
        ('と', 'ぅ') => Some("tu"),
        ('ど', 'ぅ') => Some("du"),
        ('う', 'ぃ') => Some("wi"),
        ('う', 'ぇ') => Some("we"),
        ('う', 'ぉ') => Some("wo"),
        ('ゔ', 'ぁ') => Some("va"),
        ('ゔ', 'ぃ') => Some("vi"),
        ('ゔ', 'ぇ') => Some("ve"),
        ('ゔ', 'ぉ') => Some("vo"),
        ('ゔ', 'ゅ') => Some("vyu"),
        ('つ', 'ぁ') => Some("tsa"),
        ('つ', 'ぃ') => Some("tsi"),
        ('つ', 'ぇ') => Some("tse"),
        ('つ', 'ぉ') => Some("tso"),
        ('す', 'ぃ') => Some("si"),
        ('ず', 'ぃ') => Some("zi"),
        ('く', 'ぁ') => Some("kwa"),
        ('ぐ', 'ぁ') => Some("gwa"),
        _ => None,
    }
}

fn lookup_single_kana(c: char) -> Option<&'static str> {
    match c {
        'あ' | 'ぁ' => Some("a"),
        'い' | 'ぃ' => Some("i"),
        'う' | 'ぅ' => Some("u"),
        'え' | 'ぇ' => Some("e"),
        'お' | 'ぉ' => Some("o"),
        'か' | 'ゕ' => Some("ka"),
        'き' => Some("ki"),
        'く' => Some("ku"),
        'け' | 'ゖ' => Some("ke"),
        'こ' => Some("ko"),
        'が' => Some("ga"),
        'ぎ' => Some("gi"),
        'ぐ' => Some("gu"),
        'げ' => Some("ge"),
        'ご' => Some("go"),
        'さ' => Some("sa"),
        'し' => Some("shi"),
        'す' => Some("su"),
        'せ' => Some("se"),
        'そ' => Some("so"),
        'ざ' => Some("za"),
        'じ' => Some("ji"),
        'ず' => Some("zu"),
        'ぜ' => Some("ze"),
        'ぞ' => Some("zo"),
        'た' => Some("ta"),
        'ち' => Some("chi"),
        'つ' => Some("tsu"),
        'て' => Some("te"),
        'と' => Some("to"),
        'だ' => Some("da"),
        'ぢ' => Some("ji"),
        'づ' => Some("zu"),
        'で' => Some("de"),
        'ど' => Some("do"),
        'な' => Some("na"),
        'に' => Some("ni"),
        'ぬ' => Some("nu"),
        'ね' => Some("ne"),
        'の' => Some("no"),
        'は' => Some("ha"),
        'ひ' => Some("hi"),
        'ふ' => Some("fu"),
        'へ' => Some("he"),
        'ほ' => Some("ho"),
        'ば' => Some("ba"),
        'び' => Some("bi"),
        'ぶ' => Some("bu"),
        'べ' => Some("be"),
        'ぼ' => Some("bo"),
        'ぱ' => Some("pa"),
        'ぴ' => Some("pi"),
        'ぷ' => Some("pu"),
        'ぺ' => Some("pe"),
        'ぽ' => Some("po"),
        'ま' => Some("ma"),
        'み' => Some("mi"),
        'む' => Some("mu"),
        'め' => Some("me"),
        'も' => Some("mo"),
        'や' | 'ゃ' => Some("ya"),
        'ゆ' | 'ゅ' => Some("yu"),
        'よ' | 'ょ' => Some("yo"),
        'ら' => Some("ra"),
        'り' => Some("ri"),
        'る' => Some("ru"),
        'れ' => Some("re"),
        'ろ' => Some("ro"),
        'わ' | 'ゎ' => Some("wa"),
        'ゐ' => Some("wi"),
        'ゑ' => Some("we"),
        'を' => Some("wo"),
        'ん' => Some("n"),
        'ゔ' => Some("vu"),
        _ => None,
    }
}
