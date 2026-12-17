//! Data e hora para `timestamp` e `timestamptz`. O valor é `i64` em microssegundos desde
//! 1970-01-01 00:00:00 UTC. O fuso da sessão (`TimeZone`, padrão UTC) só altera o cálculo de
//! `date_part` e `date_trunc` sobre `timestamptz`; o texto de `timestamptz` ainda sai em UTC.

/// Instante atual, em microssegundos desde 1970-01-01 UTC.
pub fn agora() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

/// Fuso IANA pelo nome (`America/Sao_Paulo`, sem diferenciar maiúsculas, como no PostgreSQL).
/// `None` se não existe.
pub fn fuso_por_nome(nome: &str) -> Option<chrono_tz::Tz> {
    let nome = nome.trim();
    chrono_tz::TZ_VARIANTS
        .iter()
        .copied()
        .find(|tz| tz.name().eq_ignore_ascii_case(nome))
}

/// Deslocamento do fuso no instante `us` (UTC), em microssegundos. Positivo a leste de UTC.
pub fn deslocamento_us(fuso: chrono_tz::Tz, us: i64) -> i64 {
    use chrono::{Offset, TimeZone};
    chrono::DateTime::from_timestamp_micros(us).map_or(0, |dt| {
        let local = fuso.from_utc_datetime(&dt.naive_utc());
        i64::from(local.offset().fix().local_minus_utc()) * 1_000_000
    })
}

/// Instante UTC, em microssegundos, de um horário local no fuso. Em horário repetido, vale o
/// primeiro. Num horário que não existe (salto do início do horário de verão), vale o
/// deslocamento de antes do salto, como no PostgreSQL.
pub fn de_local(us_local: i64, fuso: chrono_tz::Tz) -> i64 {
    use chrono::{LocalResult, TimeZone};
    let Some(naive) = chrono::DateTime::from_timestamp_micros(us_local).map(|d| d.naive_utc())
    else {
        return us_local;
    };
    match fuso.from_local_datetime(&naive) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt.timestamp_micros(),
        // Um dia antes do horário inexistente o fuso ainda está no deslocamento de antes do salto.
        LocalResult::None => us_local - deslocamento_us(fuso, us_local - DIA_US),
    }
}

/// Microssegundos por dia.
const DIA_US: i64 = 86_400_000_000;

/// Microssegundos entre 1970-01-01 e 2000-01-01, a época do formato binário do Postgres.
pub const EPOCA_POSTGRES_US: i64 = 946_684_800_000_000;

/// Dias desde 1970-01-01 para uma data civil (algoritmo de Howard Hinnant).
pub fn dias_de_data(ano: i64, mes: i64, dia: i64) -> i64 {
    let y = if mes <= 2 { ano - 1 } else { ano };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mes + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dia - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Data civil (ano, mês, dia) para dias desde 1970-01-01.
pub fn data_de_dias(dias: i64) -> (i64, i64, i64) {
    let z = dias + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dia = doy - (153 * mp + 2) / 5 + 1;
    let mes = if mp < 10 { mp + 3 } else { mp - 9 };
    let ano = yoe + era * 400 + i64::from(mes <= 2);
    (ano, mes, dia)
}

fn dias_no_mes(ano: i64, mes: i64) -> i64 {
    match mes {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            let bissexto = (ano % 4 == 0 && ano % 100 != 0) || ano % 400 == 0;
            if bissexto { 29 } else { 28 }
        }
    }
}

/// Por que um texto de data não foi aceito. No Postgres, formato errado dá `22007` e valor
/// fora do intervalo (dia 30 de fevereiro, hora 25) dá `22008`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErroData {
    Formato,
    Intervalo,
}

