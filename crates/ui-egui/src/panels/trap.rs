//! Trap panel (Object → Trap → Options…): 印刷套印补偿 (补漏白/胀缩扩缩) 的参数面板. It chooses a
//! printing process preset (which sets a sensible trap length) and an optional custom length, then
//! applies one of the four trap commands: Auto scans the whole document by default (全文档扫描, 只
//! 补偿颜色叠压的边缘), or the selection (局部手动), while Spread/Choke/Both always nudge the
//! selected shapes' edges. Each command is one undo step and only offsets the edges of the shapes
//! in scope (方案十一), leaving guides, clipping paths and text untouched.

use egui::Ui;
use serde_json::{Value, json};
use vectorcraft_doc::Unit;
use vectorcraft_doc::trapping::PROCESS_PRESETS;

use super::{pstate, set_pstate};
use crate::VectorcraftApp;
use crate::widgets;

/// The panel's dock id and Window-menu id.
pub const ID: &str = "trap";

/// Where Auto Trap scans: the whole document (全文档扫描) or only the selected objects. Manual
/// Spread/Choke/Both always work on the selection (局部微调 after a document-wide auto run).
#[derive(Clone, Copy, PartialEq, Eq)]
enum TrapScope {
    Document,
    Selection,
}

/// Per-panel state kept in egui memory: the chosen process preset, the custom trap length (in
/// points; 0: let the command use its own default) and the Auto scope. Shown in mm.
#[derive(Clone)]
struct TrapState {
    preset: usize,
    offset_pt: f64,
    scope: TrapScope,
}

impl Default for TrapState {
    fn default() -> Self {
        // 胶印·哑粉/厚卡纸 (the same preset TrapSpec's default comes from); empty length → default.
        let preset = 1;
        Self { preset, offset_pt: 0.0, scope: TrapScope::Document }
    }
}

fn run(app: &mut VectorcraftApp, cmd: &str, offset_pt: f64, scope: Option<&str>) {
    let mut params = serde_json::Map::new();
    if offset_pt > 0.0 {
        let mm = Unit::Millimeters.from_pt(offset_pt);
        params.insert("offset".into(), json!(format!("{:.2} mm", mm)));
    }
    if let Some(s) = scope {
        params.insert("scope".into(), json!(s));
    }
    if let Err(e) = app.run(cmd, Value::Object(params)) {
        app.ui.status = e;
    }
}

pub fn show(app: &mut VectorcraftApp, ui: &mut Ui) {
    let mut st = pstate::<TrapState>(ui.ctx(), "trap");
    widgets::section_header(ui, tl!("Trap"));
    widgets::dim_label(ui, tl!("浅色外胀、深色内收，明度接近时双向对半。仅偏移所选形状的边缘，不动字形。"));

    ui.horizontal(|ui| {
        ui.label(tl!("Process:"));
        let names: Vec<&str> = PROCESS_PRESETS.iter().map(|p| p.name).collect();
        if let Some(i) = widgets::dropdown_names(ui, "trap-preset", names[st.preset], &names, 168.0) {
            st.preset = i;
            st.offset_pt = Unit::Millimeters.to_pt(PROCESS_PRESETS[i].max_mm as f64);
        }
    });
    // A custom length overrides the preset's; empty (zero) means the command's own default.
    ui.horizontal(|ui| {
        widgets::dim_label(ui, tl!("Trap Length:"));
        if let Some(v) = widgets::num_field(ui, "trap-offset", (st.offset_pt > 0.0).then_some(st.offset_pt), Unit::Millimeters, 90.0) {
            st.offset_pt = v;
        }
    });

    let has_sel = app.session.active().is_some_and(|d| !d.selection.is_empty());
    if !has_sel && st.scope == TrapScope::Selection {
        widgets::dim_label(ui, tl!("Nothing selected for a local trap. Switch to Whole Document to scan the page."));
    }
    widgets::subheader(ui, tl!("Apply"));
    widgets::dim_label(ui, tl!("Auto scans:"));
    ui.horizontal(|ui| {
        for (value, label) in [(TrapScope::Document, tl!("Whole Document")), (TrapScope::Selection, tl!("Selection"))] {
            if ui.selectable_label(st.scope == value, label).clicked() && st.scope != value {
                st.scope = value;
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.scope(|ui| {
            if st.scope == TrapScope::Selection && !has_sel {
                ui.disable();
            }
            if widgets::flat_button(ui, tl!("Auto"), 84.0).clicked() {
                let scope = match st.scope {
                    TrapScope::Document => "document",
                    TrapScope::Selection => "selection",
                };
                run(app, "object.trap.auto", st.offset_pt, Some(scope));
            }
        });
        ui.scope(|ui| {
            if !has_sel {
                ui.disable();
            }
            for (label, cmd) in [("Spread", "object.trap.spread"), ("Choke", "object.trap.choke"), ("Both Ways", "object.trap.both")] {
                if widgets::flat_button(ui, tl!(label), 84.0).clicked() {
                    run(app, cmd, st.offset_pt, None);
                }
            }
        });
    });
    set_pstate(ui.ctx(), "trap", st);
}

/// The panel's ≡ menu: the four trap commands, with the panel's current length.
pub fn menu(app: &mut VectorcraftApp, ui: &mut Ui) {
    let st = pstate::<TrapState>(ui.ctx(), "trap");
    let has_sel = app.session.active().is_some_and(|d| !d.selection.is_empty());
    let auto_ok = st.scope == TrapScope::Document || has_sel;
    for (label, cmd, enabled) in [
        ("Auto Trap", "object.trap.auto", auto_ok),
        ("Spread", "object.trap.spread", has_sel),
        ("Choke", "object.trap.choke", has_sel),
        ("Both Ways", "object.trap.both", has_sel),
    ] {
        if widgets::menu_item(ui, tl!(label), enabled, false) {
            let scope = (cmd == "object.trap.auto").then(|| match st.scope {
                TrapScope::Document => "document",
                TrapScope::Selection => "selection",
            });
            run(app, cmd, st.offset_pt, scope);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_preset_is_the_lightproof_default() {
        let st = TrapState::default();
        assert_eq!(PROCESS_PRESETS[st.preset].name, "胶印·哑粉/厚卡纸");
        assert_eq!(st.offset_pt, 0.0, "an empty length lets the command use its own default");
    }
}
