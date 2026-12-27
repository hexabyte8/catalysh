// src/api/assurance/mod.rs
// Shared types for the Catalyst Center Assurance data APIs (`/dna/data/api/v1/...`).

pub mod applications;
pub mod clients;
pub mod clienttrace;
pub mod events;
pub mod issues;
pub mod networkdevices;
pub mod trends;

use crate::helpers::utils::current_timestamp;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

/// Longest window accepted by the Assurance event API, and used for every
/// `--hours` option so the commands behave consistently.
pub const MAX_WINDOW_HOURS: u32 = 7 * 24;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TimeWindow {
    pub start_time: u64,
    pub end_time: u64,
}

impl TimeWindow {
    pub fn last_hours(hours: u32) -> Self {
        let end_time = current_timestamp();
        Self {
            start_time: end_time.saturating_sub(u64::from(hours) * 3_600_000),
            end_time,
        }
    }

    pub fn hours(&self) -> f64 {
        (self.end_time - self.start_time) as f64 / 3_600_000.0
    }
}

pub fn hours_arg(value: &str) -> std::result::Result<u32, String> {
    let hours: u32 = value
        .parse()
        .map_err(|_| "must be a whole number".to_string())?;
    if (1..=MAX_WINDOW_HOURS).contains(&hours) {
        Ok(hours)
    } else {
        Err(format!("must be between 1 and {MAX_WINDOW_HOURS} (7 days)"))
    }
}

/// Normalise a MAC address in any common notation to `AA:BB:CC:DD:EE:FF`.
pub fn normalize_mac(value: &str) -> Option<String> {
    let hex: String = value
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | '.'))
        .collect();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let hex = hex.to_ascii_uppercase();
    Some(
        hex.as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(":"),
    )
}

/// Format a Catalyst Center epoch-millisecond timestamp in local time.
pub fn format_ms(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|time| {
            time.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| ms.to_string())
}

pub fn format_opt_ms(ms: Option<i64>) -> String {
    ms.map(format_ms).unwrap_or_else(|| "N/A".to_string())
}

/// Deserialize `null` the same as a missing field.
pub fn null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Accept a string, number or boolean for a text field; some controller versions
/// return numeric codes where the documentation shows strings.
pub fn lenient_string<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(
        match Option::<serde_json::Value>::deserialize(deserializer)? {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => Some(s),
            Some(other) => Some(other.to_string()),
        },
    )
}

#[derive(Debug, Deserialize)]
pub struct DataResponse<T> {
    pub response: T,
}

#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub struct PagedResponse<T> {
    #[serde(default, deserialize_with = "null_default")]
    pub response: Vec<T>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NamedValue {
    pub name: String,
    #[serde(default)]
    pub value: serde_json::Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AggregateValue {
    pub name: String,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default)]
    pub value: serde_json::Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendGroup {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub attributes: Vec<NamedValue>,
    #[serde(default, deserialize_with = "null_default")]
    pub aggregate_attributes: Vec<AggregateValue>,
}

/// One time bucket returned by any `.../trendAnalytics` endpoint.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendPoint {
    pub timestamp: i64,
    #[serde(default, deserialize_with = "null_default")]
    pub attributes: Vec<NamedValue>,
    #[serde(default, deserialize_with = "null_default")]
    pub aggregate_attributes: Vec<AggregateValue>,
    #[serde(default, deserialize_with = "null_default")]
    pub groups: Vec<TrendGroup>,
}

pub fn value_as_f64(value: &serde_json::Value) -> Option<f64> {
    match value {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn find_aggregate(values: &[AggregateValue], name: &str, function: &str) -> Option<f64> {
    values
        .iter()
        .find(|a| a.name == name && a.function.as_deref().is_none_or(|f| f == function))
        .and_then(|a| value_as_f64(&a.value))
}

impl TrendPoint {
    pub fn aggregate(&self, name: &str, function: &str) -> Option<f64> {
        find_aggregate(&self.aggregate_attributes, name, function)
    }

    pub fn attribute(&self, name: &str) -> Option<&serde_json::Value> {
        self.attributes
            .iter()
            .find(|a| a.name == name)
            .map(|a| &a.value)
            .filter(|v| !v.is_null())
    }

    pub fn attribute_f64(&self, name: &str) -> Option<f64> {
        self.attribute(name).and_then(value_as_f64)
    }
}

impl TrendGroup {
    pub fn attribute(&self, name: &str) -> Option<&serde_json::Value> {
        self.attributes
            .iter()
            .find(|a| a.name == name)
            .map(|a| &a.value)
    }

    pub fn aggregate(&self, name: &str, function: &str) -> Option<f64> {
        find_aggregate(&self.aggregate_attributes, name, function)
    }
}

pub fn display_value(value: Option<&serde_json::Value>) -> String {
    match value {
        None | Some(serde_json::Value::Null) => "N/A".to_string(),
        Some(serde_json::Value::String(s)) if s.is_empty() => "N/A".to_string(),
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

pub fn format_number(value: Option<f64>, decimals: usize) -> String {
    value
        .map(|v| format!("{v:.decimals$}"))
        .unwrap_or_else(|| "N/A".to_string())
}

pub fn format_bytes(value: Option<f64>) -> String {
    let Some(mut v) = value else {
        return "N/A".to_string();
    };
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v.abs() < 1024.0 || unit == "TB" {
            return if unit == "B" {
                format!("{v:.0} {unit}")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_mac_notations() {
        for input in ["aabb.ccdd.eeff", "AA-BB-CC-DD-EE-FF", "aa:bb:cc:dd:ee:ff"] {
            assert_eq!(normalize_mac(input).as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        }
        assert_eq!(normalize_mac("10.0.0.1"), None);
        assert_eq!(normalize_mac("aabb.ccdd.eef"), None);
    }

    #[test]
    fn reads_documented_trend_aggregates_and_attributes() {
        let point: TrendPoint = serde_json::from_str(
            r#"{"timestamp":1707759900000,
                "attributes":[{"name":"ssid","value":"alpha"},{"name":"goodDeviceCount","value":"12"}],
                "aggregateAttributes":[{"name":"rssi","function":"min","value":-80},
                                       {"name":"rssi","function":"avg","value":-50.5}]}"#,
        )
        .unwrap();
        assert_eq!(point.aggregate("rssi", "avg"), Some(-50.5));
        assert_eq!(point.aggregate("rssi", "max"), None);
        assert_eq!(point.attribute_f64("goodDeviceCount"), Some(12.0));
        assert_eq!(display_value(point.attribute("ssid")), "alpha");
    }
}
