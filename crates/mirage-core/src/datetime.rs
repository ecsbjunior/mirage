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
pub fn tz_by_name(name: &str) -> Option<chrono_tz::Tz> {
    let name = name.trim();
    chrono_tz::TZ_VARIANTS
        .iter()
        .copied()
        .find(|tz| tz.name().eq_ignore_ascii_case(name))
}

/// Deslocamento do fuso no instante `us` (UTC), em microssegundos. Positivo a leste de UTC.
pub fn offset_us(tz: chrono_tz::Tz, us: i64) -> i64 {
    use chrono::{Offset, TimeZone};
    chrono::DateTime::from_timestamp_micros(us).map_or(0, |dt| {
        let local = tz.from_utc_datetime(&dt.naive_utc());
        i64::from(local.offset().fix().local_minus_utc()) * 1_000_000
    })
}

/// Instante UTC, em microssegundos, de um horário local no fuso. Em horário repetido, vale o
/// primeiro. Num horário que não existe (salto do início do horário de verão), vale o
/// deslocamento de antes do salto, como no PostgreSQL.
pub fn of_local(us_local: i64, tz: chrono_tz::Tz) -> i64 {
    use chrono::{LocalResult, TimeZone};
    let Some(naive) = chrono::DateTime::from_timestamp_micros(us_local).map(|d| d.naive_utc())
    else {
        return us_local;
    };
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt.timestamp_micros(),
        // Um dia antes do horário inexistente o fuso ainda está no deslocamento de antes do salto.
        LocalResult::None => us_local - offset_us(tz, us_local - DAY_US),
    }
}

/// Microssegundos por dia.
const DAY_US: i64 = 86_400_000_000;

/// Microssegundos entre 1970-01-01 e 2000-01-01, a época do formato binário do Postgres.
pub const POSTGRES_EPOCH_US: i64 = 946_684_800_000_000;

/// Dias desde 1970-01-01 para uma data civil (algoritmo de Howard Hinnant).
pub fn days_of_date(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Data civil (ano, mês, dia) para dias desde 1970-01-01.
pub fn date_of_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            let is_leap_year = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if is_leap_year { 29 } else { 28 }
        }
    }
}

/// Por que um texto de data não foi aceito. No Postgres, formato errado dá `22007` e valor
/// fora do intervalo (dia 30 de fevereiro, hora 25) dá `22008`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateError {
    InvalidFormat,
    OutOfRange,
}

/// Lê um texto de data e hora. Aceita `YYYY-MM-DD`, `YYYY-MM-DD HH:MM[:SS[.frac_part]]` com
/// espaço ou `T`, e um deslocamento final `Z`, `+HH`, `+HH:MM` ou `-HH:MM`. Devolve os
/// microssegundos **locais** (sem o deslocamento) e o deslocamento em segundos, se houver.
pub fn read(text: &str) -> Result<(i64, Option<i64>), DateError> {
    use DateError::{InvalidFormat, OutOfRange};
    let s = text.trim();
    let (date, rest) = match s.find([' ', 'T', 't']) {
        Some(i) => (&s[..i], Some(s[i + 1..].trim_start())),
        None => (s, None),
    };
    let mut parts = date.split('-');
    let (Some(a), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(InvalidFormat);
    };
    let year: i64 = a.parse().map_err(|_| InvalidFormat)?;
    let month: i64 = m.parse().map_err(|_| InvalidFormat)?;
    let day: i64 = d.parse().map_err(|_| InvalidFormat)?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return Err(OutOfRange);
    }
    let mut local = days_of_date(year, month, day) * DAY_US;
    let Some(rest) = rest.filter(|r| !r.is_empty()) else {
        return Ok((local, None));
    };

    // Hora, com o deslocamento no fim (se houver).
    let (time, offset) = match rest.find(['+', '-', 'Z', 'z']) {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    let mut parts = time.trim_end().split(':');
    let h: i64 = parts
        .next()
        .ok_or(InvalidFormat)?
        .parse()
        .map_err(|_| InvalidFormat)?;
    let mi: i64 = parts
        .next()
        .ok_or(InvalidFormat)?
        .parse()
        .map_err(|_| InvalidFormat)?;
    let (sec, fraction_us) = match parts.next() {
        None => (0, 0),
        Some(sf) => {
            let (sec_text, frac_part) = match sf.split_once('.') {
                Some((a, b)) => (a, Some(b)),
                None => (sf, None),
            };
            let sec: i64 = sec_text.parse().map_err(|_| InvalidFormat)?;
            let fraction_us = match frac_part {
                None => 0,
                Some(f) => {
                    if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(InvalidFormat);
                    }
                    // Até seis dígitos; além disso são descartados (o Postgres arredonda).
                    let six: String = f.chars().take(6).collect();
                    format!("{six:0<6}")
                        .parse::<i64>()
                        .map_err(|_| InvalidFormat)?
                }
            };
            (sec, fraction_us)
        }
    };
    if parts.next().is_some() {
        return Err(InvalidFormat);
    }
    if !(0..=23).contains(&h) || !(0..=59).contains(&mi) || !(0..=59).contains(&sec) {
        return Err(OutOfRange);
    }
    local += (h * 3600 + mi * 60 + sec) * 1_000_000 + fraction_us;

    let offset = match offset {
        None => None,
        Some(d) if d.eq_ignore_ascii_case("z") => Some(0),
        Some(d) => {
            let sign = if d.starts_with('-') { -1 } else { 1 };
            let body_text = &d[1..];
            let (hh, mm) = match body_text.split_once(':') {
                Some((a, b)) => (a, b),
                None => (body_text, "0"),
            };
            let hh: i64 = hh.parse().map_err(|_| InvalidFormat)?;
            let mm: i64 = mm.parse().map_err(|_| InvalidFormat)?;
            if !(0..=15).contains(&hh) || !(0..=59).contains(&mm) {
                return Err(OutOfRange);
            }
            Some(sign * (hh * 3600 + mm * 60))
        }
    };
    Ok((local, offset))
}

