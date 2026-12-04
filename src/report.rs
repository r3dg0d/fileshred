//! `privsec.report/v1` envelope (see privsec-tools docs/schema).

use serde::Serialize;

pub const REPORT_SCHEMA: &str = "privsec.report/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)] // full v1 vocabulary
pub enum Severity {
    Informational,
    AttentionRecommended,
    ConfigurationIssue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Observed,
    Unavailable,
    Unverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)] // full v1 vocabulary
pub enum State {
    Succeeded,
    Partial,
    Failed,
    Unavailable,
    Unverified,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct Evidence {
    pub source: String,
    pub observation: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub id: String,
    pub check: String,
    pub title: String,
    pub severity: Severity,
    pub status: Status,
    pub confidence: Confidence,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remediation_hints: Vec<String>,
}

impl Finding {
    pub fn new(
        id: &str,
        title: impl Into<String>,
        severity: Severity,
        status: Status,
        confidence: Confidence,
    ) -> Self {
        Self {
            id: id.to_string(),
            check: id.split('.').next().unwrap_or("storage").to_string(),
            title: title.into(),
            severity,
            status,
            confidence,
            evidence: Vec::new(),
            limitation: None,
            remediation_hints: Vec::new(),
        }
    }

    /// Evidence could not be collected: never a pass.
    pub fn unavailable(id: &str, title: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::new(
            id,
            title,
            Severity::AttentionRecommended,
            Status::Unavailable,
            Confidence::High,
        )
        .evidence("fileshred", reason)
    }

    pub fn evidence(mut self, source: impl Into<String>, observation: impl Into<String>) -> Self {
        self.evidence.push(Evidence {
            source: source.into(),
            observation: observation.into(),
        });
        self
    }

    pub fn limitation(mut self, l: impl Into<String>) -> Self {
        self.limitation = Some(l.into());
        self
    }

    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.remediation_hints.push(h.into());
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub started_at: String,
    pub finished_at: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReportError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report<T: Serialize> {
    pub schema: &'static str,
    pub tool: &'static str,
    pub version: &'static str,
    pub operation: Operation,
    pub state: State,
    pub findings: Vec<Finding>,
    pub limitations: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ReportError>,
    /// Additive, tool-specific structured data (allowed by the v1 rules).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection: Option<T>,
}

pub struct Clock {
    start: std::time::SystemTime,
    instant: std::time::Instant,
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// `(rfc3339 with milliseconds, compact id form)` in UTC.
pub fn utc(t: std::time::SystemTime) -> (String, String) {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() as i64;
    let ms = d.subsec_millis();
    let (y, mo, da) = civil(secs.div_euclid(86_400));
    let sod = secs.rem_euclid(86_400);
    let (h, mi, se) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    (
        format!("{y:04}-{mo:02}-{da:02}T{h:02}:{mi:02}:{se:02}.{ms:03}Z"),
        format!("{y:04}{mo:02}{da:02}T{h:02}{mi:02}{se:02}.{ms:03}Z"),
    )
}

impl Clock {
    pub fn start() -> Self {
        Self {
            start: std::time::SystemTime::now(),
            instant: std::time::Instant::now(),
        }
    }

    pub fn operation(&self, kind: &str) -> Operation {
        let (started_at, compact) = utc(self.start);
        Operation {
            id: format!("{compact}-{}", std::process::id()),
            kind: kind.to_string(),
            started_at,
            finished_at: utc(std::time::SystemTime::now()).0,
            duration_ms: self.instant.elapsed().as_millis() as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn utc_formatting() {
        assert_eq!(utc(UNIX_EPOCH).0, "1970-01-01T00:00:00.000Z");
        let t = UNIX_EPOCH + Duration::from_millis(1_796_299_200_123); // 2026-12-03T12:00:00.123Z
        assert_eq!(utc(t).0, "2026-12-03T12:00:00.123Z");
        assert_eq!(utc(t).1, "20261203T120000.123Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400); // 2000-02-29
        assert!(utc(leap).0.starts_with("2000-02-29T"));
    }
}