/// Lê um texto de data e hora. Aceita `YYYY-MM-DD`, `YYYY-MM-DD HH:MM[:SS[.frac]]` com
/// espaço ou `T`, e um deslocamento final `Z`, `+HH`, `+HH:MM` ou `-HH:MM`. Devolve os
/// microssegundos **locais** (sem o deslocamento) e o deslocamento em segundos, se houver.
pub fn ler(texto: &str) -> Result<(i64, Option<i64>), ErroData> {
    use ErroData::{Formato, Intervalo};
    let s = texto.trim();
    let (data, resto) = match s.find([' ', 'T', 't']) {
        Some(i) => (&s[..i], Some(s[i + 1..].trim_start())),
        None => (s, None),
    };
    let mut partes = data.split('-');
    let (Some(a), Some(m), Some(d), None) =
        (partes.next(), partes.next(), partes.next(), partes.next())
    else {
        return Err(Formato);
    };
    let ano: i64 = a.parse().map_err(|_| Formato)?;
    let mes: i64 = m.parse().map_err(|_| Formato)?;
    let dia: i64 = d.parse().map_err(|_| Formato)?;
    if !(1..=12).contains(&mes) || dia < 1 || dia > dias_no_mes(ano, mes) {
        return Err(Intervalo);
    }
    let mut local = dias_de_data(ano, mes, dia) * DIA_US;
    let Some(resto) = resto.filter(|r| !r.is_empty()) else {
        return Ok((local, None));
    };

    // Hora, com o deslocamento no fim (se houver).
    let (hora, deslocamento) = match resto.find(['+', '-', 'Z', 'z']) {
        Some(i) => (&resto[..i], Some(&resto[i..])),
        None => (resto, None),
    };
    let mut partes = hora.trim_end().split(':');
    let h: i64 = partes.next().ok_or(Formato)?.parse().map_err(|_| Formato)?;
    let mi: i64 = partes.next().ok_or(Formato)?.parse().map_err(|_| Formato)?;
    let (sec, frac_us) = match partes.next() {
        None => (0, 0),
        Some(sf) => {
            let (s_txt, frac) = match sf.split_once('.') {
                Some((a, b)) => (a, Some(b)),
                None => (sf, None),
            };
            let sec: i64 = s_txt.parse().map_err(|_| Formato)?;
            let frac_us = match frac {
                None => 0,
                Some(f) => {
                    if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(Formato);
                    }
                    // Até seis dígitos; além disso são descartados (o Postgres arredonda).
                    let seis: String = f.chars().take(6).collect();
                    format!("{seis:0<6}").parse::<i64>().map_err(|_| Formato)?
                }
            };
            (sec, frac_us)
        }
    };
    if partes.next().is_some() {
        return Err(Formato);
    }
    if !(0..=23).contains(&h) || !(0..=59).contains(&mi) || !(0..=59).contains(&sec) {
        return Err(Intervalo);
    }
    local += (h * 3600 + mi * 60 + sec) * 1_000_000 + frac_us;

    let offset = match deslocamento {
        None => None,
        Some(d) if d.eq_ignore_ascii_case("z") => Some(0),
        Some(d) => {
            let sinal = if d.starts_with('-') { -1 } else { 1 };
            let corpo = &d[1..];
            let (hh, mm) = match corpo.split_once(':') {
                Some((a, b)) => (a, b),
                None => (corpo, "0"),
            };
            let hh: i64 = hh.parse().map_err(|_| Formato)?;
            let mm: i64 = mm.parse().map_err(|_| Formato)?;
            if !(0..=15).contains(&hh) || !(0..=59).contains(&mm) {
                return Err(Intervalo);
            }
            Some(sinal * (hh * 3600 + mm * 60))
        }
    };
    Ok((local, offset))
}

/// Texto do Postgres para um timestamp: `2026-12-15 10:00:00`, com fração só quando há
/// (sem zeros à direita). `com_fuso` acrescenta `+00`, como em `timestamptz`.
pub fn formatar(us: i64, com_fuso: bool) -> String {
    let dias = us.div_euclid(DIA_US);
    let resto = us.rem_euclid(DIA_US);
    let (ano, mes, dia) = data_de_dias(dias);
    let segundos = resto / 1_000_000;
    let fracao = resto % 1_000_000;
    let (h, mi, s) = (segundos / 3600, (segundos / 60) % 60, segundos % 60);
    let mut texto = format!("{ano:04}-{mes:02}-{dia:02} {h:02}:{mi:02}:{s:02}");
    if fracao != 0 {
        let frac = format!("{fracao:06}");
        texto.push('.');
        texto.push_str(frac.trim_end_matches('0'));
    }
    if com_fuso {
        texto.push_str("+00");
    }
    texto
}

