//! Trapping (Object → Trap): 印刷套印补偿 (补漏白/胀缩扩缩). Honours the `陷印方案` operating rules:
//! 浅色外胀 (spread), 深色内收 (choke), 明度接近则双向对半 (both), 深色永不明令外扩; 陷印量按
//! 工艺预设取小, 并由明度反差与细线宽度钳制. 每次执行在一份文档副本上改这几条边缘, 由
//! `edit_counted` 提交成一个可撤销步骤 (方案十一: 不动成品的其它部分, 只有边缘发生微量位移).

use serde_json::{Value, json};
use vectorcraft_color::Color;
use vectorcraft_doc::hit::{HitOptions, objects_at};
use vectorcraft_doc::trapping::{self, TrapDirection, TrapSpec};
use vectorcraft_doc::{Document, Node, NodeId, NodeKind};
use vectorcraft_geom::Point;
use vectorcraft_pathops as po;

use super::edit::selected_roots;
use super::overprint::edit_counted;
use super::pathops::{len_param, node_path};
use super::*;

/// 毫米 → 点 (Document 用点计距; 印前习惯用毫米给陷印量).
const MM_PT: f64 = 72.0 / 25.4;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "object.trap.auto",
            "Trap Auto",
            ["Object", "Trap"],
            None,
            "{offset?: pt (the trap length, limited by the process preset), scope?: \"document\"|\"selection\" (default: scan the whole document), ids?|id? (forces a local run on those objects)} scan the colour-on-colour overlaps and compensate them by luminance: 浅色外胀/深色内收/明度接近双向对半, by the lighter colour () → {changed: traps}",
            has_doc,
            |s, p| {
                let (scope, skip_empty_bg) = TrapScope::auto(p);
                run_trap(s, p, "object.trap.auto", scope, |doc, id, mine, spec| auto_delta(doc, id, mine, spec, skip_empty_bg))
            }
        ),
        cmd!(
            "object.trap.spread",
            "Trap Spread",
            ["Object", "Trap"],
            None,
            "{offset?: pt, ids?|id? (else the selection)} grow the selected shapes' outlines outward by the trap length (方案A: 浅色向深色胀) → {changed}",
            has_selection,
            |s, p| run_trap(s, p, "object.trap.spread", TrapScope::Selection, |_, _, _, _| base_len(p))
        ),
        cmd!(
            "object.trap.choke",
            "Trap Choke",
            ["Object", "Trap"],
            None,
            "{offset?: pt, ids?|id? (else the selection)} shrink the selected shapes' outlines inward by the trap length (方案B: 深色向内收) → {changed}",
            has_selection,
            |s, p| run_trap(s, p, "object.trap.choke", TrapScope::Selection, |_, _, _, _| -base_len(p))
        ),
        cmd!(
            "object.trap.both",
            "Trap Both Ways",
            ["Object", "Trap"],
            None,
            "{offset?: pt, ids?|id? (else the selection)} move each selected edge half the trap length toward its neighbour (方案C: 明度接近时双向对半) → {changed}",
            has_selection,
            |s, p| run_trap(s, p, "object.trap.both", TrapScope::Selection, |_, _, _, _| base_len(p) / 2.0)
        ),
    ]
}

/// The trap length in points: `offset` if given (a number or a length like `"0.1 mm"`), else the
/// default process amount (方案三), never above the preset's ceiling.
fn base_len(p: &Value) -> f64 {
    let spec = TrapSpec::default();
    let mm = spec.amount_mm.min(spec.max_mm) as f64;
    len_param(p, "offset").unwrap_or(mm * MM_PT).min(spec.max_mm as f64 * MM_PT)
}

