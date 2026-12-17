//! `jsonb`: o texto canônico que o Postgres guarda e exibe.
//!
//! O valor fica guardado como `Text` já canônico. A forma canônica: chaves de objeto ordenadas
//! por tamanho e depois por bytes, sem chave repetida (vence a última), separadores `, ` e
//! `: `, e números com a escala do texto de entrada (`1.50` fica `1.50`, `1e2` vira `100`).

use std::collections::HashMap;
use std::iter::Peekable;
use std::str::Chars;

use crate::error::{Error, Result, sqlstate};

/// Profundidade máxima de objetos e arrays aninhados.
const MAX_DEPTH: usize = 512;

/// Expoente máximo aceito em notação científica. Acima disso o número estoura o `numeric`.
const EXPONENT_MAXIMUM: i64 = 1000;

enum Json {
    Null,
    Bool(bool),
    /// Número já normalizado, com a escala do texto de entrada.
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// Texto de entrada para `jsonb`, no formato canônico. Erro `22P02` se não for JSON válido.
pub fn canonical(text: &str) -> Result<String> {
    let mut p = Parser {
        chars: text.chars().peekable(),
        origin: text,
        depth: 0,
    };
    p.spaces();
    let value = p.value()?;
    p.spaces();
    if p.chars.next().is_some() {
        return Err(p.error());
    }
    let mut out = String::with_capacity(text.len());
    write(&value, &mut out);
    Ok(out)
}

struct Parser<'a> {
    chars: Peekable<Chars<'a>>,
    origin: &'a str,
    depth: usize,
}

