use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    api::{InputMethodDescriptor, determine_input_method, normalize_tier},
    error::AppError,
};

/// The standard 11 biomarker feature names in physiological sequence.
/// Reused across Digital Lab and Full Pipeline models.
pub const STANDARD_BIOMARKER_NAMES: [&str; 11] = [
    "qNet", "dvdtmax", "vmax", "vrest", "APD50", "APD90", "max_dv", "camax", "carest", "CaTD50",
    "CaTD90",
];

/// Keys stripped from simulation_jobs.sim_result inside SQL.
///
/// MUST match the exact waveform keys evicted by `crate::retention::run_trace_eviction`
/// in `src/retention.rs` ("trace", "control_trace", "traces_by_dose").
#[allow(dead_code)]
pub const EVICTED_WAVEFORM_KEYS: [&str; 3] = ["trace", "control_trace", "traces_by_dose"];

/// Maximum acceptable raw sim_result JSON size before emitting a diagnostic warning (256 KB).
pub const MAX_EXPECTED_SIM_RESULT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct BiomarkerRow {
    pub name: String,
    pub ratio: f64,
    pub change_pct: f64,
    pub control_val: Option<f64>,
    pub raw_val: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ClassVote {
    pub label: String,   // "Low", "Intermediate", "High"
    pub confidence: f64, // 0.0 - 1.0
    pub tree_votes: i64, // round(confidence * 400.0)
}

#[derive(Debug, Clone)]
pub struct ShapEntry {
    pub feature: String,
    pub value: f64,
}

/// Per-dose simulation flags stored in `sim_result.per_dose[i].flags`, in display order.
/// Values are integer counts (0 = not observed).
pub const PER_DOSE_FLAG_NAMES: [&str; 3] = ["EADs", "noDepols", "noRepols"];

#[derive(Debug, Clone)]
#[allow(non_snake_case)]
pub struct PerDoseMetrics {
    pub dose_label: String, // "1x", "2x", "3x", "4x"
    pub conc_nM: Option<f64>,
    /// Raw (physical-unit) metrics for this dose, in standard biomarker order.
    pub metrics: Vec<(String, f64)>,
    /// Simulation flags present for this dose, e.g. [("EADs", 0), ("noDepols", 0), ("noRepols", 0)].
    pub flags: Vec<(String, i64)>,
}

#[derive(Debug, Clone)]
#[allow(non_snake_case)]
pub struct ExportData {
    // Identity & Meta
    pub prediction_id: Uuid,
    pub created_at: OffsetDateTime,
    pub formatted_utc: String,
    pub source: String,
    pub input_method: InputMethodDescriptor,
    /// Human-readable input method ("Digital Lab", "CiPA drug", "New drug", ...).
    pub input_method_label: String,
    pub drug_name: Option<String>,

    // Classification & Conformal Set
    pub verdict: String,
    pub recommended_action: String,
    pub prediction_set: Vec<String>,
    pub is_ambiguous: Option<bool>,
    pub out_of_distribution: Option<bool>,
    pub alpha: Option<f64>,
    pub q_hat: Option<f64>,
    pub ml_latency_ms: Option<i32>,

    // Derived Tree Votes (Ensemble = 400 trees)
    pub votes: Vec<ClassVote>,

    // 11 Biomarkers (Stored Order)
    pub biomarkers: Vec<BiomarkerRow>,

    // SHAP Explanation
    pub has_shap: bool,
    pub base_value: Option<f64>,
    pub shap_contributions: Vec<ShapEntry>,

    // Full Pipeline Specifics
    pub is_pipeline: bool,
    pub cmax_nM: Option<f64>,
    #[allow(dead_code)]
    pub doses: Vec<f64>,
    pub dose_mode: Option<String>,
    pub sim_engine_version: Option<String>,
    pub sim_elapsed_s: Option<f64>,
    pub sim_latency_ms: Option<i32>,
    pub per_dose: Vec<PerDoseMetrics>,
}

// ----------------------------------------------------------------------------
// Database Models (Exact query shapes)
// ----------------------------------------------------------------------------

#[derive(Debug, sqlx::FromRow)]
pub struct RawPredictionDbRow {
    pub id: Uuid,
    pub user_id: Option<Uuid>,
    pub input: Value,
    pub predicted_tier: Option<String>,
    pub probabilities: Option<Value>,
    pub latency_ms: Option<i32>,
    pub prediction_set: Option<Value>,
    pub recommended_action: Option<String>,
    pub is_ambiguous: Option<bool>,
    pub out_of_distribution: Option<bool>,
    pub alpha: Option<f64>,
    pub q_hat: Option<f64>,
    pub created_at: OffsetDateTime,
    pub source: String,
    pub job_id: Option<Uuid>,
    pub job_input_mode: Option<String>,
    pub job_request: Option<Value>,
}

#[derive(Debug, sqlx::FromRow)]
#[allow(dead_code)]
pub struct RawShapDbRow {
    pub id: Uuid,
    pub prediction_id: Option<Uuid>,
    pub input: Value,
    pub predicted_class: Option<String>,
    pub base_value: Option<f64>,
    pub contributions: Option<Value>,
    pub latency_ms: Option<i32>,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, sqlx::FromRow)]
#[allow(dead_code)]
pub struct RawSimJobDbRow {
    pub id: Uuid,
    pub status: String,
    pub input_mode: Option<String>,
    pub sim_params: Option<Value>,
    pub ratios: Option<Value>,
    pub sim_result: Option<Value>,
    pub explanation: Option<Value>,
    pub sim_latency_ms: Option<i32>,
    pub traces_evicted_at: Option<OffsetDateTime>,
}

