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
const PROFUNDIDADE_MAXIMA: usize = 512;

/// Expoente máximo aceito em notação científica. Acima disso o número estoura o `numeric`.
const EXPOENTE_MAXIMO: i64 = 1000;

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
pub fn canonico(texto: &str) -> Result<String> {
    let mut p = Parser {
        chars: texto.chars().peekable(),
        origem: texto,
        profundidade: 0,
    };
    p.espacos();
    let valor = p.valor()?;
    p.espacos();
    if p.chars.next().is_some() {
        return Err(p.erro());
    }
    let mut out = String::with_capacity(texto.len());
    escrever(&valor, &mut out);
    Ok(out)
}

struct Parser<'a> {
    chars: Peekable<Chars<'a>>,
    origem: &'a str,
    profundidade: usize,
}

impl Parser<'_> {
    fn erro(&self) -> Error {
        Error::new(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            format!("invalid input syntax for type json: \"{}\"", self.origem),
        )
    }

    fn erro_unicode(&self) -> Error {
        Error::new("22P05", "unsupported Unicode escape sequence")
    }

    fn espacos(&mut self) {
        while matches!(self.chars.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.chars.next();
        }
    }

    fn entrar(&mut self) -> Result<()> {
        self.profundidade += 1;
        if self.profundidade > PROFUNDIDADE_MAXIMA {
            return Err(Error::new("54000", "jsonb nesting depth exceeds maximum"));
        }
        Ok(())
    }

    fn valor(&mut self) -> Result<Json> {
        match self.chars.peek().copied() {
            Some('{') => self.objeto(),
            Some('[') => self.array(),
            Some('"') => Ok(Json::Str(self.string()?)),
            Some('t') => self.literal("true", Json::Bool(true)),
            Some('f') => self.literal("false", Json::Bool(false)),
            Some('n') => self.literal("null", Json::Null),
            Some(c) if c == '-' || c.is_ascii_digit() => self.numero(),
            _ => Err(self.erro()),
        }
    }

    fn literal(&mut self, palavra: &str, valor: Json) -> Result<Json> {
        for esperado in palavra.chars() {
            if self.chars.next() != Some(esperado) {
                return Err(self.erro());
            }
        }
        Ok(valor)
    }

    fn objeto(&mut self) -> Result<Json> {
        self.entrar()?;
        self.chars.next();
        let mut pares: Vec<(String, Json)> = Vec::new();
        self.espacos();
        if self.chars.peek() == Some(&'}') {
            self.chars.next();
        } else {
            loop {
                self.espacos();
                if self.chars.peek() != Some(&'"') {
                    return Err(self.erro());
                }
                let chave = self.string()?;
                self.espacos();
                if self.chars.next() != Some(':') {
                    return Err(self.erro());
                }
                self.espacos();
                let valor = self.valor()?;
                pares.push((chave, valor));
                self.espacos();
                match self.chars.next() {
                    Some(',') => {}
                    Some('}') => break,
                    _ => return Err(self.erro()),
                }
            }
        }
        self.profundidade -= 1;
        // Chave repetida: vale a última. A ordem é a do Postgres: tamanho, depois bytes.
        let mut mapa: HashMap<String, Json> = HashMap::with_capacity(pares.len());
        for (chave, valor) in pares {
            mapa.insert(chave, valor);
        }
        let mut ordenados: Vec<(String, Json)> = mapa.into_iter().collect();
        ordenados.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
        Ok(Json::Obj(ordenados))
    }

    fn array(&mut self) -> Result<Json> {
        self.entrar()?;
        self.chars.next();
        let mut itens = Vec::new();
        self.espacos();
        if self.chars.peek() == Some(&']') {
            self.chars.next();
        } else {
            loop {
                self.espacos();
                itens.push(self.valor()?);
                self.espacos();
                match self.chars.next() {
                    Some(',') => {}
                    Some(']') => break,
                    _ => return Err(self.erro()),
                }
            }
        }
        self.profundidade -= 1;
        Ok(Json::Arr(itens))
    }

    fn string(&mut self) -> Result<String> {
        self.chars.next();
        let mut s = String::new();
        loop {
            let c = self.chars.next().ok_or_else(|| self.erro())?;
            match c {
                '"' => return Ok(s),
                '\\' => match self.chars.next().ok_or_else(|| self.erro())? {
                    '"' => s.push('"'),
                    '\\' => s.push('\\'),
                    '/' => s.push('/'),
                    'b' => s.push('\u{8}'),
                    'f' => s.push('\u{c}'),
                    'n' => s.push('\n'),
                    'r' => s.push('\r'),
                    't' => s.push('\t'),
                    'u' => s.push(self.escape_unicode()?),
                    _ => return Err(self.erro()),
                },
                c if (c as u32) < 0x20 => return Err(self.erro()),
                c => s.push(c),
            }
        }
    }

    /// `\uXXXX`, já depois do `u`. Um par de surrogates vira um caractere só. `\u0000` e
    /// surrogate solto são recusados, como no `jsonb`.
    fn escape_unicode(&mut self) -> Result<char> {
        let alto = self.hex4()?;
        let codigo = if (0xD800..0xDC00).contains(&alto) {
            if self.chars.next() != Some('\\') || self.chars.next() != Some('u') {
                return Err(self.erro_unicode());
            }
            let baixo = self.hex4()?;
            if !(0xDC00..0xE000).contains(&baixo) {
                return Err(self.erro_unicode());
            }
            0x10000 + ((alto - 0xD800) << 10) + (baixo - 0xDC00)
        } else if (0xDC00..0xE000).contains(&alto) || alto == 0 {
            return Err(self.erro_unicode());
        } else {
            alto
        };
        char::from_u32(codigo).ok_or_else(|| self.erro_unicode())
    }

    fn hex4(&mut self) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = self
                .chars
                .next()
                .and_then(|c| c.to_digit(16))
                .ok_or_else(|| self.erro())?;
            v = v * 16 + d;
        }
        Ok(v)
    }

    fn numero(&mut self) -> Result<Json> {
        let negativo = self.chars.peek() == Some(&'-');
        if negativo {
            self.chars.next();
        }
        let mut inteiro = String::new();
        match self.chars.next() {
            Some('0') => inteiro.push('0'),
            Some(d @ '1'..='9') => {
                inteiro.push(d);
                self.digitos(&mut inteiro);
            }
            _ => return Err(self.erro()),
        }
        let mut fracao = String::new();
        if self.chars.peek() == Some(&'.') {
            self.chars.next();
            if !self.digitos(&mut fracao) {
                return Err(self.erro());
            }
        }
        let mut expoente: i64 = 0;
        if matches!(self.chars.peek(), Some('e' | 'E')) {
            self.chars.next();
            let mut sinal = 1i64;
            match self.chars.peek() {
                Some('+') => {
                    self.chars.next();
                }
                Some('-') => {
                    self.chars.next();
                    sinal = -1;
                }
                _ => {}
            }
            let mut digitos = String::new();
            if !self.digitos(&mut digitos) {
                return Err(self.erro());
            }
            let valor: i64 = digitos.parse().unwrap_or(i64::MAX);
            if valor > EXPOENTE_MAXIMO {
                return Err(Error::new(
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    "value overflows numeric format",
                ));
            }
            expoente = sinal * valor;
        }
        Ok(Json::Num(normalizar_numero(
            negativo, &inteiro, &fracao, expoente,
        )))
    }

    /// Lê dígitos decimais para `out`. Devolve `false` se não leu nenhum.
    fn digitos(&mut self, out: &mut String) -> bool {
        let mut leu = false;
        while let Some(d) = self.chars.peek().copied().filter(char::is_ascii_digit) {
            out.push(d);
            self.chars.next();
            leu = true;
        }
        leu
    }
}

