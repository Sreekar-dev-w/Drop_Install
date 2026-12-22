//! RFC822-style control field parsing (shared by DEB control files and
//! `.PKGINFO`-adjacent formats).

/// Parse a Debian control file into ordered `(field, value)` pairs.
///
/// Handles continuation lines (leading whitespace appends a newline) and
/// ignores comment lines. Field names are compared case-insensitively by
/// callers through [`find_field`].
pub fn parse_control(raw: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in raw.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            // Continuation of the previous field.
            if let Some((_, value)) = fields.last_mut() {
                if !value.is_empty() {
                    value.push('\n');
                }
                value.push_str(line.trim_start());
            }
            continue;
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            fields.push((key.to_string(), value.trim_start().to_string()));
        }
    }
    fields
}

/// Find a field value (case-insensitive), trimmed.
pub fn find_field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

/// First paragraph of a multi-line description (the short summary).
pub fn first_paragraph(value: &str) -> String {
    value
        .split("\n\n")
        .next()
        .unwrap_or(value)
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_fields() {
        let raw = "Package: hello\nVersion: 1.0-1\nArchitecture: amd64\n";
        let fields = parse_control(raw);
        assert_eq!(find_field(&fields, "Package"), Some("hello"));
        assert_eq!(find_field(&fields, "version"), Some("1.0-1"));
        assert_eq!(find_field(&fields, "Architecture"), Some("amd64"));
    }

    #[test]
    fn parses_continuation_lines() {
        let raw =
            "Description: short summary\n long line one\n long line two\nMaintainer: A <a@b.c>\n";
        let fields = parse_control(raw);
        assert_eq!(
            find_field(&fields, "Description"),
            Some("short summary\nlong line one\nlong line two")
        );
        assert_eq!(find_field(&fields, "Maintainer"), Some("A <a@b.c>"));
    }

    #[test]
    fn ignores_comments_and_blank_lines() {
        let raw = "# comment\n\nPackage: x\n";
        let fields = parse_control(raw);
        assert_eq!(fields.len(), 1);
    }

    #[test]
    fn missing_field_is_none() {
        let fields = parse_control("Package: x\n");
        assert_eq!(find_field(&fields, "Version"), None);
        assert_eq!(find_field(&fields, "Description"), None);
    }

    #[test]
    fn first_paragraph_extraction() {
        assert_eq!(first_paragraph("summary\n\nrest of it"), "summary");
        assert_eq!(first_paragraph("only"), "only");
    }

    #[test]
    fn empty_and_malformed_lines_do_not_panic() {
        assert!(parse_control("").is_empty());
        assert!(parse_control("no-colon-here\n").is_empty());
        assert!(parse_control(":novalue\n").is_empty());
    }
}
