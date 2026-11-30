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

#[derive(Debug, Clone)]
#[allow(non_snake_case)]
pub struct PerDoseMetrics {
    pub dose_label: String, // "1x", "2x", "3x", "4x"
    pub conc_nM: Option<f64>,
    pub metrics: Vec<(String, f64)>,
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

            let sign = if let Some(ctrl) = control_val {
                if ctrl < 0.0 { -1.0 } else { 1.0 }
            } else if name.eq_ignore_ascii_case("vrest") || name.eq_ignore_ascii_case("max_dv") {
                -1.0
            } else {
                1.0
            };
            let change_pct = (ratio - sign) * 100.0;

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
    let mut has_shap = false;
    let mut base_value = None;
    let mut shap_contributions = Vec::new();

    if let Some(s) = shap_opt {
        has_shap = true;
        base_value = s.base_value;
        if let Some(arr) = s.contributions.as_ref().and_then(|v| v.as_array()) {
            for item in arr {
                if let (Some(f), Some(v)) = (
                    item.get("feature").and_then(|x| x.as_str()),
                    item.get("value").and_then(|x| x.as_f64()),
                ) {
                    shap_contributions.push(ShapEntry {
                        feature: f.to_string(),
                        value: v,
                    });
                }
            }
        }
    } else if let Some(first_obj) = job_opt
        .as_ref()
        .and_then(|j| j.explanation.as_ref())
        .and_then(|expl| expl.as_array())
        .and_then(|a| a.first())
    {
        has_shap = true;
        base_value = first_obj.get("base_value").and_then(|v| v.as_f64());
        if let Some(arr) = first_obj.get("contributions").and_then(|v| v.as_array()) {
            for item in arr {
                if let (Some(f), Some(v)) = (
                    item.get("feature").and_then(|x| x.as_str()),
                    item.get("value").and_then(|x| x.as_f64()),
                ) {
                    shap_contributions.push(ShapEntry {
                        feature: f.to_string(),
                        value: v,
                    });
                }
            }
        }
    }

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

            if let Some(per_dose_map) = res.get("per_dose").and_then(|v| v.as_object()) {
                // Collect dose keys (e.g. "1x", "2x", "3x", "4x")
                for (dose_lbl, dose_val) in per_dose_map {
                    let mut metrics = Vec::new();
                    if let Some(raw_m) = dose_val.get("raw_metrics").and_then(|v| v.as_object()) {
                        for (k, v) in raw_m {
                            if let Some(num) = v.as_f64() {
                                metrics.push((k.clone(), num));
                            }
                        }
                    }
                    metrics.sort_by(|a, b| a.0.cmp(&b.0));
                    per_dose.push(PerDoseMetrics {
                        dose_label: dose_lbl.clone(),
                        conc_nM: dose_val.get("conc_nM").and_then(|v| v.as_f64()),
                        metrics,
                    });
                }
                // Sort per-dose keys in logical order ("1x", "2x", "3x", "4x")
                per_dose.sort_by(|a, b| a.dose_label.cmp(&b.dose_label));
            }
        }
    }

    ExportData {
        prediction_id: pred.id,
        created_at: pred.created_at,
        formatted_utc,
        source: pred.source,
        input_method,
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
                0.62, 0.99, 1.0, -1.0000, 1.4, 1.5, -0.8569, 1.05, 1.0, 1.1, 1.05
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
        assert!((export_data.biomarkers[0].change_pct - (-38.0)).abs() < 1e-4);
        assert_eq!(export_data.biomarkers[3].name, "vrest");
        assert!((export_data.biomarkers[3].change_pct - 0.0).abs() < 1e-4); // -1.0000 -> 0.00%
        assert_eq!(export_data.biomarkers[6].name, "max_dv");
        assert!((export_data.biomarkers[6].change_pct - 14.31).abs() < 1e-2); // -0.8569 -> +14.31%
        assert!(export_data.has_shap);
        assert_eq!(export_data.shap_contributions.len(), 2);
        assert_eq!(export_data.shap_contributions[0].feature, "qNet");
    }

    #[test]
    fn test_biomarker_change_pct_sign_handling() {
        let now = OffsetDateTime::now_utc();
        let job_id = Uuid::new_v4();
        // Test with control_raw present:
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!([1.2, 1.0, 1.0, -0.9, 1.0, 1.0, -1.0, 1.0, 1.0, 1.0, 1.0]),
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
            source: "pipeline".to_string(),
            job_id: Some(job_id),
            job_input_mode: None,
            job_request: None,
        };

        let sim_job = RawSimJobDbRow {
            id: job_id,
            status: "done".to_string(),
            input_mode: None,
            sim_params: None,
            ratios: None,
            sim_result: Some(json!({
                "control_metrics": {
                    "qNet": 0.5,       // positive -> sign = +1.0
                    "vrest": -85.0,    // negative -> sign = -1.0
                },
                "raw_metrics": {
                    "qNet": 0.6,
                    "vrest": -76.5,
                }
            })),
            explanation: None,
            sim_latency_ms: None,
            traces_evicted_at: None,
        };

        let data = normalize_export_data(pred, None, Some(sim_job));
        // qNet: ratio 1.2, ctrl 0.5 > 0 -> (1.2 - 1.0) * 100 = +20.0%
        assert!((data.biomarkers[0].change_pct - 20.0).abs() < 1e-4);
        // vrest: ratio -0.9, ctrl -85.0 < 0 -> (-0.9 - (-1.0)) * 100 = +10.0%
        assert!((data.biomarkers[3].change_pct - 10.0).abs() < 1e-4);
        // max_dv: ratio -1.0, ctrl missing -> falls back to name "max_dv" sign -1.0 -> (-1.0 - (-1.0)) * 100 = 0.0%
        assert!((data.biomarkers[6].change_pct - 0.0).abs() < 1e-4);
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
}