/// Número `inteiro.fracao e expoente` como o `numeric` do Postgres o escreve. A escala é a
/// quantidade de casas depois do ponto no texto de entrada, ajustada pelo expoente.
fn normalizar_numero(negativo: bool, inteiro: &str, fracao: &str, expoente: i64) -> String {
    let mut digitos = format!("{inteiro}{fracao}");
    let escala = fracao.len() as i64 - expoente;
    let escala = if escala < 0 {
        digitos.push_str(&"0".repeat((-escala) as usize));
        0
    } else {
        escala as usize
    };
    if digitos.len() <= escala {
        digitos = format!("{}{digitos}", "0".repeat(escala + 1 - digitos.len()));
    }
    let corte = digitos.len() - escala;
    let parte_int = digitos[..corte].trim_start_matches('0');
    let parte_int = if parte_int.is_empty() { "0" } else { parte_int };
    let zero = digitos.bytes().all(|b| b == b'0');
    let sinal = if negativo && !zero { "-" } else { "" };
    if escala == 0 {
        format!("{sinal}{parte_int}")
    } else {
        format!("{sinal}{parte_int}.{}", &digitos[corte..])
    }
}

fn escrever(valor: &Json, out: &mut String) {
    match valor {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(n) => out.push_str(n),
        Json::Str(s) => escrever_texto(s, out),
        Json::Arr(itens) => {
            out.push('[');
            for (i, item) in itens.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                escrever(item, out);
            }
            out.push(']');
        }
        Json::Obj(pares) => {
            out.push('{');
            for (i, (chave, v)) in pares.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                escrever_texto(chave, out);
                out.push_str(": ");
                escrever(v, out);
            }
            out.push('}');
        }
    }
}

