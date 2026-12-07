//! Chart specs a Marble draws with `glass.chart.create`; the iOS client
//! renders them natively with Swift Charts.

use serde_json::{Value, json};

const KINDS: &[&str] = &["bar", "line", "pie"];
const MAX_SERIES: usize = 6;
const MAX_POINTS: usize = 60;

/// Check a chart request and return the normalised spec.
pub fn validate(arguments: &Value) -> Result<Value, String> {
    let kind = arguments["kind"].as_str().unwrap_or("bar");
    if !KINDS.contains(&kind) {
        return Err(format!("kind must be one of {}", KINDS.join(", ")));
    }
    let title = arguments["title"].as_str().unwrap_or("").trim();
    if title.is_empty() || title.chars().count() > 120 {
        return Err("title is required, up to 120 characters".into());
    }
    let series = arguments["series"]
        .as_array()
        .filter(|series| !series.is_empty() && series.len() <= MAX_SERIES)
        .ok_or(format!("series must list 1 to {MAX_SERIES} series"))?;
    let mut out = Vec::new();
    for item in series {
        let name = item["name"].as_str().unwrap_or("").trim();
        let points = item["points"]
            .as_array()
            .filter(|points| !points.is_empty() && points.len() <= MAX_POINTS)
            .ok_or(format!("each series needs 1 to {MAX_POINTS} points"))?;
        let mut clean = Vec::new();
        for point in points {
            let x = match &point["x"] {
                Value::String(x) if !x.trim().is_empty() => {
                    x.trim().chars().take(40).collect::<String>()
                }
                Value::Number(x) => x.to_string(),
                _ => return Err("each point needs an x label".into()),
            };
            let y = point["y"]
                .as_f64()
                .filter(|y| y.is_finite())
                .ok_or("each point needs a numeric y")?;
            clean.push(json!({"x": x, "y": y}));
        }
        out.push(json!({"name": if name.is_empty() { title } else { name }, "points": clean}));
    }
    Ok(json!({
        "type": "glass.chart",
        "version": 1,
        "kind": kind,
        "title": title,
        "xLabel": arguments["xLabel"].as_str().unwrap_or(""),
        "yLabel": arguments["yLabel"].as_str().unwrap_or(""),
        "series": out,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_spec_is_normalised() {
        let spec = validate(&json!({"kind":"bar","title":"Spend","series":[{"name":"S","points":[{"x":"Jan","y":1},{"x":2,"y":3.5}]}]})).unwrap();
        assert_eq!(spec["series"][0]["points"][1]["x"], "2");
        assert_eq!(spec["type"], "glass.chart");
    }

    #[test]
    fn chart_errors_name_the_field() {
        assert!(
            validate(&json!({"kind":"radar","title":"x","series":[]}))
                .unwrap_err()
                .contains("kind")
        );
        assert!(
            validate(&json!({"title":"x","series":[{"points":[{"x":"a"}]}]}))
                .unwrap_err()
                .contains("numeric y")
        );
    }
}
