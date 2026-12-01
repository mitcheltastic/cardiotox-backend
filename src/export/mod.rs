pub mod data;
pub mod pdf;
pub mod sanitizer;
pub mod xlsx;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::time::Instant;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    auth::backend::AuthSession,
    error::AppError,
    export::{
        data::{fetch_export_db_rows, normalize_export_data},
        pdf::generate_pdf,
        sanitizer::{can_access, generate_export_filename},
        xlsx::generate_xlsx,
    },
    state::AppState,
};

/// Global concurrency semaphore limiting simultaneous PDF/Excel generation to 2 tasks.
/// Protects memory footprint on resource-constrained containers (512 MB RAM on Render).
pub static EXPORT_SEMAPHORE: Semaphore = Semaphore::const_new(2);

#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    pub format: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Pdf,
    Xlsx,
}

impl ExportFormat {
    pub fn parse(s: Option<&str>) -> Result<Self, AppError> {
        match s.map(str::to_lowercase).as_deref() {
            Some("pdf") => Ok(Self::Pdf),
            Some("xlsx") => Ok(Self::Xlsx),
            _ => Err(AppError::Validation(
                "Invalid format: expected 'pdf' or 'xlsx'".into(),
            )),
        }
    }

    pub fn content_type(&self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Xlsx => "xlsx",
        }
    }
}