/// Escape como o Postgres: `"` e `\` escapados, controles com `\b \f \n \r \t` ou `\u00xx`.
/// Acentos e outros caracteres saem como estão.
fn escrever_texto(s: &str, out: &mut String) {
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
    use super::canonico;

    #[test]
    fn chaves_por_tamanho_e_ultima_repetida_vence() {
        assert_eq!(
            canonico(r#"{"bb":1,"a":2,"c":3,"a":4}"#).unwrap(),
            r#"{"a": 4, "c": 3, "bb": 1}"#
        );
    }

    #[test]
    fn numeros_mantem_escala_e_expoente() {
        assert_eq!(canonico("1.50").unwrap(), "1.50");
        assert_eq!(canonico("1e2").unwrap(), "100");
        assert_eq!(canonico("1.5e3").unwrap(), "1500");
        assert_eq!(canonico("-0.0").unwrap(), "0.0");
        assert_eq!(canonico("1E-2").unwrap(), "0.01");
        assert_eq!(canonico("1.50e1").unwrap(), "15.0");
    }

    #[test]
    fn escapes_e_unicode() {
        assert_eq!(
            canonico(r#""a\"b\\\n\u0001é""#).unwrap(),
            "\"a\\\"b\\\\\\n\\u0001é\""
        );
        assert_eq!(canonico(r#""😀""#).unwrap(), "\"😀\"");
        assert!(canonico(r#""\u0000""#).is_err());
    }

    #[test]
    fn espacos_e_formato() {
        assert_eq!(
            canonico(" { \"a\" :[1 ,true,null] } ").unwrap(),
            r#"{"a": [1, true, null]}"#
        );
        assert_eq!(canonico("{}").unwrap(), "{}");
        assert_eq!(canonico("[]").unwrap(), "[]");
    }

    #[test]
    fn invalido_da_22p02() {
        for ruim in ["{", "{\"a\" 1}", "[1,]", "tru", "01", "1.", "\"abc", "1 2"] {
            let e = canonico(ruim).unwrap_err();
            assert_eq!(e.code(), "22P02", "entrada {ruim}");
        }
    }
}