// ----------------------------------------------------------------------------
// Pure Normalization Logic (Unit-Testable without DB)
// ----------------------------------------------------------------------------

/// Parses SHAP contributions as stored in `shap_logs.contributions` or
/// `simulation_jobs.explanation[0].contributions`.
///
/// Accepted shapes:
/// - Current (Gradio `explain`): `[{"biomarker": "qNet", "shap": 0.146, "value": 0.876}, ...]`
///   where `shap` is the SHAP value and `value` is the raw input ratio (NOT a SHAP value).
/// - Legacy: `[{"feature": "qNet", "value": 0.12}, ...]` (`value` is used only when no
///   `shap`/`shap_value` key exists on the item).
/// - Map: `{"qNet": 0.12, ...}`.
///
/// Items without a name or a finite number are skipped.
pub fn parse_shap_contributions(contributions: &Value) -> Vec<ShapEntry> {
    let mut out = Vec::new();
    match contributions {
        Value::Array(items) => {
            for item in items {
                let name = ["biomarker", "feature", "name"]
                    .iter()
                    .find_map(|k| item.get(*k).and_then(|x| x.as_str()));
                let shap_val = match item.get("shap").or_else(|| item.get("shap_value")) {
                    Some(v) => v.as_f64(),
                    None => item.get("value").and_then(|x| x.as_f64()),
                };
                if let (Some(feature), Some(value)) = (name, shap_val)
                    && value.is_finite()
                {
                    out.push(ShapEntry {
                        feature: feature.to_string(),
                        value,
                    });
                }
            }
        }
        Value::Object(map) => {
            for (feature, v) in map {
                if let Some(value) = v.as_f64().filter(|x| x.is_finite()) {
                    out.push(ShapEntry {
                        feature: feature.clone(),
                        value,
                    });
                }
            }
        }
        _ => {}
    }
    out
}

/// Formats a dose multiplier as a label: 1.0 -> "1x", 1.5 -> "1.5x".
pub fn format_dose_label(dose: f64) -> String {
    format!("{}x", dose)
}

/// Numeric sort key for labels like "2x" / "10x"; non-numeric labels sort last.
fn dose_sort_key(label: &str) -> f64 {
    label
        .trim()
        .trim_end_matches(['x', 'X'])
        .parse::<f64>()
        .unwrap_or(f64::MAX)
}

/// Extracts numeric metrics from a `raw_metrics` object in standard biomarker order
/// (qNet first), followed by any non-standard keys alphabetically.
fn ordered_metrics(raw: Option<&Value>) -> Vec<(String, f64)> {
    let Some(map) = raw.and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut out: Vec<(String, f64)> = STANDARD_BIOMARKER_NAMES
        .iter()
        .filter_map(|name| {
            map.get(*name)
                .and_then(|v| v.as_f64())
                .map(|v| (name.to_string(), v))
        })
        .collect();
    let mut extra: Vec<(String, f64)> = map
        .iter()
        .filter(|(k, _)| !STANDARD_BIOMARKER_NAMES.contains(&k.as_str()))
        .filter_map(|(k, v)| v.as_f64().map(|x| (k.clone(), x)))
        .collect();
    extra.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend(extra);
    out
}

/// Parses `flags: {"EADs": 0, "noDepols": 0, "noRepols": 0}` (integer counts; booleans
/// are read as 1/0). Only flags present in the data are returned, in display order.
fn parse_flags(flags: Option<&Value>) -> Vec<(String, i64)> {
    let Some(map) = flags.and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    PER_DOSE_FLAG_NAMES
        .iter()
        .filter_map(|name| {
            let v = map.get(*name)?;
            let n = v
                .as_i64()
                .or_else(|| v.as_f64().map(|f| f.round() as i64))
                .or_else(|| v.as_bool().map(i64::from))?;
            Some((name.to_string(), n))
        })
        .collect()
}

/// Parses `sim_result.per_dose`.
///
/// - Current shape (array): `[{"dose": 1.0, "conc_nM": 70, "elapsed_s": 73, "kept_beat": 997,
///   "flags": {...}, "ratios": [11], "raw_metrics": {11 keys}}, ...]`. Array order is kept;
///   the label comes from `dose` (or top-level `doses[i]`, else "Dose N").
/// - Legacy shape (object): `{"1x": {"conc_nM": .., "raw_metrics": {..}}, ...}`, sorted
///   numerically by label.
///
/// Only `raw_metrics` are reported as metrics; per-dose `ratios` are never presented as raw values.
pub fn parse_per_dose(sim_result: &Value) -> Vec<PerDoseMetrics> {
    let top_doses = sim_result.get("doses").and_then(|v| v.as_array());
    match sim_result.get("per_dose") {
        Some(Value::Array(entries)) => entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.is_object())
            .map(|(i, e)| {
                let dose_num = e.get("dose").and_then(|v| v.as_f64()).or_else(|| {
                    top_doses
                        .and_then(|d| d.get(i))
                        .and_then(|v| v.as_f64())
                });
                let dose_label = e
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .or_else(|| dose_num.map(format_dose_label))
                    .unwrap_or_else(|| format!("Dose {}", i + 1));
                PerDoseMetrics {
                    dose_label,
                    conc_nM: e.get("conc_nM").and_then(|v| v.as_f64()),
                    metrics: ordered_metrics(e.get("raw_metrics")),
                    flags: parse_flags(e.get("flags")),
                }
            })
            .collect(),
        Some(Value::Object(map)) => {
            let mut out: Vec<PerDoseMetrics> = map
                .iter()
                .map(|(label, e)| PerDoseMetrics {
                    dose_label: label.clone(),
                    conc_nM: e.get("conc_nM").and_then(|v| v.as_f64()),
                    metrics: ordered_metrics(e.get("raw_metrics")),
                    flags: parse_flags(e.get("flags")),
                })
                .collect();
            out.sort_by(|a, b| {
                dose_sort_key(&a.dose_label)
                    .total_cmp(&dose_sort_key(&b.dose_label))
                    .then_with(|| a.dose_label.cmp(&b.dose_label))
            });
            out
        }
        _ => Vec::new(),
    }
}

