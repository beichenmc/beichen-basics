use crate::config::EconomyConfig;

/// Parse a user-supplied decimal amount (e.g. `"10"`, `"10.5"`, `"0.01"`, `"$25.50"`)
/// into exact fixed-point cents without floating-point rounding drift.
pub fn parse_amount_cents(raw: &str) -> Result<i64, String> {
    let trimmed = raw.trim().trim_start_matches('$').replace(',', "");
    if trimmed.is_empty() {
        return Err("Amount cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Amount must be non-negative.".to_string());
    }
    let trimmed = trimmed.strip_prefix('+').unwrap_or(&trimmed);

    let mut parts = trimmed.split('.');
    let whole_str = parts.next().unwrap_or("");
    let frac_str = parts.next();
    if parts.next().is_some() {
        return Err("Invalid decimal amount.".to_string());
    }

    if whole_str.is_empty() && frac_str.is_none() {
        return Err("Invalid decimal amount.".to_string());
    }
    if !whole_str.is_empty() && !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Amount contains non-numeric characters.".to_string());
    }

    let whole: i64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<i64>()
            .map_err(|_| "Amount is too large.".to_string())?
    };

    let frac: i64 = match frac_str {
        None | Some("") => 0,
        Some(f) => {
            if !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err("Amount contains non-numeric characters.".to_string());
            }
            if f.len() > 2 {
                return Err("Amount supports at most 2 decimal places.".to_string());
            }
            let parsed: i64 = f.parse().map_err(|_| "Invalid fractional digits.".to_string())?;
            if f.len() == 1 { parsed * 10 } else { parsed }
        }
    };

    whole
        .checked_mul(100)
        .and_then(|v| v.checked_add(frac))
        .ok_or_else(|| "Amount overflows supported range.".to_string())
}

/// Format fixed-point cents with currency symbol and thousands separators.
pub fn format_cents(cents: i64, cfg: &EconomyConfig) -> String {
    let neg = cents < 0;
    let abs = cents.unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;

    let whole_str = whole.to_string();
    let mut grouped = String::with_capacity(whole_str.len() + whole_str.len() / 3);
    for (idx, ch) in whole_str.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let grouped: String = grouped.chars().rev().collect();

    let sign = if neg { "-" } else { "" };
    format!("{sign}{}{grouped}.{frac:02}", cfg.currency_symbol)
}

/// Checked deposit into `balance`, clamped against `cfg.max_balance_cents`.
pub fn checked_deposit(balance: i64, amount: i64, cfg: &EconomyConfig) -> Result<i64, String> {
    if amount < 0 {
        return Err("Deposit amount must be non-negative.".to_string());
    }
    let next = balance
        .checked_add(amount)
        .ok_or_else(|| "Balance overflow.".to_string())?;
    if next > cfg.max_balance_cents {
        return Err(format!(
            "Balance would exceed maximum ({}).",
            format_cents(cfg.max_balance_cents, cfg)
        ));
    }
    Ok(next)
}

/// Checked withdrawal from `balance` (cannot drop below 0).
pub fn checked_withdraw(balance: i64, amount: i64) -> Result<i64, String> {
    if amount < 0 {
        return Err("Withdrawal amount must be non-negative.".to_string());
    }
    let next = balance
        .checked_sub(amount)
        .ok_or_else(|| "Balance underflow.".to_string())?;
    if next < 0 {
        return Err("Insufficient funds.".to_string());
    }
    Ok(next)
}

/// Checked set balance within `[0, max_balance_cents]`.
pub fn checked_set(amount: i64, cfg: &EconomyConfig) -> Result<i64, String> {
    if amount < 0 {
        return Err("Balance cannot be negative.".to_string());
    }
    if amount > cfg.max_balance_cents {
        return Err(format!(
            "Balance exceeds maximum ({}).",
            format_cents(cfg.max_balance_cents, cfg)
        ));
    }
    Ok(amount)
}

/// Entry for `/baltop` leaderboard pagination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceEntry {
    pub uuid: String,
    pub name: String,
    pub balance_cents: i64,
}

/// Sort entries descending by balance, then ascending by name, and slice a 1-based page.
pub fn paginate_baltop(
    mut entries: Vec<BalanceEntry>,
    page: usize,
    page_size: usize,
) -> (Vec<BalanceEntry>, usize, usize, i64) {
    let total_economy: i64 = entries
        .iter()
        .fold(0i64, |acc, e| acc.saturating_add(e.balance_cents.max(0)));
    entries.sort_by(|a, b| {
        b.balance_cents
            .cmp(&a.balance_cents)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    let page_size = page_size.max(1);
    let total_pages = entries.len().div_ceil(page_size).max(1);
    let clamped_page = page.clamp(1, total_pages);
    let start = (clamped_page - 1) * page_size;
    let slice = entries.into_iter().skip(start).take(page_size).collect();
    (slice, clamped_page, total_pages, total_economy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format_cents() {
        let cfg = EconomyConfig::default();
        assert_eq!(parse_amount_cents("0").unwrap(), 0);
        assert_eq!(parse_amount_cents("10").unwrap(), 1000);
        assert_eq!(parse_amount_cents("10.5").unwrap(), 1050);
        assert_eq!(parse_amount_cents("10.05").unwrap(), 1005);
        assert_eq!(parse_amount_cents("$1,234.56").unwrap(), 123_456);
        assert!(parse_amount_cents("-5").is_err());
        assert!(parse_amount_cents("1.234").is_err());
        assert!(parse_amount_cents("abc").is_err());
        assert!(parse_amount_cents("99999999999999999999").is_err());

        assert_eq!(format_cents(0, &cfg), "$0.00");
        assert_eq!(format_cents(123_456, &cfg), "$1,234.56");
        assert_eq!(format_cents(1_000_000_05, &cfg), "$1,000,000.05");
    }

    #[test]
    fn checked_arithmetic_enforces_bounds() {
        let mut cfg = EconomyConfig::default();
        cfg.max_balance_cents = 50_000;
        assert_eq!(checked_deposit(10_000, 40_000, &cfg).unwrap(), 50_000);
        assert!(checked_deposit(10_000, 40_001, &cfg).is_err());
        assert!(checked_deposit(i64::MAX, 1, &cfg).is_err());

        assert_eq!(checked_withdraw(10_000, 10_000).unwrap(), 0);
        assert!(checked_withdraw(10_000, 10_001).is_err());
        assert!(checked_set(-1, &cfg).is_err());
        assert!(checked_set(50_001, &cfg).is_err());
    }

    #[test]
    fn baltop_sorts_and_paginates() {
        let entries = vec![
            BalanceEntry { uuid: "1".into(), name: "Bob".into(), balance_cents: 500 },
            BalanceEntry { uuid: "2".into(), name: "Alice".into(), balance_cents: 1500 },
            BalanceEntry { uuid: "3".into(), name: "Charlie".into(), balance_cents: 1500 },
        ];
        let (page1, cur, total_pages, total) = paginate_baltop(entries, 1, 2);
        assert_eq!(cur, 1);
        assert_eq!(total_pages, 2);
        assert_eq!(total, 3500);
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].name, "Alice");
        assert_eq!(page1[1].name, "Charlie");
    }
}