impl Parser<'_> {
    fn error(&self) -> Error {
        Error::new(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            format!("invalid input syntax for type json: \"{}\"", self.origin),
        )
    }

    fn error_unicode(&self) -> Error {
        Error::new("22P05", "unsupported Unicode escape sequence")
    }

    fn spaces(&mut self) {
        while matches!(self.chars.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.chars.next();
        }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Error::new("54000", "jsonb nesting depth exceeds maximum"));
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Json> {
        match self.chars.peek().copied() {
            Some('{') => self.object_value(),
            Some('[') => self.array(),
            Some('"') => Ok(Json::Str(self.string()?)),
            Some('t') => self.literal("true", Json::Bool(true)),
            Some('f') => self.literal("false", Json::Bool(false)),
            Some('n') => self.literal("null", Json::Null),
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(),
            _ => Err(self.error()),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json> {
        for expected_value in word.chars() {
            if self.chars.next() != Some(expected_value) {
                return Err(self.error());
            }
        }
        Ok(value)
    }

    fn object_value(&mut self) -> Result<Json> {
        self.enter()?;
        self.chars.next();
        let mut pairs: Vec<(String, Json)> = Vec::new();
        self.spaces();
        if self.chars.peek() == Some(&'}') {
            self.chars.next();
        } else {
            loop {
                self.spaces();
                if self.chars.peek() != Some(&'"') {
                    return Err(self.error());
                }
                let key = self.string()?;
                self.spaces();
                if self.chars.next() != Some(':') {
                    return Err(self.error());
                }
                self.spaces();
                let value = self.value()?;
                pairs.push((key, value));
                self.spaces();
                match self.chars.next() {
                    Some(',') => {}
                    Some('}') => break,
                    _ => return Err(self.error()),
                }
            }
        }
        self.depth -= 1;
        // Chave repetida: vale a última. A ordem é a do Postgres: tamanho, depois bytes.
        let mut map_by: HashMap<String, Json> = HashMap::with_capacity(pairs.len());
        for (key, value) in pairs {
            map_by.insert(key, value);
        }
        let mut sorted: Vec<(String, Json)> = map_by.into_iter().collect();
        sorted.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
        Ok(Json::Obj(sorted))
    }

    fn array(&mut self) -> Result<Json> {
        self.enter()?;
        self.chars.next();
        let mut entries = Vec::new();
        self.spaces();
        if self.chars.peek() == Some(&']') {
            self.chars.next();
        } else {
            loop {
                self.spaces();
                entries.push(self.value()?);
                self.spaces();
                match self.chars.next() {
                    Some(',') => {}
                    Some(']') => break,
                    _ => return Err(self.error()),
                }
            }
        }
        self.depth -= 1;
        Ok(Json::Arr(entries))
    }

    fn string(&mut self) -> Result<String> {
        self.chars.next();
        let mut s = String::new();
        loop {
            let c = self.chars.next().ok_or_else(|| self.error())?;
            match c {
                '"' => return Ok(s),
                '\\' => match self.chars.next().ok_or_else(|| self.error())? {
                    '"' => s.push('"'),
                    '\\' => s.push('\\'),
                    '/' => s.push('/'),
                    'b' => s.push('\u{8}'),
                    'f' => s.push('\u{c}'),
                    'n' => s.push('\n'),
                    'r' => s.push('\r'),
                    't' => s.push('\t'),
                    'u' => s.push(self.escape_unicode()?),
                    _ => return Err(self.error()),
                },
                c if (c as u32) < 0x20 => return Err(self.error()),
                c => s.push(c),
            }
        }
    }

    /// `\uXXXX`, já depois do `u`. Um par de surrogates vira um caractere só. `\u0000` e
    /// surrogate solto são recusados, como no `jsonb`.
    fn escape_unicode(&mut self) -> Result<char> {
        let alto = self.hex4()?;
        let sqlstate_code = if (0xD800..0xDC00).contains(&alto) {
            if self.chars.next() != Some('\\') || self.chars.next() != Some('u') {
                return Err(self.error_unicode());
            }
            let lower_bound = self.hex4()?;
            if !(0xDC00..0xE000).contains(&lower_bound) {
                return Err(self.error_unicode());
            }
            0x10000 + ((alto - 0xD800) << 10) + (lower_bound - 0xDC00)
        } else if (0xDC00..0xE000).contains(&alto) || alto == 0 {
            return Err(self.error_unicode());
        } else {
            alto
        };
        char::from_u32(sqlstate_code).ok_or_else(|| self.error_unicode())
    }

    fn hex4(&mut self) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = self
                .chars
                .next()
                .and_then(|c| c.to_digit(16))
                .ok_or_else(|| self.error())?;
            v = v * 16 + d;
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Json> {
        let is_negative = self.chars.peek() == Some(&'-');
        if is_negative {
            self.chars.next();
        }
        let mut int = String::new();
        match self.chars.next() {
            Some('0') => int.push('0'),
            Some(d @ '1'..='9') => {
                int.push(d);
                self.digits(&mut int);
            }
            _ => return Err(self.error()),
        }
        let mut fraction = String::new();
        if self.chars.peek() == Some(&'.') {
            self.chars.next();
            if !self.digits(&mut fraction) {
                return Err(self.error());
            }
        }
        let mut exponent: i64 = 0;
        if matches!(self.chars.peek(), Some('e' | 'E')) {
            self.chars.next();
            let mut sign = 1i64;
            match self.chars.peek() {
                Some('+') => {
                    self.chars.next();
                }
                Some('-') => {
                    self.chars.next();
                    sign = -1;
                }
                _ => {}
            }
            let mut digits = String::new();
            if !self.digits(&mut digits) {
                return Err(self.error());
            }
            let value: i64 = digits.parse().unwrap_or(i64::MAX);
            if value > EXPONENT_MAXIMUM {
                return Err(Error::new(
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    "value overflows numeric format",
                ));
            }
            exponent = sign * value;
        }
        Ok(Json::Num(normalize_number(
            is_negative,
            &int,
            &fraction,
            exponent,
        )))
    }

    /// Lê dígitos decimais para `out`. Devolve `false` se não leu nenhum.
    fn digits(&mut self, out: &mut String) -> bool {
        let mut read_ok = false;
        while let Some(d) = self.chars.peek().copied().filter(char::is_ascii_digit) {
            out.push(d);
            self.chars.next();
            read_ok = true;
        }
        read_ok
    }
}

/// Número `inteiro.fracao e expoente` como o `numeric` do Postgres o escreve. A escala é a
/// quantidade de casas depois do ponto no texto de entrada, ajustada pelo expoente.
fn normalize_number(is_negative: bool, int_part: &str, fraction: &str, exponent: i64) -> String {
    let mut digits = format!("{int_part}{fraction}");
    let scale = fraction.len() as i64 - exponent;
    let scale = if scale < 0 {
        digits.push_str(&"0".repeat((-scale) as usize));
        0
    } else {
        scale as usize
    };
    if digits.len() <= scale {
        digits = format!("{}{digits}", "0".repeat(scale + 1 - digits.len()));
    }
    let cut = digits.len() - scale;
    let parte_int = digits[..cut].trim_start_matches('0');
    let parte_int = if parte_int.is_empty() { "0" } else { parte_int };
    let zero = digits.bytes().all(|b| b == b'0');
    let sign = if is_negative && !zero { "-" } else { "" };
    if scale == 0 {
        format!("{sign}{parte_int}")
    } else {
        format!("{sign}{parte_int}.{}", &digits[cut..])
    }
}

fn write(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(n) => out.push_str(n),
        Json::Str(s) => write_text(s, out),
        Json::Arr(entries) => {
            out.push('[');
            for (i, item) in entries.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write(item, out);
            }
            out.push(']');
        }
        Json::Obj(pairs) => {
            out.push('{');
            for (i, (key, v)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_text(key, out);
                out.push_str(": ");
                write(v, out);
            }
            out.push('}');
        }
    }
}

