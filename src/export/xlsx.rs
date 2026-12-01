use rust_xlsxwriter::{Format, FormatBorder, Workbook, Worksheet};

use crate::{
    error::AppError,
    export::{
        data::{ExportData, PER_DOSE_FLAG_NAMES},
        sanitizer::neutralize_formula,
    },
};

fn write_kv_str(
    ws: &mut Worksheet,
    row: &mut u32,
    k: &str,
    v: &str,
    key_fmt: &Format,
    fmt: Option<&Format>,
) -> Result<(), AppError> {
    ws.write_string_with_format(*row, 0, k, key_fmt)
        .map_err(|e| AppError::Other(e.into()))?;
    let clean = neutralize_formula(v);
    if let Some(f) = fmt {
        ws.write_string_with_format(*row, 1, &clean, f)
            .map_err(|e| AppError::Other(e.into()))?;
    } else {
        ws.write_string(*row, 1, &clean)
            .map_err(|e| AppError::Other(e.into()))?;
    }
    *row += 1;
    Ok(())
}

fn write_kv_num(
    ws: &mut Worksheet,
    row: &mut u32,
    k: &str,
    v: f64,
    key_fmt: &Format,
    num_fmt: &Format,
) -> Result<(), AppError> {
    ws.write_string_with_format(*row, 0, k, key_fmt)
        .map_err(|e| AppError::Other(e.into()))?;
    ws.write_number_with_format(*row, 1, v, num_fmt)
        .map_err(|e| AppError::Other(e.into()))?;
    *row += 1;
    Ok(())
}

