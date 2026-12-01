use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str};

use crate::{
    error::AppError,
    export::{data::ExportData, sanitizer::sanitize_latin1},
};

// ----------------------------------------------------------------------------
// A4 Page & Layout Constants (Points: 1/72 inch)
// ----------------------------------------------------------------------------
pub const PAGE_WIDTH: f32 = 595.28;
pub const PAGE_HEIGHT: f32 = 841.89;
pub const MARGIN_LEFT: f32 = 40.0;
pub const MARGIN_RIGHT: f32 = 40.0;
pub const MARGIN_TOP: f32 = 40.0;
pub const MARGIN_BOTTOM: f32 = 45.0;
pub const CONTENT_WIDTH: f32 = PAGE_WIDTH - MARGIN_LEFT - MARGIN_RIGHT; // 515.28 pt

// App Theme Color Tokens
pub const COLOR_LOW: (f32, f32, f32) = (22.0 / 255.0, 133.0 / 255.0, 111.0 / 255.0); // #16856F
pub const COLOR_INTER: (f32, f32, f32) = (217.0 / 255.0, 139.0 / 255.0, 30.0 / 255.0); // #D98B1E
pub const COLOR_HIGH: (f32, f32, f32) = (184.0 / 255.0, 84.0 / 255.0, 92.0 / 255.0); // #B8545C
pub const COLOR_SHAP_NEG: (f32, f32, f32) = (74.0 / 255.0, 68.0 / 255.0, 66.0 / 255.0); // #4A4442
pub const COLOR_DARK_TEXT: (f32, f32, f32) = (16.0 / 255.0, 24.0 / 255.0, 40.0 / 255.0); // #101828
pub const COLOR_MUTED_TEXT: (f32, f32, f32) = (71.0 / 255.0, 84.0 / 255.0, 103.0 / 255.0); // #475467
pub const COLOR_BORDER: (f32, f32, f32) = (208.0 / 255.0, 213.0 / 255.0, 221.0 / 255.0); // #D0D5DD
pub const COLOR_BG_LIGHT: (f32, f32, f32) = (248.0 / 255.0, 249.0 / 255.0, 251.0 / 255.0); // #F8F9FB

// ----------------------------------------------------------------------------
// Helvetica ASCII Font Width Metrics (Standard Type 1 font units per 1000)
// ----------------------------------------------------------------------------
fn helvetica_char_units(c: char) -> f32 {
    match c {
        ' ' | '!' | ':' | ';' | '.' | ',' | '\'' | '`' | '|' => 278.0,
        '"' | 'i' | 'j' | 'l' => 278.0,
        'r' | 't' | 'f' | '-' => 333.0,
        '(' | ')' | '[' | ']' | '{' | '}' => 333.0,
        's' | 'c' | 'z' | 'J' => 500.0,
        'a' | 'b' | 'd' | 'e' | 'g' | 'h' | 'k' | 'n' | 'o' | 'p' | 'q' | 'u' | 'v' | 'x' | 'y' => {
            556.0
        }
        '0'..='9' | '$' => 556.0,
        'A' | 'B' | 'E' | 'F' | 'K' | 'P' | 'R' | 'S' | 'V' | 'X' | 'Y' | 'Z' => 667.0,
        'C' | 'D' | 'G' | 'H' | 'N' | 'O' | 'Q' | 'T' | 'U' => 722.0,
        'M' | 'W' => 833.0,
        'm' | 'w' => 833.0,
        '%' => 889.0,
        '@' => 1015.0,
        '=' | '+' | '<' | '>' => 584.0,
        _ => 556.0, // Default fallback
    }
}

pub fn text_width(text: &str, font_size: f32) -> f32 {
    let units: f32 = text.chars().map(helvetica_char_units).sum();
    units * font_size / 1000.0
}

pub fn truncate_text(text: &str, max_width: f32, font_size: f32) -> String {
    if text_width(text, font_size) <= max_width {
        return text.to_string();
    }
    let ellipsis = "...";
    let ellipsis_w = text_width(ellipsis, font_size);
    if ellipsis_w >= max_width {
        return ".".to_string();
    }
    let avail = max_width - ellipsis_w;
    let mut acc = String::new();
    for ch in text.chars() {
        if text_width(&format!("{}{}", acc, ch), font_size) > avail {
            break;
        }
        acc.push(ch);
    }
    format!("{}{}", acc.trim_end(), ellipsis)
}

/// Formats a raw metric compactly: 3 decimals normally, scientific notation for tiny
/// magnitudes such as calcium concentrations (e.g. 2.517e-4) that would otherwise print as 0.000.
pub fn format_metric(v: f64) -> String {
    if v != 0.0 && v.abs() < 0.01 {
        format!("{:.3e}", v)
    } else {
        format!("{:.3}", v)
    }
}