/// The colour an edge traps with: a shape's solid fill (a mesh by its average point colour).
fn fill_color(n: &Node) -> Option<Color> {
    match &n.kind {
        NodeKind::Text(t) => t.first_style().fill.color(),
        NodeKind::Mesh(m) => {
            let k = m.points.len() as f32;
            let sum = m.points.iter().map(|p| p.color.to_rgb()).reduce(|a, c| [a[0] + c[0], a[1] + c[1], a[2] + c[2]])?;
            Some(Color::rgb(sum[0] / k, sum[1] / k, sum[2] / k))
        }
        _ => n.appearance.fill_paint().color(),
    }
}

/// Paintable shape ids (paths and compound paths; guides and clipping paths are skipped) of a
/// subtree, in paint order. Text is left alone: 陷印不动字形 (方案十一).
fn leaf_shape_ids(n: &Node, out: &mut Vec<NodeId>) {
    match &n.kind {
        NodeKind::Path { guide: true, .. } | NodeKind::Path { clipping: true, .. } => {}
        NodeKind::Path { .. } | NodeKind::Compound { .. } => out.push(n.id),
        NodeKind::Group { children, .. } | NodeKind::Layer { children, .. } => {
            for c in children {
                leaf_shape_ids(c, out);
            }
        }
        _ => {}
    }
}

/// Where an auto run scans. `Document` = the whole document (默认, 全文档扫描), `Selection` =
/// only the selected objects (局部手动). Local manual patches keep using the selection scope.
#[derive(Clone, Copy, PartialEq)]
enum TrapScope {
    Document,
    Selection,
}

impl TrapScope {
    /// Scope for Trap Auto: documents win unless the caller forces a local run (`ids` given, or
    /// `scope: "selection"`). The `skip_empty_bg` flag tells Auto not to touch objects that sit
    /// on empty paper (no other ink beneath them) — such edges have nothing to compensate.
    fn auto(p: &Value) -> (TrapScope, bool) {
        if ids_param(p, "ids").is_some() {
            return (TrapScope::Selection, false);
        }
        match p.get("scope").and_then(Value::as_str) {
            Some("selection") => (TrapScope::Selection, false),
            _ => (TrapScope::Document, true),
        }
    }
}

/// All paintable, selectable, visible, unlocked leaf shapes in the document (paint order).
fn doc_shape_ids(d: &Document) -> Vec<NodeId> {
    let mut ids = Vec::new();
    super::select::walk_selectable(d, None, |n| match &n.kind {
        NodeKind::Path { guide: true, .. } | NodeKind::Path { clipping: true, .. } => false,
        NodeKind::Path { .. } | NodeKind::Compound { .. } => {
            ids.push(n.id);
            false
        }
        _ => true,
    });
    ids
}

/// The colour immediately beneath `id` at a few points in its bounds: the first object in the
/// click stack that is not `id` itself and has a fill (Auto Trap's 深色参照).
fn background_color(doc: &Document, id: NodeId) -> Option<Color> {
    let n = doc.node(id)?;
    let b = n.geometric_bounds()?;
    let mut probes = vec![b.center()];
    for (fx, fy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75), (0.5, 0.25), (0.5, 0.75), (0.25, 0.5), (0.75, 0.5)] {
        probes.push(Point::new(b.x0 + b.width() * fx, b.y0 + b.height() * fy));
    }
    for pt in probes {
        for obj in objects_at(doc, pt, HitOptions::default(), None) {
            if obj == id {
                continue;
            }
            if let Some(c) = doc.node(obj).and_then(fill_color) {
                return Some(c);
            }
        }
    }
    None
}