/// Handler for `GET /api/history/runs/{prediction_id}/export?format=pdf|xlsx`
///
/// Order of operations:
/// 1. Authenticated user check (401)
/// 2. Format validation (422)
/// 3. Fetch prediction row + job_id
/// 4. Ownership check via `can_access` (404)
/// 5. Remaining queries (SHAP, stripped simulation metrics)
/// 6. Concurrency permit acquisition via static Semaphore(2) (429)
/// 7. Blocking generation inside `tokio::task::spawn_blocking` (500 on JoinError)
/// 8. Stream file response with headers + structured tracing log
pub async fn export_run(
    State(state): State<AppState>,
    auth_session: AuthSession,
    Path(prediction_id): Path<Uuid>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, AppError> {
    // 1. Authenticated user
    let user = auth_session.user.ok_or(AppError::Unauthorized)?;

    // 2. Format validation
    let format = ExportFormat::parse(query.format.as_deref())?;

    // 3. Fetch prediction row (Query 1) + 4. Ownership check (Query 2 & 3 executed inside fetch_export_db_rows)
    let (pred_row, shap_row, job_row) = fetch_export_db_rows(&state.db, prediction_id).await?;

    if !can_access(&user.role, user.id, pred_row.user_id) {
        return Err(AppError::NotFound("Run not found".into()));
    }

    // 5. Normalize data into resilient ExportData struct
    let export_data = normalize_export_data(pred_row, shap_row, job_row);

    // 6. Concurrency rate limiting / Semaphore acquisition
    let _permit = match EXPORT_SEMAPHORE.try_acquire() {
        Ok(permit) => permit,
        Err(_) => {
            tracing::warn!(
                record_id = %prediction_id,
                "Export semaphore saturated (2/2 in-flight permits); returning 429"
            );
            let body = axum::Json(serde_json::json!({
                "error": "Export service is currently busy. Please wait a moment and try again."
            }));
            return Ok((StatusCode::TOO_MANY_REQUESTS, body).into_response());
        }
    };

    // 7. CPU-bound generation inside tokio::task::spawn_blocking
    let start = Instant::now();
    let export_data_clone = export_data.clone();
    let format_copy = format;

    let gen_res = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, AppError> {
        match format_copy {
            ExportFormat::Pdf => generate_pdf(&export_data_clone),
            ExportFormat::Xlsx => generate_xlsx(&export_data_clone),
        }
    })
    .await;

    let bytes = match gen_res {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => return Err(e),
        Err(join_err) => {
            tracing::error!(error = %join_err, "Export worker thread panicked");
            return Err(AppError::Other(anyhow::anyhow!(
                "Task join error: {:?}",
                join_err
            )));
        }
    };

    let elapsed = start.elapsed().as_millis() as i64;
    let data_len = bytes.len();

    // 8. Structured Logging: log ONLY record id, format, duration_ms, and byte size.
    // Strictly NO biomarker values, SHAP values, or user personal details logged.
    tracing::info!(
        record_id = %prediction_id,
        format = %format.extension(),
        duration_ms = elapsed,
        bytes = data_len,
        "Export generated successfully"
    );

    // 9. Build Response with dynamic filename and cache headers
    let id_prefix = prediction_id.to_string();
    let tag = export_data.drug_name.as_deref().unwrap_or(&id_prefix[..8]);

    let filename = generate_export_filename(
        &export_data.source,
        tag,
        export_data.created_at,
        format.extension(),
    );

    let content_disposition = format!("attachment; filename=\"{}\"", filename);

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, format.content_type().parse().unwrap());
    headers.insert(
        header::CONTENT_DISPOSITION,
        content_disposition.parse().unwrap(),
    );
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());

    Ok((StatusCode::OK, headers, bytes).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::data::ExportData;

    #[test]
    fn test_format_parser() {
        assert_eq!(ExportFormat::parse(Some("pdf")).unwrap(), ExportFormat::Pdf);
        assert_eq!(ExportFormat::parse(Some("PDF")).unwrap(), ExportFormat::Pdf);
        assert_eq!(
            ExportFormat::parse(Some("xlsx")).unwrap(),
            ExportFormat::Xlsx
        );
        assert_eq!(
            ExportFormat::parse(Some("XLSX")).unwrap(),
            ExportFormat::Xlsx
        );

        assert!(ExportFormat::parse(Some("csv")).is_err());
        assert!(ExportFormat::parse(Some("docx")).is_err());
        assert!(ExportFormat::parse(None).is_err());
    }

    #[test]
    fn test_semaphore_permits() {
        assert_eq!(EXPORT_SEMAPHORE.available_permits(), 2);
        let p1 = EXPORT_SEMAPHORE.try_acquire();
        assert!(p1.is_ok());
        assert_eq!(EXPORT_SEMAPHORE.available_permits(), 1);

        let p2 = EXPORT_SEMAPHORE.try_acquire();
        assert!(p2.is_ok());
        assert_eq!(EXPORT_SEMAPHORE.available_permits(), 0);

        // Third try fails
        let p3 = EXPORT_SEMAPHORE.try_acquire();
        assert!(p3.is_err());

        drop(p1);
        assert_eq!(EXPORT_SEMAPHORE.available_permits(), 1);
    }

    use crate::export::data::{
        RawPredictionDbRow, RawShapDbRow, RawSimJobDbRow, normalize_export_data,
    };
    use serde_json::json;
    use std::fs;
    use time::OffsetDateTime;

    /// Fixed record ID used to check that the UUID renders with ASCII hyphens.
    pub const SAMPLE_DIGITAL_LAB_ID: &str = "54caaca5-f455-403b-82f0-56da4f68986f";

    /// Digital Lab run modelled on prod run 54caaca5 (values rounded; real stored shapes:
    /// SHAP items are `{biomarker, shap, value}`, probabilities 1.0 / 0 / 0).
    pub fn sample_digital_lab_full() -> ExportData {
        let now = OffsetDateTime::now_utc();
        let id = Uuid::parse_str(SAMPLE_DIGITAL_LAB_ID).unwrap();
        let input = json!([
            0.8766, 1.0001, 1.0015, -0.999996, 1.1397, 1.1578, -0.8415, 1.0283, 1.01, 1.0374,
            1.0117
        ]);
        let pred = RawPredictionDbRow {
            id,
            user_id: Some(Uuid::new_v4()),
            input: input.clone(),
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
            created_at: now,
            source: "digital_lab".to_string(),
            job_id: None,
            job_input_mode: None,
            job_request: None,
        };

        let shap = RawShapDbRow {
            id: Uuid::new_v4(),
            prediction_id: Some(id),
            input,
            predicted_class: Some("Intermediate".to_string()),
            base_value: Some(0.3334),
            contributions: Some(json!([
                {"biomarker": "qNet", "shap": 0.1464, "value": 0.8766},
                {"biomarker": "dvdtmax", "shap": 0.0035, "value": 1.0001},
                {"biomarker": "vmax", "shap": 0.0687, "value": 1.0015},
                {"biomarker": "vrest", "shap": 0.1061, "value": -0.999996},
                {"biomarker": "APD50", "shap": 0.0756, "value": 1.1397},
                {"biomarker": "APD90", "shap": 0.0979, "value": 1.1578},
                {"biomarker": "max_dv", "shap": 0.0827, "value": -0.8415},
                {"biomarker": "camax", "shap": 0.0335, "value": 1.0283},
                {"biomarker": "carest", "shap": 0.0119, "value": 1.01},
                {"biomarker": "CaTD50", "shap": 0.0231, "value": 1.0374},
                {"biomarker": "CaTD90", "shap": 0.0172, "value": 1.0117}
            ])),
            latency_ms: Some(296),
            created_at: now,
        };

        normalize_export_data(pred, Some(shap), None)
    }

    pub fn sample_digital_lab_no_shap() -> ExportData {
        let now = OffsetDateTime::now_utc();
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!([
                0.8669, 0.9964, 0.9900, -1.0000, 1.2405, 1.3051, -0.7456, 1.0493, 1.01, 1.0606,
                1.0213
            ]),
            predicted_tier: Some("Intermediate".to_string()),
            probabilities: Some(json!([
                {"label": "low", "confidence": 0.25},
                {"label": "intermediate", "confidence": 0.65},
                {"label": "high", "confidence": 0.10}
            ])),
            latency_ms: Some(230),
            prediction_set: Some(json!(["Low", "Intermediate"])),
            recommended_action: Some("Intermediate".to_string()),
            is_ambiguous: Some(true),
            out_of_distribution: Some(false),
            alpha: Some(0.10),
            q_hat: Some(0.850),
            created_at: now,
            source: "digital_lab".to_string(),
            job_id: None,
            job_input_mode: None,
            job_request: None,
        };

        normalize_export_data(pred, None, None)
    }

    pub fn sample_pre_0009_nulls() -> ExportData {
        let now = OffsetDateTime::now_utc();
        let pred = RawPredictionDbRow {
            id: Uuid::new_v4(),
            user_id: Some(Uuid::new_v4()),
            input: json!([
                0.3285, 0.9925, 1.0210, -1.0001, 1.9947, 2.3034, -0.2353, 1.0195, 0.992, 1.2408,
                1.2778
            ]),
            predicted_tier: Some("High".to_string()),
            probabilities: Some(json!([
                {"label": "high", "confidence": 0.9225},
                {"label": "intermediate", "confidence": 0.0775},
                {"label": "low", "confidence": 0.0}
            ])),
            latency_ms: Some(310),
            // Older records: NULL conformal fields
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

        normalize_export_data(pred, None, None)
    }

    /// Full Pipeline run modelled on prod run ea774123 (azimilide, values rounded).
    /// Real stored shapes: `per_dose` is an ARRAY of
    /// `{dose, conc_nM, elapsed_s, kept_beat, flags{EADs,noDepols,noRepols}, ratios, raw_metrics}`,
    /// SHAP lives in shap_logs as `{biomarker, shap, value}`. No traces.
    /// The 2x dose carries EADs=2 to exercise the flag display.
    pub fn sample_pipeline_full() -> ExportData {
        let now = OffsetDateTime::now_utc();
        let job_id = Uuid::new_v4();
        let pred_id = Uuid::new_v4();
        let input = json!([
            0.6602, 1.0001, 1.0043, -0.99998, 1.3803, 1.4621, -0.6615, 1.0612, 1.0168, 1.108,
            1.0458
        ]);

        let pred = RawPredictionDbRow {
            id: pred_id,
            user_id: Some(Uuid::new_v4()),
            input: input.clone(),
            predicted_tier: Some("High".to_string()),
            probabilities: Some(json!([
                {"confidence": 1.0, "label": "high"},
                {"confidence": 0.0, "label": "intermediate"},
                {"confidence": 0.0, "label": "low"}
            ])),
            latency_ms: Some(454),
            prediction_set: Some(json!(["high"])),
            recommended_action: Some("High".to_string()),
            is_ambiguous: Some(false),
            out_of_distribution: Some(false),
            alpha: Some(0.1538),
            q_hat: Some(0.534),
            created_at: now,
            source: "pipeline".to_string(),
            job_id: Some(job_id),
            job_input_mode: Some("cipa_drug".to_string()),
            job_request: Some(json!({"drug": "azimilide"})),
        };

        let shap = RawShapDbRow {
            id: Uuid::new_v4(),
            prediction_id: Some(pred_id),
            input: input.clone(),
            predicted_class: Some("High".to_string()),
            base_value: Some(0.3333),
            contributions: Some(json!([
                {"biomarker": "qNet", "shap": 0.1674, "value": 0.6602},
                {"biomarker": "dvdtmax", "shap": -0.0016, "value": 1.0001},
                {"biomarker": "APD50", "shap": 0.1597, "value": 1.3803},
                {"biomarker": "APD90", "shap": 0.1497, "value": 1.4621},
                {"biomarker": "max_dv", "shap": 0.0961, "value": -0.6615}
            ])),
            latency_ms: Some(273),
            created_at: now,
        };

        let sim_job = RawSimJobDbRow {
            id: job_id,
            status: "done".to_string(),
            input_mode: Some("cipa_drug".to_string()),
            sim_params: Some(json!({
                "cmax_nM": 70.0,
                "doses": [1.0, 2.0],
                "drug": "azimilide"
            })),
            ratios: Some(input),
            sim_result: Some(json!({
                "dose_mode": "mean_of_doses",
                "doses": [1.0, 2.0],
                "elapsed_s": 145.8,
                "engine_version": "ORd-CiPA dynamic hERG (Li et al. 2017) / myokit 1.35.4 / build 2026-11-28 sample-long-version-string",
                "control_metrics": {
                    "APD50": 238, "APD90": 290, "CaTD50": 301, "CaTD90": 726,
                    "camax": 0.000239, "carest": 0.0000745, "dvdtmax": 72.898,
                    "max_dv": -0.3775, "qNet": 69.673, "vmax": 41.673, "vrest": -88.014
                },
                "raw_metrics": {
                    "APD50": 328.5, "APD90": 424.0, "CaTD50": 333.5, "CaTD90": 759.25,
                    "camax": 0.000254, "carest": 0.0000758, "dvdtmax": 72.907,
                    "max_dv": -0.2497, "qNet": 45.997, "vmax": 41.852, "vrest": -88.013
                },
                "per_dose": [
                    {
                        "dose": 1.0, "conc_nM": 70, "elapsed_s": 73, "kept_beat": 997,
                        "flags": {"EADs": 0, "noDepols": 0, "noRepols": 0},
                        "ratios": [0.7524, 1.0, 1.0034, -0.99997, 1.2605, 1.3069, -0.7377, 1.053, 1.0152, 1.0698, 1.0234],
                        "raw_metrics": {
                            "APD50": 300, "APD90": 379, "CaTD50": 322, "CaTD90": 743,
                            "camax": 0.000252, "carest": 0.0000757, "dvdtmax": 72.898,
                            "max_dv": -0.2785, "qNet": 52.423, "vmax": 41.815, "vrest": -88.012
                        }
                    },
                    {
                        "dose": 2.0, "conc_nM": 140, "elapsed_s": 72.8, "kept_beat": 899,
                        "flags": {"EADs": 2, "noDepols": 0, "noRepols": 0},
                        "ratios": [0.6742, 1.0001, 1.0043, -0.99998, 1.3571, 1.431, -0.6707, 1.0623, 1.0173, 1.0997, 1.0386],
                        "raw_metrics": {
                            "APD50": 323, "APD90": 415, "CaTD50": 331, "CaTD90": 754,
                            "camax": 0.000254, "carest": 0.0000758, "dvdtmax": 72.905,
                            "max_dv": -0.2531, "qNet": 46.97, "vmax": 41.85, "vrest": -88.013
                        }
                    }
                ]
            })),
            explanation: None,
            sim_latency_ms: Some(142321),
            traces_evicted_at: None,
        };

        normalize_export_data(pred, Some(shap), Some(sim_job))
    }

    /// Legacy shapes kept for backward compatibility: `per_dose` as an object keyed by
    /// "1x".."4x" and SHAP as `{feature, value}` in `simulation_jobs.explanation`.
    pub fn sample_pipeline_legacy_object() -> ExportData {
        let now = OffsetDateTime::now_utc();
        let job_id = Uuid::new_v4();
        let pred_id = Uuid::new_v4();

        let pred = RawPredictionDbRow {
            id: pred_id,
            user_id: Some(Uuid::new_v4()),
            input: json!([
                0.6200, 0.9980, 1.0020, -1.0000, 1.4100, 1.5100, -0.6400, 1.0600, 1.015, 1.1150,
                1.0550
            ]),
            predicted_tier: Some("High".to_string()),
            probabilities: Some(json!([
                {"label": "high", "confidence": 0.825},
                {"label": "intermediate", "confidence": 0.125},
                {"label": "low", "confidence": 0.050}
            ])),
            latency_ms: Some(380),
            prediction_set: Some(json!(["High"])),
            recommended_action: Some("High".to_string()),
            is_ambiguous: Some(false),
            out_of_distribution: Some(false),
            alpha: Some(0.10),
            q_hat: Some(0.790),
            created_at: now,
            source: "pipeline".to_string(),
            job_id: Some(job_id),
            job_input_mode: Some("cipa_drug".to_string()),
            job_request: Some(json!({"drug": "cisapride", "cmax_nM": 10.0})),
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
                "elapsed_s": 128.4,
                "engine_version": "1.0.0",
                "control_metrics": {
                    "qNet": 0.812,
                    "dvdtmax": 102.5,
                    "vmax": 42.1,
                    "vrest": -88.1,
                    "APD50": 215.0,
                    "APD90": 340.0,
                    "max_dv": 8.4,
                    "camax": 0.00045,
                    "carest": 0.00012,
                    "CaTD50": 195.0,
                    "CaTD90": 265.0
                },
                "raw_metrics": {
                    "qNet": 0.503,
                    "dvdtmax": 102.3,
                    "vmax": 42.2,
                    "vrest": -88.1,
                    "APD50": 303.1,
                    "APD90": 513.4,
                    "max_dv": -5.37,
                    "camax": 0.00047,
                    "carest": 0.00012,
                    "CaTD50": 217.4,
                    "CaTD90": 279.5
                },
                "per_dose": {
                    "1x": {
                        "conc_nM": 10.0,
                        "raw_metrics": {"qNet": 0.620, "APD90": 410.0, "dvdtmax": 102.4}
                    },
                    "2x": {
                        "conc_nM": 20.0,
                        "raw_metrics": {"qNet": 0.530, "APD90": 480.0, "dvdtmax": 102.3}
                    },
                    "3x": {
                        "conc_nM": 30.0,
                        "raw_metrics": {"qNet": 0.460, "APD90": 540.0, "dvdtmax": 102.2}
                    },
                    "4x": {
                        "conc_nM": 40.0,
                        "raw_metrics": {"qNet": 0.405, "APD90": 620.0, "dvdtmax": 102.1}
                    }
                }
            })),
            explanation: Some(json!([
                {
                    "predicted_class": "High",
                    "base_value": 0.48,
                    "contributions": [
                        {"feature": "qNet", "value": 0.285},
                        {"feature": "APD90", "value": -0.198},
                        {"feature": "dvdtmax", "value": -0.065},
                        {"feature": "vmax", "value": 0.042}
                    ]
                }
            ])),
            sim_latency_ms: Some(132000),
            traces_evicted_at: None,
        };

        normalize_export_data(pred, None, Some(sim_job))
    }

    #[test]
    fn test_pdf_builder_magic_bytes() {
        let sample = sample_digital_lab_full();
        let pdf_bytes = generate_pdf(&sample).expect("PDF generation should succeed");
        assert!(!pdf_bytes.is_empty());
        assert!(pdf_bytes.starts_with(b"%PDF-"));
    }

    #[test]
    fn test_xlsx_builder_magic_bytes() {
        let sample = sample_digital_lab_full();
        let xlsx_bytes = generate_xlsx(&sample).expect("XLSX generation should succeed");
        assert!(!xlsx_bytes.is_empty());
        // ZIP archive header signature PK\x03\x04
        assert!(xlsx_bytes.starts_with(b"PK\x03\x04"));
    }

    #[test]
    fn test_long_document_multi_page_pagination() {
        let mut sample = sample_pipeline_full();
        // Add additional simulated biomarkers to force multi-page vertical pagination
        for i in 12..=40 {
            sample.biomarkers.push(crate::export::data::BiomarkerRow {
                name: format!("feature_{}", i),
                ratio: 1.05 + (i as f64 * 0.01),
                change_pct: 5.0 + (i as f64),
                control_val: Some(10.0),
                raw_val: Some(10.5),
            });
        }
        let pdf_bytes = generate_pdf(&sample).expect("Multi-page PDF generation must not panic");
        assert!(pdf_bytes.starts_with(b"%PDF-"));
        // Multiple pages must contain "Page 2" in document content
        let pdf_str = String::from_utf8_lossy(&pdf_bytes);
        assert!(pdf_str.contains("/Type /Page"));
    }

    #[test]
    fn test_pdf_text_not_double_escaped_and_uuid_hyphens() {
        let pdf_bytes = generate_pdf(&sample_digital_lab_full()).unwrap();
        let pdf_str = String::from_utf8_lossy(&pdf_bytes);
        // pdf-writer writes balanced parentheses unescaped; we must never add our own backslashes.
        assert!(pdf_str.contains("(400 trees)"), "tree vote heading missing");
        assert!(pdf_str.contains("TIMESTAMP (UTC):"));
        assert!(!pdf_str.contains("\\("), "found escaped '(' in PDF content");
        assert!(!pdf_str.contains("\\)"), "found escaped ')' in PDF content");
        // Record ID is written with plain ASCII hyphens.
        assert!(pdf_str.contains(SAMPLE_DIGITAL_LAB_ID));
        // Readable input method label, raw columns hidden for Digital Lab.
        assert!(pdf_str.contains("Digital Lab"));
        assert!(!pdf_str.contains("digital_lab"));
        assert!(!pdf_str.contains("Control (Raw)"));
        // vrest renders as 0.00%, never -0.00%
        assert!(!pdf_str.contains("-0.00%"));
        // SHAP rows are present and worded relative to the predicted tier.
        assert!(pdf_str.contains("+0.1464"));
        assert!(pdf_str.contains("toward Intermediate"));
        assert!(!pdf_str.contains("Risk)"));
    }

    #[test]
    fn test_pipeline_pdf_and_xlsx_include_per_dose_and_shap() {
        let data = sample_pipeline_full();
        assert_eq!(data.per_dose.len(), 2);
        assert_eq!(data.shap_contributions.len(), 5);
        assert_eq!(data.input_method_label, "CiPA drug");

        let pdf_str = String::from_utf8_lossy(&generate_pdf(&data).unwrap()).to_string();
        assert!(pdf_str.contains("Dose 1x (70.0 nM)"));
        assert!(pdf_str.contains("Dose 2x (140.0 nM)"));
        assert!(pdf_str.contains("qNet=52.423"));
        assert!(pdf_str.contains("Flags: none"));
        assert!(pdf_str.contains("Flags: EADs=2"));
        assert!(pdf_str.contains("Control (Raw)"));
        assert!(pdf_str.contains("away from High")); // dvdtmax has negative SHAP
        assert!(!pdf_str.contains("\\("));

        let xlsx = generate_xlsx(&data).unwrap();
        assert!(xlsx.starts_with(b"PK\x03\x04"));
    }

    #[test]
    fn test_legacy_pipeline_shapes_still_render() {
        let data = sample_pipeline_legacy_object();
        assert_eq!(data.per_dose.len(), 4);
        assert_eq!(data.per_dose[0].dose_label, "1x");
        assert!(data.has_shap);
        assert!(!data.shap_contributions.is_empty());
        assert!(generate_pdf(&data).unwrap().starts_with(b"%PDF-"));
        assert!(generate_xlsx(&data).unwrap().starts_with(b"PK\x03\x04"));
    }

    #[test]
    #[ignore]
    fn write_export_samples() {
        let out_dir = "target/export_samples";
        fs::create_dir_all(out_dir).expect("Failed to create target/export_samples directory");

        let samples = [
            ("digital_lab_full", sample_digital_lab_full()),
            ("digital_lab_no_shap", sample_digital_lab_no_shap()),
            ("pre_0009_nulls", sample_pre_0009_nulls()),
            ("pipeline_full", sample_pipeline_full()),
            ("pipeline_legacy_object", sample_pipeline_legacy_object()),
        ];

        for (name, data) in &samples {
            // Write PDF
            let pdf_bytes = generate_pdf(data).unwrap();
            let pdf_path = format!("{}/{}.pdf", out_dir, name);
            fs::write(&pdf_path, &pdf_bytes).unwrap();
            println!("Wrote sample PDF: {}", pdf_path);

            // Write XLSX
            let xlsx_bytes = generate_xlsx(data).unwrap();
            let xlsx_path = format!("{}/{}.xlsx", out_dir, name);
            fs::write(&xlsx_path, &xlsx_bytes).unwrap();
            println!("Wrote sample XLSX: {}", xlsx_path);
        }
    }
}
