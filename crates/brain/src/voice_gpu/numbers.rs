use std::borrow::Cow;

use intl::spellout::{spell_cardinal, spell_ordinal, spell_rule_set};

struct Locale {
    code: &'static str,
    digits: [&'static str; 10],
    decimal: char,
    grouping: char,
    minus: &'static str,
    plus: &'static str,
    point: &'static str,
    percent: &'static str,
}

const EN: Locale = Locale {
    code: "en",
    digits: [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ],
    decimal: '.',
    grouping: ',',
    minus: "minus",
    plus: "plus",
    point: "point",
    percent: "percent",
};
const ES: Locale = Locale {
    code: "es",
    digits: [
        "cero", "uno", "dos", "tres", "cuatro", "cinco", "seis", "siete", "ocho", "nueve",
    ],
    decimal: ',',
    grouping: '.',
    minus: "menos",
    plus: "más",
    point: "coma",
    percent: "por ciento",
};
const FR: Locale = Locale {
    code: "fr",
    digits: [
        "zéro", "un", "deux", "trois", "quatre", "cinq", "six", "sept", "huit", "neuf",
    ],
    decimal: ',',
    grouping: '\u{202f}',
    minus: "moins",
    plus: "plus",
    point: "virgule",
    percent: "pour cent",
};
const PT: Locale = Locale {
    code: "pt",
    digits: [
        "zero", "um", "dois", "três", "quatro", "cinco", "seis", "sete", "oito", "nove",
    ],
    decimal: ',',
    grouping: '.',
    minus: "menos",
    plus: "mais",
    point: "vírgula",
    percent: "por cento",
};

const NUMBER_SPACES: [char; 3] = [' ', '\u{a0}', '\u{202f}'];

pub(super) fn spell<'a>(text: &'a str, language: &str) -> Cow<'a, str> {
    let locale = match language {
        "en" | "en-US" => &EN,
        "es" | "es-ES" => &ES,
        "fr" | "fr-FR" => &FR,
        "pt" | "pt-BR" => &PT,
        _ => return Cow::Borrowed(text),
    };
    let boundaries = text
        .char_indices()
        .filter_map(|(at, ch)| {
            if !ch.is_whitespace() {
                return None;
            }
            let end = at + ch.len_utf8();
            let after_digit = at > 0 && text.as_bytes()[at - 1].is_ascii_digit();
            let keep = after_digit
                && ((NUMBER_SPACES.contains(&ch) && text[end..].starts_with('%'))
                    || (locale.code == "fr"
                        && matches!(ch, '\u{a0}' | '\u{202f}')
                        && text.as_bytes().get(end).is_some_and(u8::is_ascii_digit)));
            (!keep).then_some(end)
        })
        .chain(std::iter::once(text.len()));
    let mut from = 0;
    let mut copied = 0;
    let mut output = String::new();
    for to in boundaries {
        let span = &text[from..to];
        let body = span.trim_start_matches(['(', '[', '{', '"', '\'', '“', '‘', '«', '¿', '¡']);
        let token = body.trim_end().trim_end_matches([
            ')', ']', '}', '"', '\'', '”', '’', '»', '.', ',', ':', ';', '!', '?',
        ]);
        if let Some(words) = locale.token(token) {
            let at = to - body.len();
            output.push_str(&text[copied..at]);
            output.push_str(&words);
            copied = at + token.len();
        }
        from = to;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    output.push_str(&text[copied..]);
    Cow::Owned(output)
}