/// Texto do Postgres para um timestamp: `2026-12-15 10:00:00`, com fração só quando há
/// (sem zeros à direita). `com_fuso` acrescenta `+00`, como em `timestamptz`.
pub fn format_value(us: i64, with_tz: bool) -> String {
    let days = us.div_euclid(DAY_US);
    let rest = us.rem_euclid(DAY_US);
    let (year, month, day) = date_of_days(days);
    let seconds = rest / 1_000_000;
    let fraction = rest % 1_000_000;
    let (h, mi, s) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    let mut text = format!("{year:04}-{month:02}-{day:02} {h:02}:{mi:02}:{s:02}");
    if fraction != 0 {
        let frac_part = format!("{fraction:06}");
        text.push('.');
        text.push_str(frac_part.trim_end_matches('0'));
    }
    if with_tz {
        text.push_str("+00");
    }
    text
}

/// Campo de `date_part` (`year`, `hour`, `epoch` ...) de um instante. `None` se a unidade não
/// existe. Os campos seguem o Postgres: `dow` tem domingo como 0, e `second` tem a fração.
pub fn parte(field_name: &str, us: i64) -> Option<f64> {
    let days = us.div_euclid(DAY_US);
    let rest = us.rem_euclid(DAY_US);
    let (year, month, day) = date_of_days(days);
    Some(match field_name {
        "year" => year as f64,
        "month" => month as f64,
        "day" => day as f64,
        "hour" => (rest / 3_600_000_000) as f64,
        "minute" => ((rest / 60_000_000) % 60) as f64,
        "second" => (rest % 60_000_000) as f64 / 1e6,
        "quarter" => ((month - 1) / 3 + 1) as f64,
        "dow" => (days + 4).rem_euclid(7) as f64,
        "doy" => (days - days_of_date(year, 1, 1) + 1) as f64,
        "epoch" => us as f64 / 1e6,
        _ => return None,
    })
}

/// Trunca um instante até a unidade (`hour`, `week`, `month` ...). `week` começa na segunda, como
/// no Postgres. `None` se a unidade não existe.
pub fn truncate(field_name: &str, us: i64) -> Option<i64> {
    let days = us.div_euclid(DAY_US);
    let (year, month, _) = date_of_days(days);
    Some(match field_name {
        "microseconds" => us,
        "milliseconds" => us - us.rem_euclid(1_000),
        "second" => us - us.rem_euclid(1_000_000),
        "minute" => us - us.rem_euclid(60_000_000),
        "hour" => us - us.rem_euclid(3_600_000_000),
        "day" => days * DAY_US,
        "week" => {
            let weekdays_since_sunday = ((days + 4).rem_euclid(7) + 6) % 7;
            (days - weekdays_since_sunday) * DAY_US
        }
        "month" => days_of_date(year, month, 1) * DAY_US,
        "quarter" => days_of_date(year, (month - 1) / 3 * 3 + 1, 1) * DAY_US,
        "year" => days_of_date(year, 1, 1) * DAY_US,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_of_date_known_values() {
        assert_eq!(days_of_date(1970, 1, 1), 0);
        assert_eq!(days_of_date(2000, 1, 1), 10_957);
        assert_eq!(days_of_date(2024, 2, 29), 19_782);
    }

    #[test]
    fn date_of_days_inverts_days_of_date() {
        for days in [-800_000, -1, 0, 1, 10_957, 19_782, 800_000] {
            let (a, m, d) = date_of_days(days);
            assert_eq!(days_of_date(a, m, d), days);
        }
    }

    #[test]
    fn reads_date_only_as_midnight() {
        assert_eq!(
            read("2026-12-15"),
            Ok((days_of_date(2026, 12, 15) * DAY_US, None))
        );
    }

    #[test]
    fn reads_time_with_fraction_and_formats_back() {
        let (us, off) = read("2026-12-15 10:00:00.5").unwrap();
        assert_eq!(off, None);
        assert_eq!(format_value(us, false), "2026-12-15 10:00:00.5");
        assert_eq!(
            format_value(read("2026-12-15T10:00:00").unwrap().0, true),
            "2026-12-15 10:00:00+00"
        );
    }

    #[test]
    fn offset_converts_to_utc_in_timestamp_with_tz() {
        let (local, off) = read("2026-12-15T07:00:00.000-03:00").unwrap();
        assert_eq!(off, Some(-3 * 3600));
        // 07:00 em -03:00 é 10:00 em UTC.
        assert_eq!(
            format_value(local - off.unwrap() * 1_000_000, true),
            "2026-12-15 10:00:00+00"
        );
    }

    #[test]
    fn rejects_invalid_dates() {
        assert_eq!(read("2026-02-30"), Err(DateError::OutOfRange));
        assert_eq!(read("2026-13-01"), Err(DateError::OutOfRange));
        assert_eq!(read("abc"), Err(DateError::InvalidFormat));
        assert_eq!(read("2026-12-15 25:00:00"), Err(DateError::OutOfRange));
    }

    #[test]
    fn fraction_longer_than_six_digits_is_truncated() {
        let (us, _) = read("2026-01-01 00:00:00.1234567").unwrap();
        assert_eq!(format_value(us, false), "2026-01-01 00:00:00.123456");
    }
}