pub fn generate_xlsx(data: &ExportData) -> Result<Vec<u8>, AppError> {
    let mut workbook = Workbook::new();

    // ------------------------------------------------------------------------
    // Formats
    // ------------------------------------------------------------------------
    let header_fmt = Format::new()
        .set_bold()
        .set_background_color("#F2F4F7")
        .set_border(FormatBorder::Thin)
        .set_border_color("#D0D5DD");

    let title_fmt = Format::new()
        .set_bold()
        .set_font_size(14.0)
        .set_font_color("#101828");

    let subtitle_fmt = Format::new()
        .set_italic()
        .set_font_size(9.0)
        .set_font_color("#475467");

    let key_fmt = Format::new().set_bold().set_font_color("#344054");

    let num_4dp_fmt = Format::new().set_num_format("0.0000");
    let pct_2dp_fmt = Format::new().set_num_format("0.00%");
    let int_fmt = Format::new().set_num_format("#,##0");

    let verdict_color = match data.verdict.to_lowercase().as_str() {
        "low" => "#16856F",
        "intermediate" => "#D98B1E",
        "high" => "#B8545C",
        _ => "#344054",
    };
    let verdict_fmt = Format::new()
        .set_bold()
        .set_font_size(12.0)
        .set_font_color(verdict_color);

    // ========================================================================
    // 1. Sheet: Summary
    // ========================================================================
    let summary_sheet = workbook.add_worksheet();
    summary_sheet
        .set_name("Summary")
        .map_err(|e| AppError::Other(e.into()))?;

    summary_sheet
        .set_column_width(0, 24)
        .map_err(|e| AppError::Other(e.into()))?;
    summary_sheet
        .set_column_width(1, 48)
        .map_err(|e| AppError::Other(e.into()))?;

    summary_sheet
        .write_string_with_format(0, 0, "Cardivex TdP Risk Report", &title_fmt)
        .map_err(|e| AppError::Other(e.into()))?;
    summary_sheet
        .write_string_with_format(
            1,
            0,
            "Confidential Clinical / Research Decision-Support Report",
            &subtitle_fmt,
        )
        .map_err(|e| AppError::Other(e.into()))?;

    let mut row: u32 = 3;

    write_kv_str(
        summary_sheet,
        &mut row,
        "Record ID (Prediction ID)",
        &data.prediction_id.to_string(),
        &key_fmt,
        None,
    )?;
    write_kv_str(
        summary_sheet,
        &mut row,
        "Timestamp (UTC)",
        &data.formatted_utc,
        &key_fmt,
        None,
    )?;
    write_kv_str(
        summary_sheet,
        &mut row,
        "Input Method",
        &data.input_method_label,
        &key_fmt,
        None,
    )?;

    if let Some(drug) = &data.drug_name {
        write_kv_str(
            summary_sheet,
            &mut row,
            "Compound / Drug Name",
            drug,
            &key_fmt,
            None,
        )?;
    }
    if let Some(lbl) = &data.input_method.mode_label {
        write_kv_str(
            summary_sheet,
            &mut row,
            "Pipeline Mode",
            lbl,
            &key_fmt,
            None,
        )?;
    }

    row += 1; // blank line
    summary_sheet
        .write_string_with_format(row, 0, "--- Model Prediction ---", &key_fmt)
        .map_err(|e| AppError::Other(e.into()))?;
    row += 1;

    write_kv_str(
        summary_sheet,
        &mut row,
        "Predicted Risk Tier",
        &data.verdict,
        &key_fmt,
        Some(&verdict_fmt),
    )?;
    write_kv_str(
        summary_sheet,
        &mut row,
        "Recommended Action",
        &data.recommended_action,
        &key_fmt,
        None,
    )?;

    let pred_set_str = if data.prediction_set.is_empty() {
        "Not recorded".to_string()
    } else {
        data.prediction_set.join(", ")
    };
    write_kv_str(
        summary_sheet,
        &mut row,
        "Conformal Prediction Set",
        &pred_set_str,
        &key_fmt,
        None,
    )?;

    let amb_str = match data.is_ambiguous {
        Some(true) => "Yes (Multiple classes)",
        Some(false) => "No (Single class)",
        None => "Not recorded",
    };
    write_kv_str(
        summary_sheet,
        &mut row,
        "Ambiguous Prediction",
        amb_str,
        &key_fmt,
        None,
    )?;

    let ood_str = match data.out_of_distribution {
        Some(true) => "Yes (Out of Distribution)",
        Some(false) => "No (Conforming)",
        None => "Not recorded",
    };
    write_kv_str(
        summary_sheet,
        &mut row,
        "Out-of-Distribution (OOD)",
        ood_str,
        &key_fmt,
        None,
    )?;

    if let Some(a) = data.alpha {
        write_kv_num(
            summary_sheet,
            &mut row,
            "Conformal Significance (Alpha)",
            a,
            &key_fmt,
            &pct_2dp_fmt,
        )?;
    } else {
        write_kv_str(
            summary_sheet,
            &mut row,
            "Conformal Significance (Alpha)",
            "Not recorded",
            &key_fmt,
            None,
        )?;
    }

    if let Some(q) = data.q_hat {
        write_kv_num(
            summary_sheet,
            &mut row,
            "Nonconformity Threshold (q_hat)",
            q,
            &key_fmt,
            &num_4dp_fmt,
        )?;
    } else {
        write_kv_str(
            summary_sheet,
            &mut row,
            "Nonconformity Threshold (q_hat)",
            "Not recorded",
            &key_fmt,
            None,
        )?;
    }

    if let Some(lat) = data.ml_latency_ms {
        write_kv_num(
            summary_sheet,
            &mut row,
            "ML Inference Duration (ms)",
            lat as f64,
            &key_fmt,
            &int_fmt,
        )?;
    }

    if data.is_pipeline {
        row += 1;
        summary_sheet
            .write_string_with_format(row, 0, "--- Simulation Parameters ---", &key_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
        row += 1;

        if let Some(cmax) = data.cmax_nM {
            write_kv_num(
                summary_sheet,
                &mut row,
                "Cmax (nM)",
                cmax,
                &key_fmt,
                &num_4dp_fmt,
            )?;
        }
        if let Some(mode) = &data.dose_mode {
            write_kv_str(
                summary_sheet,
                &mut row,
                "Dose Aggregation Mode",
                mode,
                &key_fmt,
                None,
            )?;
        }
        if let Some(eng) = &data.sim_engine_version {
            write_kv_str(
                summary_sheet,
                &mut row,
                "Simulation Engine Version",
                eng,
                &key_fmt,
                None,
            )?;
        }
        if let Some(s) = data.sim_elapsed_s {
            write_kv_num(
                summary_sheet,
                &mut row,
                "Simulation Solver Time (s)",
                s,
                &key_fmt,
                &num_4dp_fmt,
            )?;
        }
        if let Some(lat) = data.sim_latency_ms {
            write_kv_num(
                summary_sheet,
                &mut row,
                "Total Simulation Roundtrip (ms)",
                lat as f64,
                &key_fmt,
                &int_fmt,
            )?;
        }
    }

    row += 2;
    summary_sheet.write_string_with_format(
        row,
        0,
        "Disclaimer: Cardivex is a research decision-support tool. Not approved as a standalone diagnostic.",
        &subtitle_fmt,
    ).map_err(|e| AppError::Other(e.into()))?;
    row += 1;
    summary_sheet
        .write_string_with_format(
            row,
            0,
            "Model specification: 400-tree ensemble classifier (version not recorded).",
            &subtitle_fmt,
        )
        .map_err(|e| AppError::Other(e.into()))?;

    // ========================================================================
    // 2. Sheet: Biomarkers
    // ========================================================================
    let bio_sheet = workbook.add_worksheet();
    bio_sheet
        .set_name("Biomarkers")
        .map_err(|e| AppError::Other(e.into()))?;
    bio_sheet
        .set_freeze_panes(1, 0)
        .map_err(|e| AppError::Other(e.into()))?;

    bio_sheet
        .set_column_width(0, 16)
        .map_err(|e| AppError::Other(e.into()))?;
    bio_sheet
        .set_column_width(1, 18)
        .map_err(|e| AppError::Other(e.into()))?;
    bio_sheet
        .set_column_width(2, 20)
        .map_err(|e| AppError::Other(e.into()))?;
    bio_sheet
        .set_column_width(3, 20)
        .map_err(|e| AppError::Other(e.into()))?;
    bio_sheet
        .set_column_width(4, 20)
        .map_err(|e| AppError::Other(e.into()))?;

    // Raw control/test values only exist for Full Pipeline runs (from the simulator).
    let show_raw_cols = data.is_pipeline;
    let bio_headers: &[&str] = if show_raw_cols {
        &[
            "Biomarker Name",
            "Ratio to Control",
            "Delta vs Control (%)",
            "Control Metric (Raw)",
            "Test Metric (Raw)",
        ]
    } else {
        &["Biomarker Name", "Ratio to Control", "Delta vs Control (%)"]
    };
    for (c, h) in bio_headers.iter().enumerate() {
        bio_sheet
            .write_string_with_format(0, c as u16, *h, &header_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
    }

    for (idx, b) in data.biomarkers.iter().enumerate() {
        let r = (idx + 1) as u32;
        bio_sheet
            .write_string(r, 0, neutralize_formula(&b.name))
            .map_err(|e| AppError::Other(e.into()))?;
        bio_sheet
            .write_number_with_format(r, 1, b.ratio, &num_4dp_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
        bio_sheet
            .write_number_with_format(r, 2, b.change_pct / 100.0, &pct_2dp_fmt)
            .map_err(|e| AppError::Other(e.into()))?;

        if !show_raw_cols {
            continue;
        }

        if let Some(ctrl) = b.control_val {
            bio_sheet
                .write_number_with_format(r, 3, ctrl, &num_4dp_fmt)
                .map_err(|e| AppError::Other(e.into()))?;
        } else {
            bio_sheet
                .write_string(r, 3, "Not recorded")
                .map_err(|e| AppError::Other(e.into()))?;
        }

        if let Some(raw) = b.raw_val {
            bio_sheet
                .write_number_with_format(r, 4, raw, &num_4dp_fmt)
                .map_err(|e| AppError::Other(e.into()))?;
        } else {
            bio_sheet
                .write_string(r, 4, "Not recorded")
                .map_err(|e| AppError::Other(e.into()))?;
        }
    }

    let note_row = (data.biomarkers.len() + 2) as u32;
    bio_sheet
        .write_string_with_format(
            note_row,
            0,
            "Change is in magnitude relative to the drug-free control; unchanged ratio = 1.0, or -1.0 for vrest and max_dv.",
            &subtitle_fmt,
        )
        .map_err(|e| AppError::Other(e.into()))?;

    // ========================================================================
    // 3. Sheet: Votes
    // ========================================================================
    let votes_sheet = workbook.add_worksheet();
    votes_sheet
        .set_name("Votes")
        .map_err(|e| AppError::Other(e.into()))?;
    votes_sheet
        .set_freeze_panes(1, 0)
        .map_err(|e| AppError::Other(e.into()))?;

    votes_sheet
        .set_column_width(0, 18)
        .map_err(|e| AppError::Other(e.into()))?;
    votes_sheet
        .set_column_width(1, 20)
        .map_err(|e| AppError::Other(e.into()))?;
    votes_sheet
        .set_column_width(2, 22)
        .map_err(|e| AppError::Other(e.into()))?;
    votes_sheet
        .set_column_width(3, 40)
        .map_err(|e| AppError::Other(e.into()))?;

    let vote_headers = [
        "Risk Class",
        "Class Probability",
        "Derived Tree Votes",
        "Calculation Basis",
    ];
    for (c, h) in vote_headers.iter().enumerate() {
        votes_sheet
            .write_string_with_format(0, c as u16, *h, &header_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
    }

    for (idx, v) in data.votes.iter().enumerate() {
        let r = (idx + 1) as u32;
        votes_sheet
            .write_string(r, 0, neutralize_formula(&v.label))
            .map_err(|e| AppError::Other(e.into()))?;
        votes_sheet
            .write_number_with_format(r, 1, v.confidence, &pct_2dp_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
        votes_sheet
            .write_number_with_format(r, 2, v.tree_votes as f64, &int_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
        votes_sheet
            .write_string(r, 3, "round(confidence * 400 trees)")
            .map_err(|e| AppError::Other(e.into()))?;
    }

    // ========================================================================
    // 4. Sheet: SHAP
    // ========================================================================
    let shap_sheet = workbook.add_worksheet();
    shap_sheet
        .set_name("SHAP")
        .map_err(|e| AppError::Other(e.into()))?;
    shap_sheet
        .set_freeze_panes(1, 0)
        .map_err(|e| AppError::Other(e.into()))?;

    shap_sheet
        .set_column_width(0, 18)
        .map_err(|e| AppError::Other(e.into()))?;
    shap_sheet
        .set_column_width(1, 24)
        .map_err(|e| AppError::Other(e.into()))?;
    shap_sheet
        .set_column_width(2, 24)
        .map_err(|e| AppError::Other(e.into()))?;

    let tier_word = match data.verdict.as_str() {
        "Low" | "Intermediate" | "High" => data.verdict.as_str(),
        _ => "predicted tier",
    };
    let shap_headers = [
        "Biomarker Feature",
        "SHAP Contribution Value",
        "Direction (vs predicted tier)",
    ];
    for (c, h) in shap_headers.iter().enumerate() {
        shap_sheet
            .write_string_with_format(0, c as u16, *h, &header_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
    }

    if data.has_shap {
        for (idx, s) in data.shap_contributions.iter().enumerate() {
            let r = (idx + 1) as u32;
            shap_sheet
                .write_string(r, 0, neutralize_formula(&s.feature))
                .map_err(|e| AppError::Other(e.into()))?;
            shap_sheet
                .write_number_with_format(r, 1, s.value, &num_4dp_fmt)
                .map_err(|e| AppError::Other(e.into()))?;

            // SHAP explains the predicted class, not "risk" in general.
            let dir = if s.value > 0.0 {
                format!("Toward {} (+)", tier_word)
            } else if s.value < 0.0 {
                format!("Away from {} (-)", tier_word)
            } else {
                "Neutral (0.0)".to_string()
            };
            shap_sheet
                .write_string(r, 2, &dir)
                .map_err(|e| AppError::Other(e.into()))?;
        }

        let base_row = (data.shap_contributions.len() + 2) as u32;
        shap_sheet
            .write_string_with_format(base_row, 0, "Base Value (Expected Output):", &key_fmt)
            .map_err(|e| AppError::Other(e.into()))?;
        if let Some(bv) = data.base_value {
            shap_sheet
                .write_number_with_format(base_row, 1, bv, &num_4dp_fmt)
                .map_err(|e| AppError::Other(e.into()))?;
        } else {
            shap_sheet
                .write_string(base_row, 1, "Not recorded")
                .map_err(|e| AppError::Other(e.into()))?;
        }
    } else {
        shap_sheet
            .write_string(
                1,
                0,
                "SHAP feature contributions were not generated for this run.",
            )
            .map_err(|e| AppError::Other(e.into()))?;
    }

    // ========================================================================
    // 5. Sheet: Simulation (Pipeline Only)
    // ========================================================================
    if data.is_pipeline {
        let sim_sheet = workbook.add_worksheet();
        sim_sheet
            .set_name("Simulation")
            .map_err(|e| AppError::Other(e.into()))?;
        sim_sheet
            .set_freeze_panes(1, 0)
            .map_err(|e| AppError::Other(e.into()))?;

        sim_sheet
            .set_column_width(0, 16)
            .map_err(|e| AppError::Other(e.into()))?;
        sim_sheet
            .set_column_width(1, 18)
            .map_err(|e| AppError::Other(e.into()))?;
        sim_sheet
            .set_column_width(2, 20)
            .map_err(|e| AppError::Other(e.into()))?;
        sim_sheet
            .set_column_width(3, 20)
            .map_err(|e| AppError::Other(e.into()))?;

        // Columns E..G hold the per-dose simulation flags (integer counts), repeated on
        // every metric row of that dose so the sheet stays in tidy long format.
        for c in 4..(4 + PER_DOSE_FLAG_NAMES.len() as u16) {
            sim_sheet
                .set_column_width(c, 12)
                .map_err(|e| AppError::Other(e.into()))?;
        }

        let sim_headers = [
            "Dose Multiplier",
            "Concentration (nM)",
            "Metric Name",
            "Metric Value (Raw)",
        ];
        for (c, h) in sim_headers
            .iter()
            .chain(PER_DOSE_FLAG_NAMES.iter())
            .enumerate()
        {
            sim_sheet
                .write_string_with_format(0, c as u16, *h, &header_fmt)
                .map_err(|e| AppError::Other(e.into()))?;
        }

        let mut sim_row: u32 = 1;
        for pd in &data.per_dose {
            for m in &pd.metrics {
                sim_sheet
                    .write_string(sim_row, 0, neutralize_formula(&pd.dose_label))
                    .map_err(|e| AppError::Other(e.into()))?;
                if let Some(c) = pd.conc_nM {
                    sim_sheet
                        .write_number_with_format(sim_row, 1, c, &num_4dp_fmt)
                        .map_err(|e| AppError::Other(e.into()))?;
                } else {
                    sim_sheet
                        .write_string(sim_row, 1, "Not recorded")
                        .map_err(|e| AppError::Other(e.into()))?;
                }
                sim_sheet
                    .write_string(sim_row, 2, neutralize_formula(&m.0))
                    .map_err(|e| AppError::Other(e.into()))?;
                sim_sheet
                    .write_number(sim_row, 3, m.1)
                    .map_err(|e| AppError::Other(e.into()))?;
                for (fi, flag_name) in PER_DOSE_FLAG_NAMES.iter().enumerate() {
                    let col = 4 + fi as u16;
                    match pd.flags.iter().find(|(n, _)| n == flag_name) {
                        Some((_, count)) => sim_sheet
                            .write_number_with_format(sim_row, col, *count as f64, &int_fmt)
                            .map_err(|e| AppError::Other(e.into()))?,
                        None => sim_sheet
                            .write_string(sim_row, col, "Not recorded")
                            .map_err(|e| AppError::Other(e.into()))?,
                    };
                }
                sim_row += 1;
            }
        }
    }

    // Save directly to memory buffer (no temporary files)
    let buffer = workbook
        .save_to_buffer()
        .map_err(|e| AppError::Other(e.into()))?;
    Ok(buffer)
}