impl Locale {
    fn token(&self, token: &str) -> Option<String> {
        if !token.bytes().any(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if let Some((hour, minute)) = token.split_once(':') {
            return self.clock(hour, minute);
        }
        let (integer, suffix) =
            token.split_at(token.bytes().take_while(u8::is_ascii_digit).count());
        if let Some(ordinal) = self.ordinal(integer, suffix) {
            return Some(ordinal);
        }
        let (sign, body) = match token.as_bytes()[0] {
            b'+' => (Some(self.plus), &token[1..]),
            b'-' => (Some(self.minus), &token[1..]),
            _ => token
                .strip_prefix('−')
                .map_or((None, token), |rest| (Some(self.minus), rest)),
        };
        let (value, percent) = body.strip_suffix('%').map_or((body, false), |value| {
            (value.trim_end_matches(NUMBER_SPACES), true)
        });
        let (whole, fraction) = value
            .split_once(self.decimal)
            .map_or((value, None), |(whole, fraction)| (whole, Some(fraction)));
        if (whole.is_empty() && fraction.is_none())
            || fraction.is_some_and(|part| part.is_empty() || !ascii_digits(part))
        {
            return None;
        }
        let whole = self.ungrouped(whole)?;
        let mut out = String::new();
        if let Some(sign) = sign {
            out.push_str(sign);
            out.push(' ');
        }
        self.integer(&mut out, if whole.is_empty() { "0" } else { &whole });
        if let Some(fraction) = fraction {
            out.push(' ');
            out.push_str(self.point);
            out.push(' ');
            self.digit_run(&mut out, fraction);
        }
        if percent {
            out.push(' ');
            out.push_str(self.percent);
        }
        Some(out)
    }

    fn ungrouped<'a>(&self, raw: &'a str) -> Option<Cow<'a, str>> {
        if ascii_digits(raw) {
            return Some(Cow::Borrowed(raw));
        }
        let separator = if self.code == "fr" && raw.contains('\u{a0}') {
            '\u{a0}'
        } else {
            self.grouping
        };
        let mut groups = raw.split(separator);
        let first = groups.next()?;
        if first.is_empty() || first.len() > 3 || !ascii_digits(first) {
            return None;
        }
        let mut whole = first.to_owned();
        for group in groups {
            if group.len() != 3 || !ascii_digits(group) {
                return None;
            }
            whole.push_str(group);
        }
        Some(Cow::Owned(whole))
    }

    fn digit_run(&self, out: &mut String, digits: &str) {
        for (i, digit) in digits.bytes().enumerate() {
            if i != 0 {
                out.push(' ');
            }
            out.push_str(self.digits[usize::from(digit - b'0')]);
        }
    }

    fn integer(&self, out: &mut String, digits: &str) {
        // shortcut: numbers use standalone forms; add noun agreement if voice quality needs it.
        if digits.len() > 1
            && !digits.starts_with('0')
            && let Ok(value) = digits.parse()
            && let Some(words) = spoken_words(spell_cardinal(self.code, value))
        {
            out.push_str(&words);
        } else {
            self.digit_run(out, digits);
        }
    }

    fn ordinal(&self, digits: &str, suffix: &str) -> Option<String> {
        if suffix.is_empty() || digits.starts_with('0') {
            return None;
        }
        let n: i64 = digits.parse().ok()?;
        let feminine = match (self.code, suffix) {
            ("en", _) if suffix == english_suffix(n) => false,
            ("fr", "er") if n == 1 => false,
            ("fr", "re") if n == 1 => true,
            ("fr", "e" | "ème" | "ᵉ") if n > 1 => false,
            ("es" | "pt", "º" | ".º") => false,
            ("es" | "pt", "ª" | ".ª") => true,
            _ => return None,
        };
        spoken_words(if feminine {
            spell_rule_set(self.code, "spellout-ordinal-feminine", n)
        } else {
            spell_ordinal(self.code, n)
        })
    }

    fn clock(&self, hour: &str, minute: &str) -> Option<String> {
        if !(1..=2).contains(&hour.len())
            || minute.len() != 2
            || !ascii_digits(hour)
            || !ascii_digits(minute)
        {
            return None;
        }
        let h: i64 = hour.parse().ok()?;
        let m: i64 = minute.parse().ok()?;
        if h > 23 || m > 59 {
            return None;
        }
        let hours = spell_rule_set(self.code, "spellout-cardinal-feminine", h)
            .or_else(|| spell_cardinal(self.code, h))?;
        let minutes = spell_cardinal(self.code, m)?;
        Some(match (self.code, h, m) {
            ("en", 0, 0) => "midnight".to_owned(),
            ("en", 1..=12, 0) => format!("{hours} o'clock"),
            ("en", _, 0) => format!("{hours} hundred"),
            ("en", _, 1..=9) => format!("{hours} oh {minutes}"),
            ("en", _, _) => format!("{hours} {minutes}"),
            ("es", _, 0) => format!("{hours} en punto"),
            ("es", _, _) => format!("{hours} y {minutes}"),
            ("fr" | "pt", _, _) => {
                let unit = if self.code == "fr" {
                    if h == 1 { "heure" } else { "heures" }
                } else if h == 1 {
                    "hora"
                } else {
                    "horas"
                };
                if m == 0 {
                    format!("{hours} {unit}")
                } else if self.code == "fr" {
                    format!("{hours} {unit} {minutes}")
                } else {
                    format!("{hours} {unit} e {minutes}")
                }
            }
            _ => return None,
        })
    }
}

