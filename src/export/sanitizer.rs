use uuid::Uuid;

/// Evaluates whether a user with `role` and `user_id` is permitted to access a record owned by `owner_id`.
///
/// Rules:
/// - Admins (`role == "admin"`) can access any record (including records with NULL owner).
/// - Non-admins can ONLY access records where `owner_id == Some(user_id)`.
/// - Records with NULL owner (`owner_id == None`) cannot be accessed by non-admins.
pub fn can_access(role: &str, user_id: Uuid, owner_id: Option<Uuid>) -> bool {
    if role == "admin" {
        return true;
    }
    match owner_id {
        Some(owner) => owner == user_id,
        None => false,
    }
}

/// Neutralizes potential Excel formula injection (CSV/Spreadsheet injection).
///
/// If a text string starts with '=', '+', '-', or '@', prepends a single quote `'`
/// so that Excel treats it strictly as a literal text cell.
pub fn neutralize_formula(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.starts_with('=')
        || trimmed.starts_with('+')
        || trimmed.starts_with('-')
        || trimmed.starts_with('@')
    {
        format!("'{}", text)
    } else {
        text.to_string()
    }
}

/// Sanitizes a string to Latin-1 / ASCII safe representation for Type 1 Helvetica fonts.
/// Replaces common Unicode typographical characters with their ASCII equivalents
/// and replaces any other non-Latin-1 character with '?'.
pub fn sanitize_latin1(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            // Typographical quotes and apostrophes
            '\u{2018}' | '\u{2019}' | '\u{201B}' | '`' => out.push('\''),
            '\u{201C}' | '\u{201D}' | '\u{201F}' => out.push('"'),
            // Dashes, hyphens and minus signs
            '\u{2013}' | '\u{2014}' | '\u{2015}' | '\u{2212}' => out.push('-'),
            // Bullets and symbols
            '\u{2022}' | '\u{2023}' | '\u{25E6}' => out.push('*'),
            '\u{2026}' => out.push_str("..."),
            // Micro symbol
            '\u{00B5}' | '\u{03BC}' => out.push('u'),
            // Delta symbol
            '\u{0394}' | '\u{03B4}' => out.push('d'),
            // Standard Latin-1 range
            c if (c as u32) <= 0xFF => out.push(c),
            // Fallback for other non-Latin-1
            _ => out.push('?'),
        }
    }
    out
}

/// Generates a sanitized attachment filename according to the contract:
/// `cardivex_<digital-lab|full-pipeline>_<drug-or-id8>_<YYYYMMDD-HHMM>.<ext>`
///
/// Ensures the filename only contains characters in `[A-Za-z0-9_-]`.
pub fn generate_export_filename(
    source: &str,
    drug_or_id: &str,
    created_at: time::OffsetDateTime,
    extension: &str,
) -> String {
    let flow_label = if source == "digital_lab" {
        "digital-lab"
    } else {
        "full-pipeline"
    };

    // Sanitize drug_or_id: lowercase, replace spaces/dots/specials with hyphen, keep alphanumeric and underscores/hyphens
    let mut clean_tag: String = drug_or_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();

    // Collapse multiple consecutive hyphens
    while clean_tag.contains("--") {
        clean_tag = clean_tag.replace("--", "-");
    }
    let clean_tag = clean_tag.trim_matches('-');
    let tag = if clean_tag.is_empty() {
        "record"
    } else if clean_tag.len() > 30 {
        &clean_tag[..30]
    } else {
        clean_tag
    };

    // Format timestamp in UTC as YYYYMMDD-HHMM
    let utc = created_at.to_offset(time::UtcOffset::UTC);
    let year = utc.year();
    let month = utc.month() as u8;
    let day = utc.day();
    let hour = utc.hour();
    let minute = utc.minute();
    let time_str = format!("{:04}{:02}{:02}-{:02}{:02}", year, month, day, hour, minute);

    format!("cardivex_{}_{}_{}.{}", flow_label, tag, time_str, extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_can_access() {
        let user1 = Uuid::new_v4();
        let user2 = Uuid::new_v4();

        // Owner access
        assert!(can_access("user", user1, Some(user1)));
        // Other user access
        assert!(!can_access("user", user1, Some(user2)));
        // Admin access to other user's record
        assert!(can_access("admin", user1, Some(user2)));
        // Admin access to unowned (null) record
        assert!(can_access("admin", user1, None));
        // Normal user access to unowned record rejected
        assert!(!can_access("user", user1, None));
    }

    #[test]
    fn test_neutralize_formula() {
        assert_eq!(neutralize_formula("=SUM(A1:A10)"), "'=SUM(A1:A10)");
        assert_eq!(neutralize_formula("+12345"), "'+12345");
        assert_eq!(
            neutralize_formula("-cmd|' /C calc'!A0"),
            "'-cmd|' /C calc'!A0"
        );
        assert_eq!(neutralize_formula("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(neutralize_formula("Normal Text"), "Normal Text");
        assert_eq!(neutralize_formula("123.45"), "123.45");
    }

    #[test]
    fn test_sanitize_latin1() {
        assert_eq!(sanitize_latin1("“Hello World”"), "\"Hello World\"");
        assert_eq!(sanitize_latin1("It’s a test—really"), "It's a test-really");
        assert_eq!(sanitize_latin1("ΔAPD90 & 10µM"), "dAPD90 & 10uM");
    }

    #[test]
    fn test_generate_export_filename() {
        let ts = time::OffsetDateTime::UNIX_EPOCH;
        let fn1 = generate_export_filename("digital_lab", "a0eebc99", ts, "pdf");
        assert_eq!(fn1, "cardivex_digital-lab_a0eebc99_19700101-0000.pdf");

        let fn2 = generate_export_filename("pipeline", "Cisapride (10nM)", ts, "xlsx");
        assert_eq!(
            fn2,
            "cardivex_full-pipeline_cisapride-10nm_19700101-0000.xlsx"
        );

        // Very long drug name truncated
        let long_drug = "a".repeat(50);
        let fn3 = generate_export_filename("pipeline", &long_drug, ts, "pdf");
        assert_eq!(
            fn3.len(),
            "cardivex_full-pipeline_".len() + 30 + "_19700101-0000.pdf".len()
        );
    }
}
