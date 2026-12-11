//! Job summaries for coverage, mutation testing and the security audit.

use std::fmt::Write as _;

use smop::serde_json::Value;

/// The cargo-deny job summary.
pub const DENY_SUMMARY: &str =
    "## License and Dependency Check\n\nChecked licenses, advisories, and dependency sources.\n";

/// The first `line-rate="…"` in a Cobertura report (the root element's
/// overall rate), as a fraction from 0 to 1.
pub fn line_rate(cobertura: &str) -> Option<f64> {
    const KEY: &str = "line-rate=\"";
    let start = cobertura.find(KEY)? + KEY.len();
    let rest = &cobertura[start..];
    let end = rest.find('"')?;
    rest[..end].parse().ok()
}

/// The coverage percentage with two decimals, `0` when there is no report.
pub fn percentage(rate: Option<f64>) -> String {
    rate.map_or_else(|| "0".to_owned(), |rate| format!("{:.2}", rate * 100.0))
}

/// The coverage job summary. Thresholds are informational only.
pub fn coverage_summary(rate: Option<f64>) -> String {
    let mut out = String::from("## Code Coverage Report\n\n");
    let Some(rate) = rate else {
        out.push_str("Coverage report generation failed\n");
        return out;
    };
    let pct = rate * 100.0;
    let _ = write!(out, "**Overall Coverage:** {pct:.2}%\n\n");
    out.push_str(if pct >= 85.0 {
        "✅ Coverage meets or exceeds 85% target\n"
    } else if pct >= 70.0 {
        "⚠️ Coverage is below 85% target but above 70%\n"
    } else {
        "❌ Coverage is below 70% - consider adding more tests\n"
    });
    out.push_str("\nNote: Coverage thresholds are informational only for now.\n\n");
    out.push_str("Full HTML report available in artifacts.\n");
    out
}

/// The mutation-testing job summary from cargo-mutants' JSON report, if any.
/// Lists the report's top-level counts (caught, missed, timeout, …).
pub fn mutants_summary(report: Option<&str>) -> String {
    let Some(report) = report else {
        return "Mutation testing output not found\n".to_owned();
    };
    let mut out =
        String::from("## Mutation Testing Results\n\nFull report available in artifacts.\n\n");
    let counts: Vec<String> = match smop::serde_json::from_str::<Value>(report) {
        Ok(Value::Object(map)) => map
            .iter()
            .filter(|(_, value)| value.is_number())
            .map(|(key, value)| format!("- {key}: {value}"))
            .collect(),
        _ => Vec::new(),
    };
    if !counts.is_empty() {
        out.push_str("### Summary\n");
        for count in counts {
            out.push_str(&count);
            out.push('\n');
        }
    }
    out
}

/// The security-audit job summary. `details` is `cargo audit`'s report when
/// the audit did not pass; only its first 50 lines are kept.
pub fn audit_summary(passed: bool, details: &str) -> String {
    let mut out = String::from("## Security Audit Results\n\n");
    if passed {
        out.push_str("✅ No known vulnerabilities found\n");
    } else {
        out.push_str("⚠️ Vulnerabilities detected - see details below\n\n```\n");
        for line in details.lines().take(50) {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("```\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"<?xml version="1.0"?>
<coverage line-rate="0.8765" branch-rate="0"><packages><package line-rate="0.5"/></packages></coverage>"#;

    #[test]
    fn line_rate_reads_the_root_rate() {
        assert_eq!(line_rate(REPORT), Some(0.8765));
        assert_eq!(line_rate("<coverage/>"), None);
        assert_eq!(line_rate(r#"<coverage line-rate="x"/>"#), None);
        assert_eq!(line_rate(r#"<coverage line-rate="0.5"#), None);
    }

    #[test]
    fn percentage_has_two_decimals() {
        assert_eq!(percentage(Some(0.8765)), "87.65");
        assert_eq!(percentage(None), "0");
    }

    #[test]
    fn coverage_summary_tiers() {
        assert!(coverage_summary(Some(0.9)).contains("✅ Coverage meets"));
        assert!(coverage_summary(Some(0.85)).contains("✅"));
        assert!(coverage_summary(Some(0.75)).contains("⚠️"));
        assert!(coverage_summary(Some(0.5)).contains("❌"));
        assert!(coverage_summary(Some(0.5)).contains("**Overall Coverage:** 50.00%"));
        assert!(coverage_summary(None).contains("generation failed"));
    }

    #[test]
    fn mutants_summary_lists_counts() {
        let out = mutants_summary(Some(r#"{"caught": 10, "missed": 2, "outcomes": []}"#));
        assert!(out.contains("### Summary\n- caught: 10\n- missed: 2\n"));
        assert!(!mutants_summary(Some("[]")).contains("### Summary"));
        assert!(!mutants_summary(Some("not json")).contains("### Summary"));
        assert_eq!(mutants_summary(None), "Mutation testing output not found\n");
    }

    #[test]
    fn audit_summary_keeps_fifty_lines() {
        assert!(audit_summary(true, "").contains("✅ No known vulnerabilities"));
        let mut details = String::new();
        for n in 0..60 {
            let _ = writeln!(details, "line {n}");
        }
        let out = audit_summary(false, &details);
        assert!(out.contains("line 49\n"));
        assert!(!out.contains("line 50\n"));
        assert!(out.ends_with("```\n"));
    }
}