fn ascii_digits(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
}

fn english_suffix(n: i64) -> &'static str {
    match (n % 100, n % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    }
}

fn spoken_words(words: Option<String>) -> Option<String> {
    let mut words = words?;
    if words.bytes().any(|byte| byte.is_ascii_digit()) {
        return None;
    }
    words.retain(|ch| ch != '\u{ad}');
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::spell;

    #[test]
    fn spells_prose_using_the_speech_language() {
        for (lang, raw, spoken) in [
            (
                "en-US",
                "(42), 1,234.05, −0.20, +.5, and 12%.",
                "(forty-two), one thousand two hundred thirty-four point zero five, minus zero point two zero, plus zero point five, and twelve percent.",
            ),
            (
                "es",
                "¡42! −1.234,05, 12 %, 1.º y 2.ª.",
                "¡cuarenta y dos! menos mil doscientos treinta y cuatro coma cero cinco, doce por ciento, primero y segunda.",
            ),
            (
                "fr",
                "«42» -1\u{202f}234,05 à 12\u{a0}%. 1re et 2e.",
                "«quarante-deux» moins mille deux cent trente-quatre virgule zéro cinq à douze pour cent. première et deuxième.",
            ),
            (
                "pt-BR",
                "42, -1.234,05, 12%, 1º e 2ª.",
                "quarenta e dois, menos mil duzentos e trinta e quatro vírgula zero cinco, doze por cento, primeiro e segunda.",
            ),
            (
                "en",
                "1st, 2nd, 3rd, 11th, 21st.",
                "first, second, third, eleventh, twenty-first.",
            ),
            ("es", "900.000 y 900", "novecientos mil y novecientos"),
            (
                "fr",
                "1\u{a0}000 et 42\u{202f}minutes",
                "mille et quarante-deux\u{202f}minutes",
            ),
        ] {
            assert_eq!(spell(raw, lang), spoken, "{lang}: {raw}");
        }
    }

    #[test]
    fn reads_clocks_and_years_without_losing_their_values() {
        for (lang, raw, spoken) in [
            (
                "en",
                "7:05 in 1998",
                "seven oh five in one thousand nine hundred ninety-eight",
            ),
            (
                "en",
                "00:00, 12:00, 23:59",
                "midnight, twelve o'clock, twenty-three fifty-nine",
            ),
            ("es", "1:05 en 2026", "una y cinco en dos mil veintiséis"),
            ("fr", "1:00 en 2026", "une heure en deux mille vingt-six"),
            (
                "pt",
                "2:05 em 2026",
                "duas horas e cinco em dois mil e vinte e seis",
            ),
        ] {
            assert_eq!(spell(raw, lang), spoken, "{lang}: {raw}");
        }
    }

    #[test]
    fn leaves_other_languages_and_non_prose_tokens_unchanged() {
        for (lang, raw) in [
            ("de-DE", "12,5 um 07:30 und 2026"),
            ("es-MX", "1,500 pesos y 2.500"),
            ("pt-PT", "1.500 em 2026"),
            ("ja", "12と2026"),
            ("", "42"),
            ("en", ""),
            ("en", " \t\n "),
            (
                "en",
                "R2D2 42ndX É42 42_1 v2.1 AB-12 12-AB 123/456 1.2.3 192.0.2.1 2026-12-03 `42` https://example.test/42",
            ),
            (
                "en",
                "12st 3,14 1e9 12:3 24:00 01:60 12:34:56 -:05 . - + % ١٢",
            ),
        ] {
            assert_eq!(spell(raw, lang), raw, "{lang}: {raw}");
        }
        assert_eq!(
            spell(" \"12\"\n\tR2D2 42", "en"),
            " \"twelve\"\n\tR2D2 forty-two"
        );
    }

    #[test]
    fn reads_leading_zeroes_and_long_digit_runs_without_rounding() {
        assert_eq!(
            spell("007 0.00100", "en"),
            "zero zero seven zero point zero zero one zero zero"
        );
        assert_eq!(
            spell("123456789012345678901", "es"),
            "uno dos tres cuatro cinco seis siete ocho nueve cero uno dos tres cuatro cinco seis siete ocho nueve cero uno"
        );
        assert_eq!(
            spell("9223372036854775807 9223372036854775808", "en"),
            "nine two two three three seven two zero three six eight five four seven seven five eight zero seven nine two two three three seven two zero three six eight five four seven seven five eight zero eight"
        );
    }
}