/// Campo de `date_part` (`year`, `hour`, `epoch` ...) de um instante. `None` se a unidade não
/// existe. Os campos seguem o Postgres: `dow` tem domingo como 0, e `second` tem a fração.
pub fn parte(campo: &str, us: i64) -> Option<f64> {
    let dias = us.div_euclid(DIA_US);
    let resto = us.rem_euclid(DIA_US);
    let (ano, mes, dia) = data_de_dias(dias);
    Some(match campo {
        "year" => ano as f64,
        "month" => mes as f64,
        "day" => dia as f64,
        "hour" => (resto / 3_600_000_000) as f64,
        "minute" => ((resto / 60_000_000) % 60) as f64,
        "second" => (resto % 60_000_000) as f64 / 1e6,
        "quarter" => ((mes - 1) / 3 + 1) as f64,
        "dow" => (dias + 4).rem_euclid(7) as f64,
        "doy" => (dias - dias_de_data(ano, 1, 1) + 1) as f64,
        "epoch" => us as f64 / 1e6,
        _ => return None,
    })
}

/// Trunca um instante até a unidade (`hour`, `week`, `month` ...). `week` começa na segunda, como
/// no Postgres. `None` se a unidade não existe.
pub fn truncar(campo: &str, us: i64) -> Option<i64> {
    let dias = us.div_euclid(DIA_US);
    let (ano, mes, _) = data_de_dias(dias);
    Some(match campo {
        "microseconds" => us,
        "milliseconds" => us - us.rem_euclid(1_000),
        "second" => us - us.rem_euclid(1_000_000),
        "minute" => us - us.rem_euclid(60_000_000),
        "hour" => us - us.rem_euclid(3_600_000_000),
        "day" => dias * DIA_US,
        "week" => {
            let segundas_desde_domingo = ((dias + 4).rem_euclid(7) + 6) % 7;
            (dias - segundas_desde_domingo) * DIA_US
        }
        "month" => dias_de_data(ano, mes, 1) * DIA_US,
        "quarter" => dias_de_data(ano, (mes - 1) / 3 * 3 + 1, 1) * DIA_US,
        "year" => dias_de_data(ano, 1, 1) * DIA_US,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dias_de_data_conhecidos() {
        assert_eq!(dias_de_data(1970, 1, 1), 0);
        assert_eq!(dias_de_data(2000, 1, 1), 10_957);
        assert_eq!(dias_de_data(2024, 2, 29), 19_782);
    }

    #[test]
    fn data_de_dias_inverte_dias_de_data() {
        for dias in [-800_000, -1, 0, 1, 10_957, 19_782, 800_000] {
            let (a, m, d) = data_de_dias(dias);
            assert_eq!(dias_de_data(a, m, d), dias);
        }
    }

    #[test]
    fn le_data_so_como_meia_noite() {
        assert_eq!(
            ler("2026-12-15"),
            Ok((dias_de_data(2026, 12, 15) * DIA_US, None))
        );
    }

    #[test]
    fn le_hora_com_fracao_e_formata_de_volta() {
        let (us, off) = ler("2026-12-15 10:00:00.5").unwrap();
        assert_eq!(off, None);
        assert_eq!(formatar(us, false), "2026-12-15 10:00:00.5");
        assert_eq!(
            formatar(ler("2026-12-15T10:00:00").unwrap().0, true),
            "2026-12-15 10:00:00+00"
        );
    }

    #[test]
    fn deslocamento_converte_para_utc_no_timestamp_com_fuso() {
        let (local, off) = ler("2026-12-15T07:00:00.000-03:00").unwrap();
        assert_eq!(off, Some(-3 * 3600));
        // 07:00 em -03:00 é 10:00 em UTC.
        assert_eq!(
            formatar(local - off.unwrap() * 1_000_000, true),
            "2026-12-15 10:00:00+00"
        );
    }

    #[test]
    fn rejeita_datas_invalidas() {
        assert_eq!(ler("2026-02-30"), Err(ErroData::Intervalo));
        assert_eq!(ler("2026-13-01"), Err(ErroData::Intervalo));
        assert_eq!(ler("abc"), Err(ErroData::Formato));
        assert_eq!(ler("2026-12-15 25:00:00"), Err(ErroData::Intervalo));
    }

    #[test]
    fn fracao_mais_longa_que_seis_digitos_e_truncada() {
        let (us, _) = ler("2026-01-01 00:00:00.1234567").unwrap();
        assert_eq!(formatar(us, false), "2026-01-01 00:00:00.123456");
    }
}