/// Escape como o Postgres: `"` e `\` escapados, controles com `\b \f \n \r \t` ou `\u00xx`.
/// Acentos e outros caracteres saem como estão.
fn write_text(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod testes {
    use super::canonical;

    #[test]
    fn keys_by_size_last_duplicate_wins() {
        assert_eq!(
            canonical(r#"{"bb":1,"a":2,"c":3,"a":4}"#).unwrap(),
            r#"{"a": 4, "c": 3, "bb": 1}"#
        );
    }

    #[test]
    fn numbers_keep_scale_and_exponent() {
        assert_eq!(canonical("1.50").unwrap(), "1.50");
        assert_eq!(canonical("1e2").unwrap(), "100");
        assert_eq!(canonical("1.5e3").unwrap(), "1500");
        assert_eq!(canonical("-0.0").unwrap(), "0.0");
        assert_eq!(canonical("1E-2").unwrap(), "0.01");
        assert_eq!(canonical("1.50e1").unwrap(), "15.0");
    }

    #[test]
    fn escapes_and_unicode() {
        assert_eq!(
            canonical(r#""a\"b\\\n\u0001é""#).unwrap(),
            "\"a\\\"b\\\\\\n\\u0001é\""
        );
        assert_eq!(canonical(r#""😀""#).unwrap(), "\"😀\"");
        assert!(canonical(r#""\u0000""#).is_err());
    }

    #[test]
    fn spaces_and_format() {
        assert_eq!(
            canonical(" { \"a\" :[1 ,true,null] } ").unwrap(),
            r#"{"a": [1, true, null]}"#
        );
        assert_eq!(canonical("{}").unwrap(), "{}");
        assert_eq!(canonical("[]").unwrap(), "[]");
    }

    #[test]
    fn invalid_raises_22p02() {
        for bad in ["{", "{\"a\" 1}", "[1,]", "tru", "01", "1.", "\"abc", "1 2"] {
            let e = canonical(bad).unwrap_err();
            assert_eq!(e.code(), "22P02", "entrada {bad}");
        }
    }
}