pub fn wrap_text(text: &str, max_width: f32, font_size: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut cur_line = String::new();
        for word in paragraph.split_whitespace() {
            if cur_line.is_empty() {
                cur_line = word.to_string();
            } else {
                let test_line = format!("{} {}", cur_line, word);
                if text_width(&test_line, font_size) <= max_width {
                    cur_line = test_line;
                } else {
                    lines.push(cur_line);
                    cur_line = word.to_string();
                }
            }
        }
        if !cur_line.is_empty() {
            lines.push(cur_line);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Encodes text as single-byte WinAnsi/Latin-1 bytes for the base-14 fonts.
///
/// No PDF escaping is done here: pdf-writer's `Str` already escapes `(`, `)` and `\`
/// when it serializes the string literal. Escaping here as well produced visible
/// backslashes such as `\(UTC\)`.
///
/// - one byte per character in 0x20..=0x7E and 0xA0..=0xFF
/// - `\n` becomes a space, `\r` is dropped
/// - C1 controls (0x80..=0x9F, which WinAnsi maps to other glyphs) and anything
///   outside Latin-1 become `?`
pub fn encode_winansi(s: &str) -> Vec<u8> {
    s.chars()
        .filter(|&c| c != '\r')
        .map(|c| match c {
            '\n' => b' ',
            c if (c as u32) < 0x80 || (0xA0..=0xFF).contains(&(c as u32)) => c as u8,
            _ => b'?',
        })
        .collect()
}

// ----------------------------------------------------------------------------
// Layout Engine State & Page Writer
// ----------------------------------------------------------------------------

struct PageContent {
    content: Content,
}

pub struct PdfLayout {
    pages: Vec<PageContent>,
    current_page_idx: usize,
    cursor_y: f32,
    active_section: Option<String>,
}

impl PdfLayout {
    pub fn new() -> Self {
        let first_page = PageContent {
            content: Content::new(),
        };
        Self {
            pages: vec![first_page],
            current_page_idx: 0,
            cursor_y: PAGE_HEIGHT - MARGIN_TOP,
            active_section: None,
        }
    }

    pub fn current_y(&self) -> f32 {
        self.cursor_y
    }

    fn current_content(&mut self) -> &mut Content {
        &mut self.pages[self.current_page_idx].content
    }

    pub fn set_active_section(&mut self, title: Option<&str>) {
        self.active_section = title.map(str::to_string);
    }

    pub fn ensure_space(&mut self, required_height: f32) {
        if self.cursor_y - required_height < MARGIN_BOTTOM {
            self.page_break();
        }
    }

    pub fn page_break(&mut self) {
        let new_page = PageContent {
            content: Content::new(),
        };
        self.pages.push(new_page);
        self.current_page_idx += 1;
        self.cursor_y = PAGE_HEIGHT - MARGIN_TOP;

        // If an active section header is set, repeat it at the top of the new page
        if let Some(sec) = &self.active_section {
            let title = format!("{} (continued)", sec);
            self.draw_section_header(&title);
        }
    }

    pub fn move_down(&mut self, dy: f32) {
        self.cursor_y -= dy;
    }

    // --- Drawing Primitives ---

    pub fn draw_text(
        &mut self,
        x: f32,
        y: f32,
        font: &str,
        size: f32,
        color: (f32, f32, f32),
        text: &str,
    ) {
        let bytes = encode_winansi(&sanitize_latin1(text));
        let c = self.current_content();
        c.save_state();
        c.set_fill_rgb(color.0, color.1, color.2);
        c.begin_text();
        c.set_font(Name(font.as_bytes()), size);
        c.next_line(x, y);
        c.show(Str(&bytes));
        c.end_text();
        c.restore_state();
    }

    pub fn draw_rect_filled(&mut self, x: f32, y: f32, w: f32, h: f32, color: (f32, f32, f32)) {
        let c = self.current_content();
        c.save_state();
        c.set_fill_rgb(color.0, color.1, color.2);
        c.rect(x, y, w, h);
        c.fill_nonzero();
        c.restore_state();
    }

    pub fn draw_rect_stroked(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: (f32, f32, f32),
        line_w: f32,
    ) {
        let c = self.current_content();
        c.save_state();
        c.set_stroke_rgb(color.0, color.1, color.2);
        c.set_line_width(line_w);
        c.rect(x, y, w, h);
        c.stroke();
        c.restore_state();
    }

    pub fn draw_line(
        &mut self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: (f32, f32, f32),
        line_w: f32,
    ) {
        let c = self.current_content();
        c.save_state();
        c.set_stroke_rgb(color.0, color.1, color.2);
        c.set_line_width(line_w);
        c.move_to(x1, y1);
        c.line_to(x2, y2);
        c.stroke();
        c.restore_state();
    }

    pub fn draw_section_header(&mut self, title: &str) {
        self.ensure_space(26.0);
        self.move_down(14.0);
        let y = self.cursor_y;
        self.draw_text(MARGIN_LEFT, y, "F2", 11.0, COLOR_DARK_TEXT, title);
        self.draw_line(
            MARGIN_LEFT,
            y - 4.0,
            MARGIN_LEFT + CONTENT_WIDTH,
            y - 4.0,
            COLOR_BORDER,
            0.75,
        );
        self.move_down(12.0);
    }
}

// ----------------------------------------------------------------------------
// Document Builder
// ----------------------------------------------------------------------------

pub fn generate_pdf(data: &ExportData) -> Result<Vec<u8>, AppError> {
    let mut layout = PdfLayout::new();

    // ========================================================================
    // 1. Header & Title Block
    // ========================================================================
    layout.draw_text(
        MARGIN_LEFT,
        layout.current_y() - 14.0,
        "F2",
        18.0,
        COLOR_DARK_TEXT,
        "CARDIVEX",
    );
    layout.draw_text(
        MARGIN_LEFT + 115.0,
        layout.current_y() - 12.0,
        "F1",
        10.0,
        COLOR_MUTED_TEXT,
        "| Cardiac TdP Risk Assessment Report",
    );

    layout.move_down(22.0);
    layout.draw_line(
        MARGIN_LEFT,
        layout.current_y(),
        MARGIN_LEFT + CONTENT_WIDTH,
        layout.current_y(),
        COLOR_BORDER,
        1.0,
    );
    layout.move_down(12.0);

    // Metadata Key-Value Grid (2 columns)
    let meta_y = layout.current_y();
    let col1_x = MARGIN_LEFT;
    let col2_x = MARGIN_LEFT + 260.0;

    layout.draw_text(col1_x, meta_y, "F2", 8.5, COLOR_MUTED_TEXT, "RECORD ID:");
    // Helvetica (F1), not Courier: Courier's short centered hyphen reads like a middle dot.
    layout.draw_text(
        col1_x + 65.0,
        meta_y,
        "F1",
        8.5,
        COLOR_DARK_TEXT,
        &data.prediction_id.to_string(),
    );

    layout.draw_text(
        col2_x,
        meta_y,
        "F2",
        8.5,
        COLOR_MUTED_TEXT,
        "TIMESTAMP (UTC):",
    );
    layout.draw_text(
        col2_x + 90.0,
        meta_y,
        "F1",
        8.5,
        COLOR_DARK_TEXT,
        &data.formatted_utc,
    );

    layout.move_down(13.0);
    let meta_y2 = layout.current_y();
    let input_method_label = data.input_method_label.as_str();
    layout.draw_text(
        col1_x,
        meta_y2,
        "F2",
        8.5,
        COLOR_MUTED_TEXT,
        "INPUT METHOD:",
    );
    layout.draw_text(
        col1_x + 75.0,
        meta_y2,
        "F1",
        8.5,
        COLOR_DARK_TEXT,
        input_method_label,
    );

    if let Some(drug) = &data.drug_name {
        layout.draw_text(
            col2_x,
            meta_y2,
            "F2",
            8.5,
            COLOR_MUTED_TEXT,
            "COMPOUND / DRUG:",
        );
        let trunc_drug = truncate_text(drug, 150.0, 8.5);
        layout.draw_text(
            col2_x + 95.0,
            meta_y2,
            "F1",
            8.5,
            COLOR_DARK_TEXT,
            &trunc_drug,
        );
    }
    layout.move_down(16.0);

    // ========================================================================
    // 2. Verdict Badge & Conformal Set
    // ========================================================================
    layout.set_active_section(Some("Classification & Uncertainty Set"));
    layout.draw_section_header("Classification & Uncertainty Set");

    let badge_h = 32.0;
    let badge_y = layout.current_y() - badge_h;
    let tier_color = match data.verdict.to_lowercase().as_str() {
        "low" => COLOR_LOW,
        "intermediate" => COLOR_INTER,
        "high" => COLOR_HIGH,
        _ => COLOR_MUTED_TEXT,
    };

    layout.draw_rect_filled(MARGIN_LEFT, badge_y, CONTENT_WIDTH, badge_h, COLOR_BG_LIGHT);
    layout.draw_rect_filled(MARGIN_LEFT, badge_y, 8.0, badge_h, tier_color);
    layout.draw_rect_stroked(
        MARGIN_LEFT,
        badge_y,
        CONTENT_WIDTH,
        badge_h,
        COLOR_BORDER,
        0.5,
    );

    let verdict_text = format!("PREDICTED RISK TIER: {}", data.verdict.to_uppercase());
    layout.draw_text(
        MARGIN_LEFT + 18.0,
        badge_y + 11.0,
        "F2",
        12.0,
        tier_color,
        &verdict_text,
    );

    let rec_text = format!("Recommended Action: {}", data.recommended_action);
    layout.draw_text(
        MARGIN_LEFT + 300.0,
        badge_y + 11.0,
        "F2",
        9.5,
        COLOR_DARK_TEXT,
        &rec_text,
    );

    layout.move_down(badge_h + 10.0);

    // Conformal parameters row
    let conf_y = layout.current_y();
    let set_str = if data.prediction_set.is_empty() {
        "Not recorded".to_string()
    } else {
        data.prediction_set.join(", ")
    };
    layout.draw_text(
        MARGIN_LEFT,
        conf_y,
        "F1",
        8.5,
        COLOR_MUTED_TEXT,
        "Prediction Set:",
    );
    layout.draw_text(
        MARGIN_LEFT + 68.0,
        conf_y,
        "F2",
        8.5,
        COLOR_DARK_TEXT,
        &set_str,
    );

    let amb_str = match data.is_ambiguous {
        Some(true) => "Yes (Ambiguous)",
        Some(false) => "No",
        None => "Not recorded",
    };
    layout.draw_text(
        MARGIN_LEFT + 200.0,
        conf_y,
        "F1",
        8.5,
        COLOR_MUTED_TEXT,
        "Ambiguous:",
    );
    layout.draw_text(
        MARGIN_LEFT + 255.0,
        conf_y,
        "F2",
        8.5,
        COLOR_DARK_TEXT,
        amb_str,
    );

    let ood_str = match data.out_of_distribution {
        Some(true) => "Yes (OOD)",
        Some(false) => "No (In-Distribution)",
        None => "Not recorded",
    };
    layout.draw_text(
        MARGIN_LEFT + 340.0,
        conf_y,
        "F1",
        8.5,
        COLOR_MUTED_TEXT,
        "Out-of-Distribution:",
    );
    layout.draw_text(
        MARGIN_LEFT + 430.0,
        conf_y,
        "F2",
        8.5,
        COLOR_DARK_TEXT,
        ood_str,
    );

    layout.move_down(18.0);

    // ========================================================================
    // 3. Tree Votes Proportional Vector Bar
    // ========================================================================
    layout.ensure_space(42.0);
    layout.draw_text(
        MARGIN_LEFT,
        layout.current_y(),
        "F2",
        9.0,
        COLOR_DARK_TEXT,
        "Ensemble Tree Vote Breakdown (400 trees):",
    );
    layout.move_down(7.0);

    let bar_h = 12.0;
    let bar_y = layout.current_y() - bar_h;
    let bar_w = CONTENT_WIDTH;
    const WHITE: (f32, f32, f32) = (1.0, 1.0, 1.0);

    // Pass 1: colored segments (Low, Intermediate, High), each labelled with its
    // percentage when it is wide enough to hold the text.
    let mut segments: Vec<(f32, f32)> = Vec::new(); // (x, width) of non-empty segments
    let mut current_x = MARGIN_LEFT;
    for (i, v) in data.votes.iter().enumerate() {
        let seg_w = (v.confidence as f32 * bar_w).clamp(0.0, bar_w);
        let col = match i {
            0 => COLOR_LOW,
            1 => COLOR_INTER,
            _ => COLOR_HIGH,
        };
        if seg_w > 0.0 {
            layout.draw_rect_filled(current_x, bar_y, seg_w, bar_h, col);
            if seg_w >= 34.0 {
                let pct = format!("{:.1}%", v.confidence * 100.0);
                let tx = current_x + (seg_w - text_width(&pct, 7.5)) / 2.0;
                layout.draw_text(tx, bar_y + 3.5, "F2", 7.5, WHITE, &pct);
            }
            segments.push((current_x, seg_w));
            current_x += seg_w;
        }
    }
    // Pass 2: thin white dividers between adjacent segments.
    for (x, _) in segments.iter().skip(1) {
        layout.draw_line(*x, bar_y, *x, bar_y + bar_h, WHITE, 1.0);
    }
    layout.draw_rect_stroked(MARGIN_LEFT, bar_y, bar_w, bar_h, COLOR_BORDER, 0.5);
    layout.move_down(bar_h + 12.0);

    // Vote legends
    let leg_y = layout.current_y();
    let leg_cols = [COLOR_LOW, COLOR_INTER, COLOR_HIGH];
    let mut leg_x = MARGIN_LEFT;
    for (i, v) in data.votes.iter().enumerate() {
        layout.draw_rect_filled(leg_x, leg_y, 7.0, 7.0, leg_cols[i]);
        let leg_txt = format!(
            "{}: {} votes ({:.1}%)",
            v.label,
            v.tree_votes,
            v.confidence * 100.0
        );
        layout.draw_text(leg_x + 11.0, leg_y, "F1", 8.0, COLOR_DARK_TEXT, &leg_txt);
        leg_x += 160.0;
    }
    layout.move_down(16.0);

    // ========================================================================
    // 4. Biomarkers Table
    // ========================================================================
    layout.set_active_section(Some("Electrophysiological Biomarkers"));
    layout.draw_section_header("Electrophysiological Biomarkers");

    let table_header_h = 16.0;
    // Raw control/test values only exist for Full Pipeline runs (from the simulator).
    let show_raw_cols = data.is_pipeline;
    layout.ensure_space(table_header_h + 16.0 * 11.0 + 10.0);

    // Render Table Header
    let draw_table_header = |l: &mut PdfLayout| {
        let y = l.current_y() - table_header_h;
        l.draw_rect_filled(
            MARGIN_LEFT,
            y,
            CONTENT_WIDTH,
            table_header_h,
            COLOR_BG_LIGHT,
        );
        l.draw_rect_stroked(
            MARGIN_LEFT,
            y,
            CONTENT_WIDTH,
            table_header_h,
            COLOR_BORDER,
            0.5,
        );

        l.draw_text(
            MARGIN_LEFT + 6.0,
            y + 4.5,
            "F2",
            8.0,
            COLOR_DARK_TEXT,
            "Biomarker Name",
        );
        l.draw_text(
            MARGIN_LEFT + 120.0,
            y + 4.5,
            "F2",
            8.0,
            COLOR_DARK_TEXT,
            "Ratio to Control",
        );
        l.draw_text(
            MARGIN_LEFT + 220.0,
            y + 4.5,
            "F2",
            8.0,
            COLOR_DARK_TEXT,
            "Delta vs Control (%)",
        );
        if show_raw_cols {
            l.draw_text(
                MARGIN_LEFT + 330.0,
                y + 4.5,
                "F2",
                8.0,
                COLOR_DARK_TEXT,
                "Control (Raw)",
            );
            l.draw_text(
                MARGIN_LEFT + 420.0,
                y + 4.5,
                "F2",
                8.0,
                COLOR_DARK_TEXT,
                "Test (Raw)",
            );
        }
        l.move_down(table_header_h);
    };

    draw_table_header(&mut layout);

    for (idx, b) in data.biomarkers.iter().enumerate() {
        let row_h = 14.5;
        layout.ensure_space(row_h);

        let row_y = layout.current_y() - row_h;
        if idx % 2 == 1 {
            layout.draw_rect_filled(MARGIN_LEFT, row_y, CONTENT_WIDTH, row_h, COLOR_BG_LIGHT);
        }
        layout.draw_rect_stroked(MARGIN_LEFT, row_y, CONTENT_WIDTH, row_h, COLOR_BORDER, 0.25);

        layout.draw_text(
            MARGIN_LEFT + 6.0,
            row_y + 3.5,
            "F2",
            8.0,
            COLOR_DARK_TEXT,
            &b.name,
        );

        let ratio_str = format!("{:.4}", b.ratio);
        layout.draw_text(
            MARGIN_LEFT + 120.0,
            row_y + 3.5,
            "F1",
            8.0,
            COLOR_DARK_TEXT,
            &ratio_str,
        );

        // No sign for exactly zero ("0.00%"); change_pct is snapped to 0 when it rounds to 0.00.
        let sign = if b.change_pct > 0.0 { "+" } else { "" };
        let delta_str = format!("{}{:.2}%", sign, b.change_pct);
        let delta_col = if b.change_pct.abs() > 20.0 {
            COLOR_HIGH
        } else {
            COLOR_DARK_TEXT
        };
        layout.draw_text(
            MARGIN_LEFT + 220.0,
            row_y + 3.5,
            "F1",
            8.0,
            delta_col,
            &delta_str,
        );

        if show_raw_cols {
            let ctrl_str = b
                .control_val
                .map(|v| format!("{:.4}", v))
                .unwrap_or_else(|| "-".to_string());
            layout.draw_text(
                MARGIN_LEFT + 330.0,
                row_y + 3.5,
                "F1",
                8.0,
                COLOR_MUTED_TEXT,
                &ctrl_str,
            );

            let raw_str = b
                .raw_val
                .map(|v| format!("{:.4}", v))
                .unwrap_or_else(|| "-".to_string());
            layout.draw_text(
                MARGIN_LEFT + 420.0,
                row_y + 3.5,
                "F1",
                8.0,
                COLOR_MUTED_TEXT,
                &raw_str,
            );
        }

        layout.move_down(row_h);
    }

    // The footnote baseline sits 12pt below the table so its glyphs (~5.5pt tall)
    // keep clear of the last row's border.
    layout.move_down(12.0);
    layout.draw_text(
        MARGIN_LEFT,
        layout.current_y(),
        "F1",
        7.5,
        COLOR_MUTED_TEXT,
        "Change is in magnitude relative to the drug-free control; unchanged ratio = 1.0, or -1.0 for vrest and max_dv.",
    );
    layout.move_down(16.0);

    // ========================================================================
    // 5. SHAP Feature Contributions
    // ========================================================================
    layout.set_active_section(Some("SHAP Feature Contributions"));
    layout.draw_section_header("SHAP Feature Contributions");

    if data.has_shap {
        let base_txt = match data.base_value {
            Some(bv) => format!("Base Value (Expected logit/output): {:.4}", bv),
            None => "Base Value (Expected logit/output): Not recorded".to_string(),
        };
        layout.draw_text(
            MARGIN_LEFT,
            layout.current_y(),
            "F1",
            8.5,
            COLOR_MUTED_TEXT,
            &base_txt,
        );
        layout.move_down(11.0);

        // SHAP explains the predicted class: positive pushes toward it, negative away from it.
        let tier_word = match data.verdict.as_str() {
            "Low" | "Intermediate" | "High" => data.verdict.as_str(),
            _ => "predicted tier",
        };
        let direction_note = format!(
            "Positive values push the prediction toward {}; negative values push it away.",
            tier_word
        );
        layout.draw_text(
            MARGIN_LEFT,
            layout.current_y(),
            "F1",
            7.5,
            COLOR_MUTED_TEXT,
            &direction_note,
        );
        layout.move_down(6.0);

        // Display top features with vector bars
        let max_shap_mag = data
            .shap_contributions
            .iter()
            .map(|s| s.value.abs() as f32)
            .fold(0.01f32, f32::max);

        let max_bar_len = 160.0;

        for s in data.shap_contributions.iter().take(11) {
            let item_h = 13.0;
            layout.ensure_space(item_h);
            let y = layout.current_y() - item_h;

            layout.draw_text(
                MARGIN_LEFT + 6.0,
                y + 2.5,
                "F1",
                8.0,
                COLOR_DARK_TEXT,
                &s.feature,
            );

            let val_str = format!("{:+.4}", s.value);
            layout.draw_text(
                MARGIN_LEFT + 100.0,
                y + 2.5,
                "F1",
                8.0,
                COLOR_DARK_TEXT,
                &val_str,
            );

            // Vector impact bar
            let bar_len =
                ((s.value.abs() as f32 / max_shap_mag) * max_bar_len).clamp(2.0, max_bar_len);
            let bar_col = if s.value >= 0.0 {
                COLOR_HIGH
            } else {
                COLOR_SHAP_NEG
            };

            layout.draw_rect_filled(MARGIN_LEFT + 180.0, y + 3.0, bar_len, 7.0, bar_col);

            let impact_lbl = if s.value >= 0.0 {
                format!("(toward {})", tier_word)
            } else {
                format!("(away from {})", tier_word)
            };
            layout.draw_text(
                MARGIN_LEFT + 185.0 + bar_len,
                y + 2.5,
                "F1",
                7.5,
                COLOR_MUTED_TEXT,
                &impact_lbl,
            );

            layout.move_down(item_h);
        }
    } else {
        layout.draw_text(
            MARGIN_LEFT,
            layout.current_y(),
            "F1",
            8.5,
            COLOR_MUTED_TEXT,
            "SHAP feature contributions were not generated for this run.",
        );
        layout.move_down(12.0);
    }

    layout.move_down(14.0);

    // ========================================================================
    // 6. Simulation Pipeline Details (If Pipeline Flow)
    // ========================================================================
    if data.is_pipeline {
        layout.set_active_section(Some("Simulation Engine & Multi-Dose Details"));
        layout.draw_section_header("Simulation Engine & Multi-Dose Details");

        let p_y = layout.current_y();
        if let Some(cmax) = data.cmax_nM {
            layout.draw_text(MARGIN_LEFT, p_y, "F1", 8.5, COLOR_MUTED_TEXT, "Cmax (nM):");
            layout.draw_text(
                MARGIN_LEFT + 60.0,
                p_y,
                "F2",
                8.5,
                COLOR_DARK_TEXT,
                &format!("{:.2}", cmax),
            );
        }

        if let Some(s) = data.sim_elapsed_s {
            layout.draw_text(
                MARGIN_LEFT + 180.0,
                p_y,
                "F1",
                8.5,
                COLOR_MUTED_TEXT,
                "Solver Duration:",
            );
            layout.draw_text(
                MARGIN_LEFT + 260.0,
                p_y,
                "F2",
                8.5,
                COLOR_DARK_TEXT,
                &format!("{:.1} s", s),
            );
        }
        layout.move_down(13.0);

        // Engine version gets its own row and wraps, so long values cannot overlap other labels.
        if let Some(eng) = &data.sim_engine_version {
            let value_x = MARGIN_LEFT + 75.0;
            // Width metrics are for regular Helvetica; the value is drawn bold (~10% wider),
            // so wrap against a slightly narrower width.
            let value_w = (MARGIN_LEFT + CONTENT_WIDTH - value_x) / 1.1;
            // Wrap at spaces; a single unbreakable token longer than the row is truncated.
            let lines: Vec<String> = wrap_text(eng, value_w, 8.5)
                .iter()
                .map(|l| truncate_text(l, value_w, 8.5))
                .collect();
            layout.ensure_space(11.0 * lines.len() as f32);
            layout.draw_text(
                MARGIN_LEFT,
                layout.current_y(),
                "F1",
                8.5,
                COLOR_MUTED_TEXT,
                "Engine Version:",
            );
            for line in &lines {
                layout.draw_text(
                    value_x,
                    layout.current_y(),
                    "F2",
                    8.5,
                    COLOR_DARK_TEXT,
                    line,
                );
                layout.move_down(11.0);
            }
            layout.move_down(2.0);
        } else {
            layout.move_down(3.0);
        }

        // Per-dose table if available
        if !data.per_dose.is_empty() {
            layout.ensure_space(30.0);
            layout.draw_text(
                MARGIN_LEFT,
                layout.current_y(),
                "F2",
                8.5,
                COLOR_DARK_TEXT,
                "Per-Dose Simulation Metrics:",
            );
            layout.move_down(12.0);

            // Column layout: dose label | first 4 raw metrics | simulation flags
            let metrics_x = MARGIN_LEFT + 110.0;
            let flags_x = MARGIN_LEFT + 395.0;
            let metrics_max_w = flags_x - metrics_x - 8.0;
            let flags_max_w = MARGIN_LEFT + CONTENT_WIDTH - flags_x;

            for pd in &data.per_dose {
                layout.ensure_space(14.0);
                let text_y = layout.current_y() - 10.0;
                let conc_lbl = pd
                    .conc_nM
                    .map(|c| format!(" ({:.1} nM)", c))
                    .unwrap_or_default();
                let dose_head = format!("Dose {}{}", pd.dose_label, conc_lbl);
                layout.draw_text(
                    MARGIN_LEFT + 6.0,
                    text_y,
                    "F2",
                    8.0,
                    COLOR_DARK_TEXT,
                    &truncate_text(&dose_head, metrics_x - MARGIN_LEFT - 10.0, 8.0),
                );

                let metric_summary: Vec<String> = pd
                    .metrics
                    .iter()
                    .take(4)
                    .map(|(k, v)| format!("{}={}", k, format_metric(*v)))
                    .collect();
                let met_str = truncate_text(&metric_summary.join("  |  "), metrics_max_w, 8.0);
                layout.draw_text(metrics_x, text_y, "F1", 8.0, COLOR_MUTED_TEXT, &met_str);

                if !pd.flags.is_empty() {
                    let raised: Vec<String> = pd
                        .flags
                        .iter()
                        .filter(|(_, n)| *n != 0)
                        .map(|(name, n)| format!("{}={}", name, n))
                        .collect();
                    let (flag_str, flag_col) = if raised.is_empty() {
                        ("Flags: none".to_string(), COLOR_MUTED_TEXT)
                    } else {
                        (format!("Flags: {}", raised.join(", ")), COLOR_HIGH)
                    };
                    layout.draw_text(
                        flags_x,
                        text_y,
                        "F1",
                        8.0,
                        flag_col,
                        &truncate_text(&flag_str, flags_max_w, 8.0),
                    );
                }

                layout.move_down(13.0);
            }
        }
        layout.move_down(10.0);
    }

    // ========================================================================
    // 7. Footers on Every Page
    // ========================================================================
    let total_pages = layout.pages.len();
    for page_idx in 0..total_pages {
        let c = &mut layout.pages[page_idx].content;
        c.save_state();

        // Footer divider
        c.set_stroke_rgb(COLOR_BORDER.0, COLOR_BORDER.1, COLOR_BORDER.2);
        c.set_line_width(0.75);
        c.move_to(MARGIN_LEFT, MARGIN_BOTTOM);
        c.line_to(MARGIN_LEFT + CONTENT_WIDTH, MARGIN_BOTTOM);
        c.stroke();

        // Page number (right aligned)
        let page_str = format!("Page {} of {}", page_idx + 1, total_pages);
        c.set_fill_rgb(COLOR_MUTED_TEXT.0, COLOR_MUTED_TEXT.1, COLOR_MUTED_TEXT.2);
        c.begin_text();
        c.set_font(Name(b"F1"), 8.0);
        c.next_line(MARGIN_LEFT + CONTENT_WIDTH - 60.0, MARGIN_BOTTOM - 12.0);
        c.show(Str(&encode_winansi(&page_str)));
        c.end_text();

        // Disclaimer & Model version note (left aligned)
        c.begin_text();
        c.set_font(Name(b"F1"), 7.5);
        c.next_line(MARGIN_LEFT, MARGIN_BOTTOM - 12.0);
        c.show(Str(
            b"Research decision-support tool. Not approved for standalone clinical diagnosis.",
        ));
        c.end_text();

        c.begin_text();
        c.set_font(Name(b"F1"), 7.0);
        c.next_line(MARGIN_LEFT, MARGIN_BOTTOM - 22.0);
        c.show(Str(b"ML model: 400-tree ensemble classifier (version not recorded). Generated on-demand by Cardivex."));
        c.end_text();

        c.restore_state();
    }

    // ========================================================================
    // 8. Assembly with pdf-writer
    // ========================================================================
    let mut pdf = Pdf::new();

    let mut next_ref_id: i32 = 1;
    let mut alloc_ref = || {
        let r = Ref::new(next_ref_id);
        next_ref_id += 1;
        r
    };

    let catalog_ref = alloc_ref();
    let page_tree_ref = alloc_ref();
    let font_helvetica = alloc_ref();
    let font_bold = alloc_ref();
    let font_courier = alloc_ref();

    let page_refs: Vec<Ref> = (0..total_pages).map(|_| alloc_ref()).collect();
    let stream_refs: Vec<Ref> = (0..total_pages).map(|_| alloc_ref()).collect();

    // Catalog & Page Tree
    pdf.catalog(catalog_ref).pages(page_tree_ref);
    pdf.pages(page_tree_ref)
        .kids(page_refs.iter().copied())
        .count(total_pages as i32);

    // Standard Type 1 Base-14 Fonts (No font embedding required)
    pdf.type1_font(font_helvetica)
        .base_font(Name(b"Helvetica"))
        .encoding_predefined(Name(b"WinAnsiEncoding"));

    pdf.type1_font(font_bold)
        .base_font(Name(b"Helvetica-Bold"))
        .encoding_predefined(Name(b"WinAnsiEncoding"));

    pdf.type1_font(font_courier)
        .base_font(Name(b"Courier"))
        .encoding_predefined(Name(b"WinAnsiEncoding"));

    // Pages & Streams
    for (idx, page_item) in layout.pages.into_iter().enumerate() {
        let mut page = pdf.page(page_refs[idx]);
        page.parent(page_tree_ref)
            .media_box(Rect::new(0.0, 0.0, PAGE_WIDTH, PAGE_HEIGHT))
            .contents(stream_refs[idx]);

        let mut res = page.resources();
        let mut fonts = res.fonts();
        fonts.pair(Name(b"F1"), font_helvetica);
        fonts.pair(Name(b"F2"), font_bold);
        fonts.pair(Name(b"F3"), font_courier);
        fonts.finish();
        res.finish();
        page.finish();

        let stream_bytes = page_item.content.finish();
        pdf.stream(stream_refs[idx], &stream_bytes);
    }

    Ok(pdf.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encode_winansi() {
        // Parentheses and backslashes pass through untouched (pdf-writer escapes them).
        assert_eq!(encode_winansi("Timestamp (UTC)"), b"Timestamp (UTC)".to_vec());
        assert_eq!(encode_winansi("a\\b"), b"a\\b".to_vec());
        // Latin-1 characters become ONE byte (not two UTF-8 bytes).
        assert_eq!(encode_winansi("é"), vec![0xE9]);
        assert_eq!(encode_winansi("°C"), vec![0xB0, b'C']);
        // Newline -> space, CR dropped.
        assert_eq!(encode_winansi("a\r\nb"), b"a b".to_vec());
        // Outside Latin-1 and C1 controls -> '?'.
        assert_eq!(encode_winansi("Δ😀"), b"??".to_vec());
        assert_eq!(encode_winansi("\u{0085}"), b"?".to_vec());
        // UUID hyphens stay ASCII 0x2D.
        assert_eq!(encode_winansi("54caaca5-f455"), b"54caaca5-f455".to_vec());
    }

    #[test]
    fn test_format_metric() {
        assert_eq!(format_metric(52.4230446), "52.423");
        assert_eq!(format_metric(-88.0121), "-88.012");
        assert_eq!(format_metric(0.0), "0.000");
        assert_eq!(format_metric(0.000251721), "2.517e-4");
    }
}