pub fn normalize_export_data(
    pred: RawPredictionDbRow,
    shap_opt: Option<RawShapDbRow>,
    job_opt: Option<RawSimJobDbRow>,
) -> ExportData {
    let input_method = determine_input_method(
        &pred.source,
        pred.job_input_mode.as_deref(),
        pred.job_request.as_ref(),
    );

    let drug_name = input_method.drug.clone();

    let utc = pred.created_at.to_offset(time::UtcOffset::UTC);
    let formatted_utc = format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        utc.year(),
        utc.month() as u8,
        utc.day(),
        utc.hour(),
        utc.minute()
    );

    let verdict = pred
        .predicted_tier
        .as_deref()
        .map(normalize_tier)
        .unwrap_or_else(|| "Not recorded".to_string());

    let recommended_action = pred
        .recommended_action
        .as_deref()
        .map(normalize_tier)
        .unwrap_or_else(|| "Not recorded".to_string());

    let prediction_set = pred
        .prediction_set
        .as_ref()
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(normalize_tier))
                .collect()
        })
        .unwrap_or_default();

    // 1. Parse Votes (Low, Intermediate, High order)
    let mut votes = vec![
        ClassVote {
            label: "Low".to_string(),
            confidence: 0.0,
            tree_votes: 0,
        },
        ClassVote {
            label: "Intermediate".to_string(),
            confidence: 0.0,
            tree_votes: 0,
        },
        ClassVote {
            label: "High".to_string(),
            confidence: 0.0,
            tree_votes: 0,
        },
    ];

    if let Some(probs_arr) = pred.probabilities.as_ref().and_then(|v| v.as_array()) {
        for item in probs_arr {
            let label = item
                .get("label")
                .and_then(|v| v.as_str())
                .map(normalize_tier)
                .unwrap_or_default();
            let conf = item
                .get("confidence")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let tree_votes = (conf * 400.0).round() as i64;

            if let Some(entry) = votes
                .iter_mut()
                .find(|v| v.label.eq_ignore_ascii_case(&label))
            {
                entry.confidence = conf;
                entry.tree_votes = tree_votes;
            }
        }
    }

    // 2. Extract Biomarkers
    let mut biomarkers = Vec::new();
    let sim_res = job_opt.as_ref().and_then(|j| j.sim_result.as_ref());
    let control_metrics = sim_res.and_then(|r| r.get("control_metrics"));
    let raw_metrics = sim_res.and_then(|r| r.get("raw_metrics"));

    if let Some(ratios_arr) = pred.input.as_array() {
        for (i, val) in ratios_arr.iter().enumerate() {
            let ratio = val.as_f64().unwrap_or(1.0);
            let name = if i < STANDARD_BIOMARKER_NAMES.len() {
                STANDARD_BIOMARKER_NAMES[i].to_string()
            } else {
                format!("feature_{}", i + 1)
            };

            let control_val = control_metrics
                .and_then(|m| m.get(&name))
                .and_then(|v| v.as_f64());
            let raw_val = raw_metrics
                .and_then(|m| m.get(&name))
                .and_then(|v| v.as_f64());

            let mut change_pct = (ratio.abs() - 1.0) * 100.0;
            // Values that round to 0.00% are shown as exactly 0 (avoids "-0.00%").
            if change_pct.abs() < 0.005 {
                change_pct = 0.0;
            }

            biomarkers.push(BiomarkerRow {
                name,
                ratio,
                change_pct,
                control_val,
                raw_val,
            });
        }
    }

    // 3. Extract SHAP (shap_logs or fallback to simulation_jobs.explanation)
    let (mut base_value, mut shap_contributions) = match &shap_opt {
        Some(s) => (
            s.base_value,
            s.contributions
                .as_ref()
                .map(parse_shap_contributions)
                .unwrap_or_default(),
        ),
        None => (None, Vec::new()),
    };

    // Fallback: simulation_jobs.explanation[0] when shap_logs yielded no contributions.
    if shap_contributions.is_empty()
        && let Some(first_obj) = job_opt
            .as_ref()
            .and_then(|j| j.explanation.as_ref())
            .and_then(|expl| expl.as_array())
            .and_then(|a| a.first())
    {
        let fallback = first_obj
            .get("contributions")
            .map(parse_shap_contributions)
            .unwrap_or_default();
        let fallback_base = first_obj.get("base_value").and_then(|v| v.as_f64());
        if !fallback.is_empty() {
            shap_contributions = fallback;
            base_value = fallback_base.or(base_value);
        } else if base_value.is_none() {
            base_value = fallback_base;
        }
    }

    let has_shap = !shap_contributions.is_empty() || base_value.is_some();

    // Sort SHAP contributions by absolute magnitude descending
    shap_contributions.sort_by(|a, b| {
        b.value
            .abs()
            .partial_cmp(&a.value.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // 4. Extract Simulation Metrics (Full Pipeline)
    let is_pipeline = pred.source == "pipeline" || job_opt.is_some();
    #[allow(non_snake_case)]
    let mut cmax_nM = None;
    let mut doses = Vec::new();
    let mut dose_mode = None;
    let mut sim_engine_version = None;
    let mut sim_elapsed_s = None;
    let mut sim_latency_ms = None;
    let mut per_dose = Vec::new();

    if let Some(j) = &job_opt {
        sim_latency_ms = j.sim_latency_ms;
        if let Some(params) = &j.sim_params {
            cmax_nM = params.get("cmax_nM").and_then(|v| v.as_f64());
        }

        if let Some(res) = &j.sim_result {
            dose_mode = res
                .get("dose_mode")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            sim_engine_version = res
                .get("engine_version")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            sim_elapsed_s = res.get("elapsed_s").and_then(|v| v.as_f64());

            if let Some(doses_arr) = res.get("doses").and_then(|v| v.as_array()) {
                doses = doses_arr.iter().filter_map(|v| v.as_f64()).collect();
            }

            per_dose = parse_per_dose(res);
        }
    }

    let input_method_label = input_method.mode_label.clone().unwrap_or_else(|| {
        if is_pipeline {
            "Full Pipeline".to_string()
        } else {
            "Digital Lab".to_string()
        }
    });

    ExportData {
        prediction_id: pred.id,
        created_at: pred.created_at,
        formatted_utc,
        source: pred.source,
        input_method,
        input_method_label,
        drug_name,
        verdict,
        recommended_action,
        prediction_set,
        is_ambiguous: pred.is_ambiguous,
        out_of_distribution: pred.out_of_distribution,
        alpha: pred.alpha,
        q_hat: pred.q_hat,
        ml_latency_ms: pred.latency_ms,
        votes,
        biomarkers,
        has_shap,
        base_value,
        shap_contributions,
        is_pipeline,
        cmax_nM,
        doses,
        dose_mode,
        sim_engine_version,
        sim_elapsed_s,
        sim_latency_ms,
        per_dose,
    }
}

// ----------------------------------------------------------------------------
// Database Fetcher (3 Lean Queries, Waveforms Stripped in SQL)
// ----------------------------------------------------------------------------

pub async fn fetch_export_db_rows(
    db: &sqlx::PgPool,
    prediction_id: Uuid,
) -> Result<
    (
        RawPredictionDbRow,
        Option<RawShapDbRow>,
        Option<RawSimJobDbRow>,
    ),
    AppError,
> {
    // Query 1: Prediction row + left join simulation_jobs request/input_mode
    let pred_row: Option<RawPredictionDbRow> = sqlx::query_as(
        r#"
        SELECT 
            p.id, p.user_id, p.input, p.predicted_tier, p.probabilities, p.latency_ms,
            p.prediction_set, p.recommended_action, p.is_ambiguous, p.out_of_distribution,
            p.alpha, p.q_hat, p.created_at, p.source, p.job_id,
            sj.input_mode AS job_input_mode, sj.request AS job_request
        FROM prediction_logs p
        LEFT JOIN simulation_jobs sj ON p.job_id = sj.id
        WHERE p.id = $1
        "#,
    )
    .bind(prediction_id)
    .fetch_optional(db)
    .await?;

    let pred_row = match pred_row {
        Some(r) => r,
        None => return Err(AppError::NotFound("Run not found".into())),
    };

    // Query 2: Linked SHAP explanation (latest by created_at)
    let shap_row: Option<RawShapDbRow> = sqlx::query_as(
        r#"
        SELECT id, prediction_id, input, predicted_class, base_value, contributions, latency_ms, created_at
        FROM shap_logs
        WHERE prediction_id = $1
        ORDER BY created_at DESC
        LIMIT 1
        "#,
    )
    .bind(prediction_id)
    .fetch_optional(db)
    .await?;

    // Query 3: Simulation job details with waveform keys stripped directly inside SQL
    let job_row: Option<RawSimJobDbRow> = if let Some(job_id) = pred_row.job_id {
        let j: Option<RawSimJobDbRow> = sqlx::query_as(
            r#"
            SELECT 
                id, status, input_mode, sim_params, ratios,
                (sim_result - 'trace' - 'control_trace' - 'traces_by_dose') AS sim_result,
                explanation, sim_latency_ms, traces_evicted_at
            FROM simulation_jobs
            WHERE id = $1
            "#,
        )
        .bind(job_id)
        .fetch_optional(db)
        .await?;

        // Diagnostic size check: warn if stripped sim_result exceeds 256 KB
        if let Some(res) = j.as_ref().and_then(|sim_j| sim_j.sim_result.as_ref()) {
            let serialized_len = serde_json::to_string(res).map(|s| s.len()).unwrap_or(0);
            if serialized_len > MAX_EXPECTED_SIM_RESULT_BYTES {
                tracing::warn!(
                    job_id = %job_id,
                    bytes = serialized_len,
                    "Stripped sim_result size exceeds 256 KB threshold"
                );
            }
        }

        j
    } else {
        None
    };

    Ok((pred_row, shap_row, job_row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_normalizer_digital_lab_full() {
        let now = OffsetDateTime::now_utc();
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!([
                0.8674, 0.99, 1.0, -1.0000, 1.4, 1.1457, -0.8569, 1.05, 1.0, 1.1, 1.05
            ]),
            predicted_tier: Some("Low".to_string()),
            probabilities: Some(json!([
                {"label": "low", "confidence": 0.85},
                {"label": "intermediate", "confidence": 0.10},
                {"label": "high", "confidence": 0.05}
            ])),
            latency_ms: Some(250),
            prediction_set: Some(json!(["Low"])),
            recommended_action: Some("Low".to_string()),
            is_ambiguous: Some(false),
            out_of_distribution: Some(false),
            alpha: Some(0.1),
            q_hat: Some(0.85),
            created_at: now,
            source: "digital_lab".to_string(),
            job_id: None,
            job_input_mode: None,
            job_request: None,
        };

        let shap = RawShapDbRow {
            id: Uuid::new_v4(),
            prediction_id: Some(pred.id),
            input: pred.input.clone(),
            predicted_class: Some("Low".to_string()),
            base_value: Some(0.42),
            contributions: Some(json!([
                {"feature": "qNet", "value": 0.12},
                {"feature": "dvdtmax", "value": -0.05}
            ])),
            latency_ms: Some(150),
            created_at: now,
        };

        let export_data = normalize_export_data(pred, Some(shap), None);

        assert_eq!(export_data.verdict, "Low");
        assert_eq!(export_data.recommended_action, "Low");
        assert_eq!(export_data.prediction_set, vec!["Low"]);
        assert_eq!(export_data.votes.len(), 3);
        assert_eq!(export_data.votes[0].label, "Low");
        assert_eq!(export_data.votes[0].tree_votes, 340); // 0.85 * 400
        assert_eq!(export_data.votes[1].tree_votes, 40); // 0.10 * 400
        assert_eq!(export_data.votes[2].tree_votes, 20); // 0.05 * 400
        assert_eq!(export_data.biomarkers.len(), 11);
        assert_eq!(export_data.biomarkers[0].name, "qNet");
        assert!((export_data.biomarkers[0].change_pct - (-13.26)).abs() < 1e-2);
        assert_eq!(export_data.biomarkers[3].name, "vrest");
        assert!((export_data.biomarkers[3].change_pct - 0.0).abs() < 1e-4); // -1.0000 -> 0.00%
        assert_eq!(export_data.biomarkers[5].name, "APD90");
        assert!((export_data.biomarkers[5].change_pct - 14.57).abs() < 1e-2); // +14.57%
        assert_eq!(export_data.biomarkers[6].name, "max_dv");
        assert!((export_data.biomarkers[6].change_pct - (-14.31)).abs() < 1e-2); // -0.8569 -> -14.31%
        assert!(export_data.has_shap);
        assert_eq!(export_data.shap_contributions.len(), 2);
        assert_eq!(export_data.shap_contributions[0].feature, "qNet");
    }

    #[test]
    fn test_biomarker_change_pct_magnitude() {
        let now = OffsetDateTime::now_utc();
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!([
                0.8674, 1.0, 1.0, -1.0000, 1.0, 1.1457, -0.8569, 1.0, 1.0, 1.0, 1.0
            ]),
            predicted_tier: Some("Low".to_string()),
            probabilities: None,
            latency_ms: None,
            prediction_set: None,
            recommended_action: None,
            is_ambiguous: None,
            out_of_distribution: None,
            alpha: None,
            q_hat: None,
            created_at: now,
            source: "digital_lab".to_string(),
            job_id: None,
            job_input_mode: None,
            job_request: None,
        };

        let data = normalize_export_data(pred, None, None);
        // qNet: 0.8674 -> (|0.8674| - 1) * 100 = -13.26%
        assert!((data.biomarkers[0].change_pct - (-13.26)).abs() < 1e-2);
        // vrest: -1.0000 -> (|-1.0000| - 1) * 100 = 0.00%
        assert!((data.biomarkers[3].change_pct - 0.0).abs() < 1e-4);
        // APD90: 1.1457 -> (|1.1457| - 1) * 100 = +14.57%
        assert!((data.biomarkers[5].change_pct - 14.57).abs() < 1e-2);
        // max_dv: -0.8569 -> (|-0.8569| - 1) * 100 = -14.31%
        assert!((data.biomarkers[6].change_pct - (-14.31)).abs() < 1e-2);
    }

    #[test]
    fn test_normalizer_pre_0009_nulls_and_no_shap() {
        let now = OffsetDateTime::now_utc();
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!([1.0, 1.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0, 1.0, 1.0]),
            predicted_tier: Some("High".to_string()),
            probabilities: Some(json!([
                {"label": "high", "confidence": 0.9225},
                {"label": "intermediate", "confidence": 0.0775},
                {"label": "low", "confidence": 0.0}
            ])),
            latency_ms: Some(300),
            // Pre-0009 NULLs:
            prediction_set: None,
            recommended_action: None,
            is_ambiguous: None,
            out_of_distribution: None,
            alpha: None,
            q_hat: None,
            created_at: now,
            source: "digital_lab".to_string(),
            job_id: None,
            job_input_mode: None,
            job_request: None,
        };

        let export_data = normalize_export_data(pred, None, None);

        assert_eq!(export_data.verdict, "High");
        assert_eq!(export_data.recommended_action, "Not recorded");
        assert!(export_data.prediction_set.is_empty());
        assert_eq!(export_data.alpha, None);
        assert_eq!(export_data.q_hat, None);
        assert!(!export_data.has_shap);
        assert!(export_data.shap_contributions.is_empty());
        // Vote tree rounding: 0.9225 * 400 = 369, 0.0775 * 400 = 31, 0.0 = 0
        let high_vote = export_data
            .votes
            .iter()
            .find(|v| v.label == "High")
            .unwrap();
        let int_vote = export_data
            .votes
            .iter()
            .find(|v| v.label == "Intermediate")
            .unwrap();
        let low_vote = export_data.votes.iter().find(|v| v.label == "Low").unwrap();
        assert_eq!(high_vote.tree_votes, 369);
        assert_eq!(int_vote.tree_votes, 31);
        assert_eq!(low_vote.tree_votes, 0);
        assert_eq!(
            high_vote.tree_votes + int_vote.tree_votes + low_vote.tree_votes,
            400
        );
    }

    #[test]
    fn test_normalizer_non_summing_rounding_vote_case() {
        let now = OffsetDateTime::now_utc();
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!(vec![1.0; 11]),
            predicted_tier: Some("Intermediate".to_string()),
            // Exact one-third split:
            probabilities: Some(json!([
                {"label": "low", "confidence": 0.3333333},
                {"label": "intermediate", "confidence": 0.3333333},
                {"label": "high", "confidence": 0.3333333}
            ])),
            latency_ms: Some(100),
            prediction_set: Some(json!(["Low", "Intermediate", "High"])),
            recommended_action: Some("Intermediate".to_string()),
            is_ambiguous: Some(true),
            out_of_distribution: Some(false),
            alpha: Some(0.1),
            q_hat: Some(0.5),
            created_at: now,
            source: "digital_lab".to_string(),
            job_id: None,
            job_input_mode: None,
            job_request: None,
        };

        let export_data = normalize_export_data(pred, None, None);
        // Each confidence * 400 rounds to 133
        for v in &export_data.votes {
            assert_eq!(v.tree_votes, 133);
        }
        let total: i64 = export_data.votes.iter().map(|v| v.tree_votes).sum();
        assert_eq!(total, 399); // Verifies non-summing 133/133/133 behavior matching UI round(confidence * 400)
    }

    #[test]
    fn test_normalizer_full_pipeline_multi_dose() {
        let now = OffsetDateTime::now_utc();
        let job_id = Uuid::new_v4();
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!([0.62, 0.99, 1.0, -1.0, 1.4, 1.5, -0.6, 1.05, 1.0, 1.1, 1.05]),
            predicted_tier: Some("High".to_string()),
            probabilities: Some(json!([
                {"label": "high", "confidence": 0.8},
                {"label": "intermediate", "confidence": 0.15},
                {"label": "low", "confidence": 0.05}
            ])),
            latency_ms: Some(400),
            prediction_set: Some(json!(["High"])),
            recommended_action: Some("High".to_string()),
            is_ambiguous: Some(false),
            out_of_distribution: Some(false),
            alpha: Some(0.1),
            q_hat: Some(0.7),
            created_at: now,
            source: "pipeline".to_string(),
            job_id: Some(job_id),
            job_input_mode: Some("cipa_drug".to_string()),
            job_request: Some(json!({"drug": "cisapride"})),
        };

        let sim_job = RawSimJobDbRow {
            id: job_id,
            status: "done".to_string(),
            input_mode: Some("cipa_drug".to_string()),
            sim_params: Some(json!({
                "drug": "cisapride",
                "cmax_nM": 10.0,
                "doses": [1.0, 2.0, 3.0, 4.0]
            })),
            ratios: Some(pred.input.clone()),
            sim_result: Some(json!({
                "dose_mode": "mean_1_to_4",
                "doses": [1.0, 2.0, 3.0, 4.0],
                "conc_nM": [10.0, 20.0, 30.0, 40.0],
                "elapsed_s": 120.5,
                "engine_version": "1.0.0",
                "control_metrics": {"qNet": 0.8, "dvdtmax": 100.0},
                "raw_metrics": {"qNet": 0.496, "dvdtmax": 99.0},
                "per_dose": {
                    "1x": {"conc_nM": 10.0, "raw_metrics": {"qNet": 0.6}},
                    "2x": {"conc_nM": 20.0, "raw_metrics": {"qNet": 0.5}},
                    "3x": {"conc_nM": 30.0, "raw_metrics": {"qNet": 0.45}},
                    "4x": {"conc_nM": 40.0, "raw_metrics": {"qNet": 0.44}}
                }
            })),
            explanation: Some(json!([
                {
                    "predicted_class": "High",
                    "base_value": 0.5,
                    "contributions": [
                        {"feature": "qNet", "value": 0.25},
                        {"feature": "APD90", "value": -0.15}
                    ]
                }
            ])),
            sim_latency_ms: Some(125000),
            traces_evicted_at: None,
        };

        let export_data = normalize_export_data(pred, None, Some(sim_job));

        assert!(export_data.is_pipeline);
        assert_eq!(export_data.drug_name.as_deref(), Some("cisapride"));
        assert_eq!(export_data.cmax_nM, Some(10.0));
        assert_eq!(export_data.doses, vec![1.0, 2.0, 3.0, 4.0]);
        assert_eq!(export_data.dose_mode.as_deref(), Some("mean_1_to_4"));
        assert_eq!(export_data.sim_engine_version.as_deref(), Some("1.0.0"));
        assert_eq!(export_data.per_dose.len(), 4);
        assert!(export_data.has_shap); // Fallback to simulation_jobs.explanation worked!
        assert_eq!(export_data.shap_contributions.len(), 2);
        assert_eq!(export_data.shap_contributions[0].feature, "qNet");
        assert_eq!(export_data.shap_contributions[0].value, 0.25);
    }

    // ------------------------------------------------------------------------
    // Real production shapes (trimmed/rounded from prod run-detail responses)
    // ------------------------------------------------------------------------

    fn digital_lab_pred(input: Value) -> RawPredictionDbRow {
        RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input,
            predicted_tier: Some("Intermediate".to_string()),
            probabilities: Some(json!([
                {"confidence": 1.0, "label": "intermediate"},
                {"confidence": 0.0, "label": "high"},
                {"confidence": 0.0, "label": "low"}
            ])),
            latency_ms: Some(496),
            prediction_set: Some(json!(["intermediate"])),
            recommended_action: Some("Intermediate".to_string()),
            is_ambiguous: Some(false),
            out_of_distribution: Some(false),
            alpha: Some(0.1538),
            q_hat: Some(0.534),
            created_at: OffsetDateTime::UNIX_EPOCH,
            source: "digital_lab".to_string(),
            job_id: None,
            job_input_mode: None,
            job_request: None,
        }
    }

    #[test]
    fn test_parse_shap_real_shape_uses_shap_not_value() {
        // shap_logs.contributions as stored in prod: "value" is the raw ratio, "shap" is the SHAP value.
        let contributions = json!([
            {"biomarker": "qNet", "shap": 0.1464, "value": 0.8766},
            {"biomarker": "dvdtmax", "shap": -0.0016, "value": 1.0001},
            {"biomarker": "vrest", "shap": 0.1061, "value": -1.0}
        ]);
        let parsed = parse_shap_contributions(&contributions);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].feature, "qNet");
        assert_eq!(parsed[0].value, 0.1464);
        assert_eq!(parsed[1].feature, "dvdtmax");
        assert_eq!(parsed[1].value, -0.0016);
        assert_eq!(parsed[2].value, 0.1061); // not the raw ratio -1.0
    }

    #[test]
    fn test_parse_shap_legacy_map_and_garbage() {
        let legacy = json!([{"feature": "qNet", "value": 0.12}, {"feature": "APD90", "value": -0.05}]);
        let parsed = parse_shap_contributions(&legacy);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].feature, "APD90");
        assert_eq!(parsed[1].value, -0.05);

        let map = json!({"qNet": 0.3, "APD90": -0.1});
        assert_eq!(parse_shap_contributions(&map).len(), 2);

        // An item with a non-numeric "shap" must NOT fall back to the raw "value".
        let bad_shap = json!([{"biomarker": "qNet", "shap": null, "value": 0.87}]);
        assert!(parse_shap_contributions(&bad_shap).is_empty());

        assert!(parse_shap_contributions(&json!([])).is_empty());
        assert!(parse_shap_contributions(&json!("garbage")).is_empty());
        assert!(parse_shap_contributions(&json!([{"biomarker": "qNet"}, 42, null])).is_empty());
    }

    #[test]
    fn test_normalizer_real_digital_lab_shap_and_label() {
        let pred = digital_lab_pred(json!([
            0.8766, 1.0001, 1.0015, -0.999996, 1.1397, 1.1578, -0.8415, 1.0283, 1.01, 1.0374, 1.0117
        ]));
        let shap = RawShapDbRow {
            id: Uuid::new_v4(),
            prediction_id: Some(pred.id),
            input: pred.input.clone(),
            predicted_class: Some("Intermediate".to_string()),
            base_value: Some(0.3334),
            contributions: Some(json!([
                {"biomarker": "dvdtmax", "shap": 0.0035, "value": 1.0001},
                {"biomarker": "qNet", "shap": 0.1464, "value": 0.8766},
                {"biomarker": "APD90", "shap": 0.0979, "value": 1.1578}
            ])),
            latency_ms: Some(296),
            created_at: OffsetDateTime::UNIX_EPOCH,
        };

        let data = normalize_export_data(pred, Some(shap), None);
        assert!(data.has_shap);
        assert_eq!(data.shap_contributions.len(), 3);
        // Sorted by |shap| descending
        assert_eq!(data.shap_contributions[0].feature, "qNet");
        assert_eq!(data.shap_contributions[1].feature, "APD90");
        assert_eq!(data.input_method_label, "Digital Lab");
        assert!(!data.is_pipeline);
        assert_eq!(data.prediction_set, vec!["Intermediate"]);
        assert_eq!(data.votes[1].tree_votes, 400);

        // vrest -0.999996 -> exactly +0.0 (never "-0.00%")
        let vrest = &data.biomarkers[3];
        assert_eq!(vrest.name, "vrest");
        assert_eq!(vrest.change_pct, 0.0);
        assert!(!vrest.change_pct.is_sign_negative());
    }

    #[test]
    fn test_shap_falls_back_to_job_explanation_when_shap_logs_empty() {
        let mut pred = digital_lab_pred(json!(vec![1.0; 11]));
        pred.source = "pipeline".to_string();
        let job_id = Uuid::new_v4();
        pred.job_id = Some(job_id);

        let empty_shap = RawShapDbRow {
            id: Uuid::new_v4(),
            prediction_id: Some(pred.id),
            input: pred.input.clone(),
            predicted_class: None,
            base_value: None,
            contributions: Some(json!([])),
            latency_ms: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
        };
        let job = RawSimJobDbRow {
            id: job_id,
            status: "done".to_string(),
            input_mode: Some("cipa_drug".to_string()),
            sim_params: None,
            ratios: None,
            sim_result: None,
            explanation: Some(json!([{
                "predicted_class": "High",
                "base_value": 0.3333,
                "contributions": [{"biomarker": "qNet", "shap": 0.1674, "value": 0.6602}]
            }])),
            sim_latency_ms: None,
            traces_evicted_at: None,
        };

        let data = normalize_export_data(pred, Some(empty_shap), Some(job));
        assert!(data.has_shap);
        assert_eq!(data.base_value, Some(0.3333));
        assert_eq!(data.shap_contributions.len(), 1);
        assert_eq!(data.shap_contributions[0].value, 0.1674);
    }

    fn real_raw_metrics(qnet: f64) -> Value {
        // Keys arrive alphabetically from jsonb, as in prod.
        json!({
            "APD50": 300, "APD90": 379, "CaTD50": 322, "CaTD90": 743,
            "camax": 0.000252, "carest": 0.0000757, "dvdtmax": 72.898,
            "max_dv": -0.278, "qNet": qnet, "vmax": 41.815, "vrest": -88.012
        })
    }

    #[test]
    fn test_parse_per_dose_real_array() {
        let sim_result = json!({
            "doses": [1.0, 2.0],
            "dose_mode": "mean_of_doses",
            "per_dose": [
                {
                    "dose": 1.0, "conc_nM": 70, "elapsed_s": 73, "kept_beat": 997,
                    "flags": {"EADs": 0, "noDepols": 0, "noRepols": 0},
                    "ratios": [0.752, 1.0, 1.003, -1.0, 1.261, 1.307, -0.738, 1.053, 1.015, 1.07, 1.023],
                    "raw_metrics": real_raw_metrics(52.423)
                },
                {
                    "dose": 2.0, "conc_nM": 140, "elapsed_s": 72.8, "kept_beat": 899,
                    "flags": {"EADs": 2, "noDepols": 0, "noRepols": 1},
                    "ratios": [0.674, 1.0, 1.004, -1.0, 1.357, 1.431, -0.671, 1.062, 1.017, 1.1, 1.039],
                    "raw_metrics": real_raw_metrics(46.97)
                }
            ]
        });

        let pd = parse_per_dose(&sim_result);
        assert_eq!(pd.len(), 2);
        assert_eq!(pd[0].dose_label, "1x");
        assert_eq!(pd[1].dose_label, "2x");
        assert_eq!(pd[0].conc_nM, Some(70.0));
        assert_eq!(pd[1].conc_nM, Some(140.0));

        // Standard biomarker order (qNet first), not jsonb's alphabetical order.
        let names: Vec<&str> = pd[0].metrics.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, STANDARD_BIOMARKER_NAMES.to_vec());
        assert_eq!(pd[0].metrics[0], ("qNet".to_string(), 52.423));

        assert_eq!(
            pd[0].flags,
            vec![
                ("EADs".to_string(), 0),
                ("noDepols".to_string(), 0),
                ("noRepols".to_string(), 0)
            ]
        );
        assert_eq!(pd[1].flags[0], ("EADs".to_string(), 2));
        assert_eq!(pd[1].flags[2], ("noRepols".to_string(), 1));
    }

    #[test]
    fn test_parse_per_dose_label_fallbacks_and_missing_raw_metrics() {
        assert_eq!(format_dose_label(1.0), "1x");
        assert_eq!(format_dose_label(1.5), "1.5x");

        let sim_result = json!({
            "doses": [3.0, 4.0],
            "per_dose": [
                {"conc_nM": 210, "ratios": [1.0, 1.0], "flags": {"EADs": true}},
                {"conc_nM": 280},
                "not-an-object"
            ]
        });
        let pd = parse_per_dose(&sim_result);
        assert_eq!(pd.len(), 2);
        assert_eq!(pd[0].dose_label, "3x"); // from top-level doses[0]
        assert_eq!(pd[1].dose_label, "4x");
        // Ratios are never presented as raw metrics.
        assert!(pd[0].metrics.is_empty());
        assert_eq!(pd[0].flags, vec![("EADs".to_string(), 1)]);
        assert!(pd[1].flags.is_empty());

        let no_doses = json!({"per_dose": [{"conc_nM": 1}]});
        assert_eq!(parse_per_dose(&no_doses)[0].dose_label, "Dose 1");
        assert!(parse_per_dose(&json!({})).is_empty());
    }

    #[test]
    fn test_parse_per_dose_legacy_object_numeric_order() {
        let sim_result = json!({
            "per_dose": {
                "10x": {"conc_nM": 100.0, "raw_metrics": {"qNet": 0.3}},
                "2x": {"conc_nM": 20.0, "raw_metrics": {"qNet": 0.5}},
                "1x": {"conc_nM": 10.0, "raw_metrics": {"qNet": 0.6}}
            }
        });
        let pd = parse_per_dose(&sim_result);
        let labels: Vec<&str> = pd.iter().map(|p| p.dose_label.as_str()).collect();
        assert_eq!(labels, vec!["1x", "2x", "10x"]);
        assert_eq!(pd[1].conc_nM, Some(20.0));
        assert!(pd[0].flags.is_empty());
    }

    #[test]
    fn test_input_method_label_pipeline_modes() {
        let mut pred = digital_lab_pred(json!(vec![1.0; 11]));
        pred.source = "pipeline".to_string();
        pred.job_input_mode = Some("cipa_drug".to_string());
        pred.job_request = Some(json!({"drug": "azimilide"}));
        let data = normalize_export_data(pred, None, None);
        assert_eq!(data.input_method_label, "CiPA drug");
        assert_eq!(data.drug_name.as_deref(), Some("azimilide"));

        let mut pred2 = digital_lab_pred(json!(vec![1.0; 11]));
        pred2.source = "pipeline".to_string();
        let data2 = normalize_export_data(pred2, None, None);
        assert_eq!(data2.input_method_label, "Full Pipeline");
    }
}
