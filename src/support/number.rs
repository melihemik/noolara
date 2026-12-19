//! Number formatting helpers (`number_to_currency`, `number_with_delimiter`, ...).

/// `1234567.891` -> `"1,234,567.891"`.
pub fn number_with_delimiter(n: f64) -> String {
    number_with_delimiter_opts(n, ",", ".")
}

/// Delimit the integer part with `delimiter` and use `separator` for decimals.
pub fn number_with_delimiter_opts(n: f64, delimiter: &str, separator: &str) -> String {
    let raw = format!("{n}");
    delimit(&raw, delimiter, separator)
}

fn delimit(raw: &str, delimiter: &str, separator: &str) -> String {
    let (sign, raw) = raw.strip_prefix('-').map(|r| ("-", r)).unwrap_or(("", raw));
    let (int, frac) = match raw.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (raw, None),
    };
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push_str(delimiter);
        }
        grouped.push(c);
    }
    match frac {
        Some(f) => format!("{sign}{grouped}{separator}{f}"),
        None => format!("{sign}{grouped}"),
    }
}

/// `number_with_precision(3.14159, 2)` -> `"3.14"`.
pub fn number_with_precision(n: f64, precision: usize) -> String {
    format!("{n:.precision$}")
}

/// `number_to_currency(1234.5, "$")` -> `"$1,234.50"`.
pub fn number_to_currency(n: f64, unit: &str) -> String {
    let formatted = delimit(&format!("{:.2}", n.abs()), ",", ".");
    if n < 0.0 { format!("-{unit}{formatted}") } else { format!("{unit}{formatted}") }
}

/// Currency with explicit format, e.g. Turkish lira: `number_to_currency_opts(1234.5, "₺", ".", ",", true)`
/// -> `"1.234,50 ₺"`.
pub fn number_to_currency_opts(n: f64, unit: &str, delimiter: &str, separator: &str, unit_after: bool) -> String {
    let formatted = delimit(&format!("{:.2}", n.abs()), delimiter, separator);
    let sign = if n < 0.0 { "-" } else { "" };
    if unit_after { format!("{sign}{formatted} {unit}") } else { format!("{sign}{unit}{formatted}") }
}

/// `number_to_percentage(45.678, 1)` -> `"45.7%"`.
pub fn number_to_percentage(n: f64, precision: usize) -> String {
    format!("{n:.precision$}%")
}

/// `number_to_human_size(1_234_567)` -> `"1.18 MB"`.
pub fn number_to_human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["Bytes", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return if bytes == 1 { "1 Byte".into() } else { format!("{bytes} Bytes") };
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    let s = format!("{size:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s} {}", UNITS[unit])
}

/// `number_to_human(1_234_567.0)` -> `"1.23 Million"`.
pub fn number_to_human(n: f64) -> String {
    const UNITS: [(f64, &str); 5] = [
        (1e15, "Quadrillion"),
        (1e12, "Trillion"),
        (1e9, "Billion"),
        (1e6, "Million"),
        (1e3, "Thousand"),
    ];
    for (size, name) in UNITS {
        if n.abs() >= size {
            let s = format!("{:.2}", n / size);
            let s = s.trim_end_matches('0').trim_end_matches('.');
            return format!("{s} {name}");
        }
    }
    let s = format!("{n:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `number_to_phone(5551234567)` -> `"555-123-4567"`.
pub fn number_to_phone(n: u64) -> String {
    let s = n.to_string();
    if s.len() == 10 {
        format!("{}-{}-{}", &s[..3], &s[3..6], &s[6..])
    } else if s.len() == 7 {
        format!("{}-{}", &s[..3], &s[3..])
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(number_with_delimiter(1234567.0), "1,234,567");
        assert_eq!(number_with_delimiter(-1234.5), "-1,234.5");
        assert_eq!(number_with_precision(3.14159, 2), "3.14");
        assert_eq!(number_to_currency(1234.5, "$"), "$1,234.50");
        assert_eq!(number_to_currency(-5.0, "$"), "-$5.00");
        assert_eq!(number_to_currency_opts(1234.5, "₺", ".", ",", true), "1.234,50 ₺");
        assert_eq!(number_to_percentage(45.678, 1), "45.7%");
        assert_eq!(number_to_human_size(1), "1 Byte");
        assert_eq!(number_to_human_size(2048), "2 KB");
        assert_eq!(number_to_human_size(1_234_567), "1.18 MB");
        assert_eq!(number_to_human(1_234_567.0), "1.23 Million");
        assert_eq!(number_to_human(500.0), "500");
        assert_eq!(number_to_phone(5551234567), "555-123-4567");
    }
}