/// The movement of an edge in points, per selected object, for Auto Trap: 明度优先决定方向
/// (浅胀深收), 工艺量限定幅度, 明度接近走双向对半. 没有可参照的底色时: 文档模式 (skip_no_bg)
/// 视为没有可补偿的套准边返回 0, 选中模式则按浅色外胀处理.
fn auto_delta(doc: &Document, id: NodeId, mine: Option<Color>, spec: &TrapSpec, skip_no_bg: bool) -> f64 {
    let Some(mine) = mine else { return 0.0 };
    let Some(bg) = background_color(doc, id) else {
        return if skip_no_bg { 0.0 } else { base_offset(spec) };
    };
    let amount_pt = trapping::amount(mine, bg, spec) as f64 * MM_PT;
    match trapping::direction(mine, bg, spec.equal_lightness) {
        TrapDirection::Both => amount_pt / 2.0,
        _ => {
            if mine.luminance() >= bg.luminance() {
                amount_pt
            } else {
                -amount_pt
            }
        }
    }
}

/// The configured process coal amount in points (used when Auto Trap finds no background).
fn base_offset(spec: &TrapSpec) -> f64 {
    (spec.amount_mm.min(spec.max_mm) as f64) * MM_PT
}

/// Run a trap: precompute each shape's signed edge move, then commit once (one undo step) by
/// offsetting its paint shapes' outlines in place. `choose` returns the per-object move in points
/// (0: skip). Grows (+offset) on spread/spread-side, insets (−offset) on choke. `scope` decides
/// what to scan: a document-wide scan offsets every colour-on-colour overlap in one step; the
/// selection scope only touches the chosen objects (局部手动).
fn run_trap(
    s: &mut Session,
    p: &Value,
    cmd: &str,
    scope: TrapScope,
    choose: impl Fn(&Document, NodeId, Option<Color>, &TrapSpec) -> f64,
) -> Result<Value> {
    let ids: Vec<NodeId> = match ids_param(p, "ids") {
        Some(v) => v,
        None => match scope {
            TrapScope::Selection => selected_roots(s)?,
            TrapScope::Document => doc_shape_ids(&s.doc()?.doc),
        },
    };
    if ids.is_empty() {
        return Err(bad(
            cmd,
            match scope {
                TrapScope::Selection => "select the objects to trap",
                TrapScope::Document => "no paintable shape found in the document to trap",
            },
        ));
    }
    let spec = TrapSpec::default();
    let doc = &s.doc()?.doc;
    let mut deltas = Vec::new();
    for id in &ids {
        let Some(n) = doc.node(*id) else { continue };
        let mine = fill_color(n);
        let d = choose(doc, *id, mine, &spec);
        deltas.push((*id, d));
    }
    let changed = edit_counted(s, "Trap", |d| {
        let mut changed = 0;
        for (id, delta) in &deltas {
            if delta.abs() <= f64::EPSILON {
                continue;
            }
            let mut leaves = Vec::new();
            if let Some(n) = d.node(*id) {
                leaf_shape_ids(n, &mut leaves);
            }
            for lid in &leaves {
                if let Some(n) = d.node_mut(*lid) {
                    if offset_node(n, *delta) {
                        changed += 1;
                    }
                }
            }
        }
        Ok(changed)
    })?;
    if changed == 0 {
        return Err(EngineError::Other(match scope {
            TrapScope::Selection => "Trap: offset collapsed the shapes or they have no paintable outline".into(),
            TrapScope::Document => "Trap: no colour-on-colour edge to compensate (objects sit on empty paper or are too small to offset)".into(),
        }));
    }
    Ok(json!({ "changed": changed }))
}

/// Replace `n`'s outline with its offset (`delta` points; + grows outward toward the neighbour,
/// − insets), keeping its appearance as one path. False when the offset leaves nothing (方案四:
/// 内缩超过形状).
fn offset_node(n: &mut Node, delta: f64) -> bool {
    let Some((path, rule)) = node_path(n) else { return false };
    let base = if matches!(n.kind, NodeKind::Compound { .. }) && path.is_closed() { po::normalize(&path, rule) } else { path };
    let off = po::offset_path(&base, delta, po::Join::Round, 4.0);
    if off.is_empty() {
        return false;
    }
    n.kind = NodeKind::Path { path: off, rule, live: None, clipping: false, guide: false };
    true
}
