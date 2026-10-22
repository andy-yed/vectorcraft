//! Trapping (补漏白 / 胀缩扩缩): the edge compensation that prevents the white gaps and colour
//! bleed of press misregistration between two adjacent colour blocks. Trapping is *not* a visual
//! rescale — it is a tiny move (spread/choke) of the colour edge only, never of the finished
//! artwork, so the two blocks still meet at their original boundary. This module is the single
//! place that decides *whether* to trap, *in which direction* and *by how much*, following the
//! `陷印方案` operating rules, so the engine commands, the panel and the tests share one truth.

use vectorcraft_color::Color;

/// Which way a trapping edge moves, from 明度优先 (浅色外胀 / 深色内收).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrapDirection {
    /// 浅色向外胀 (方案A): 浅色体积胀到深色上, 深色不动, 视觉上不易察觉.
    Spread,
    /// 深色向内收 (方案B): 深色边缘向内挖空, 用于镂空小字/阴字保护.
    Choke,
    /// 双向对半 (方案C): 明度几乎相同时, 两边各胀一半分摊.
    Both,
    /// 交点收尖 (方案七): 三色/四色交汇处把深色向内收尖, 避免多重陷印在交点堆墨.
    Spur,
}

/// 为什么这条边缘不做陷印 (方案二/六/十), 面板据此提示而不强做.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoTrapReason {
    /// 两色之一已是叠印 (方案二.1/八/十): 叠印优先级高于陷印, 二者不能同时生效.
    Overprint,
    /// 两色之间已有足够白边/间隔线, 套印误差不会撞出白缝 (方案二.3).
    Gap,
    /// 两色都带渐变或连续调 (方案六.2): 人工陷印会破坏渐变, 交给 RIP.
    Gradient,
    /// 图片内部或图片接图片 (方案二.4/六.2): 不做手工陷印.
    Image,
}

/// One side of an edge's paint in trap terms: a pure colour block spreads/chokes, a gradient
/// never spreads outward (方案六.1), an image is never trapped by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintKind {
    Solid,
    Gradient,
    Image,
}

/// 陷印量工艺预设 (方案三): 名字 + 允许的量范围. 由印刷方式、承印材料、机台套印精度决定.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrapProcessPreset {
    pub name: &'static str,
    pub min_mm: f32,
    pub max_mm: f32,
}

/// 方案三的预设表, 也给面板的工艺下拉用.
pub const PROCESS_PRESETS: &[TrapProcessPreset] = &[
    TrapProcessPreset { name: "胶印·铜版/书刊", min_mm: 0.05, max_mm: 0.125 },
    TrapProcessPreset { name: "胶印·哑粉/厚卡纸", min_mm: 0.10, max_mm: 0.15 },
    TrapProcessPreset { name: "柔印/不干胶/薄膜", min_mm: 0.15, max_mm: 0.30 },
    TrapProcessPreset { name: "丝印", min_mm: 0.20, max_mm: 0.40 },
];

/// 陷印参数 (胀缩量由工艺定, 不是越大越好; 再按对比度/细线钳制).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrapSpec {
    /// 基础陷印量 (mm), 落在所选工艺预设的 `TrapProcessPreset` 量程内更好.
    pub amount_mm: f32,
    /// 硬上限: 陷印量过大产生变色/脏边, 任何钳制都不越过它 (方案三、九).
    pub max_mm: f32,
    /// 明度差小于此值视为"明度接近", 启用双向对半 (方案C).
    pub equal_lightness: f32,
    /// 明度差大于此值视为高反差/高饱和相邻, 按原则九把陷印量收到 `contrast_floor_mm`.
    pub high_contrast: f32,
    /// 高反差时收敛到的陷印量下限 (方案九: 高反差处陷印量要偏小).
    pub contrast_floor_mm: f32,
}

impl Default for TrapSpec {
    fn default() -> Self {
        Self { amount_mm: 0.10, max_mm: 0.15, equal_lightness: 0.06, high_contrast: 0.5, contrast_floor_mm: 0.05 }
    }
}

/// 一条最终陷印: 位移发生在一侧色块上, `amount_mm` 是微量偏移量.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeTrap {
    /// 位移是否发生在 `_a` (第一条边) 那一侧; `false` 则发生在 `_b` 那一侧. 渐变对纯色时,
    /// 恒取纯色一侧 (方案六.1: 渐变不外扩).
    pub on_a: bool,
    pub direction: TrapDirection,
    pub amount_mm: f32,
}

/// 免陷印前置 (方案二/六/十): `Some` 表示这一对不应做陷印及原因, `None` 表示可以做.
pub fn should_trap(kind_a: PaintKind, kind_b: PaintKind, overprint_a: bool, overprint_b: bool) -> Option<NoTrapReason> {
    if overprint_a || overprint_b {
        // 叠印已经让上色印到下面, 再陷印会双重补偿; 叠印优先级高于陷印.
        Some(NoTrapReason::Overprint)
    } else if kind_a == PaintKind::Image || kind_b == PaintKind::Image {
        Some(NoTrapReason::Image)
    } else if kind_a == PaintKind::Gradient && kind_b == PaintKind::Gradient {
        Some(NoTrapReason::Gradient)
    } else {
        None
    }
}

/// 明度优先 (方案一/十): 较浅的一侧向外胀 (`Spread`), 深色不动; 明度几乎相同则双向对半
/// (`Both`). 深色永不明令外扩 —— 它比所有对手浅时才可能胀, 而更深的那个收回.
pub fn direction(a: Color, b: Color, equal_lightness: f32) -> TrapDirection {
    if (a.luminance() - b.luminance()).abs() <= equal_lightness { TrapDirection::Both } else { TrapDirection::Spread }
}

/// 陷印量 (方案三、九): 基础量在高反差/高饱和相邻处收敛到 `contrast_floor_mm`, 再从 `max_mm`
/// 封顶, 保证不超过该工艺允许的胀缩上限.
pub fn amount(a: Color, b: Color, spec: &TrapSpec) -> f32 {
    let diff = (a.luminance() - b.luminance()).abs();
    let raw = if diff >= spec.high_contrast { spec.amount_mm.min(spec.contrast_floor_mm) } else { spec.amount_mm };
    raw.clamp(0.0001, spec.max_mm)
}

/// 细线/小字保护 (方案四.2): 陷印量不能大于线条本身宽度的 1/3, 否则线被吃掉. 只在线宽已知
/// (0 < 宽度 < 当前量) 时钳制; 线宽未知时原样返回.
pub fn clamp_for_width(amount_mm: f32, line_width_mm: Option<f32>) -> f32 {
    match line_width_mm {
        Some(w) if w > 0.0 && w / 3.0 < amount_mm => w / 3.0,
        _ => amount_mm,
    }
}

/// 对一条相邻色块边缘做完整判定 (免陷印前置 → 方向 → 量), 返回可直接交给生成管线的一侧位移.
pub fn decide(
    a: Color,
    kind_a: PaintKind,
    overprint_a: bool,
    b: Color,
    kind_b: PaintKind,
    overprint_b: bool,
    spec: &TrapSpec,
    guide_line_width_mm: Option<f32>,
) -> Result<EdgeTrap, NoTrapReason> {
    if let Some(reason) = should_trap(kind_a, kind_b, overprint_a, overprint_b) {
        return Err(reason);
    }
    // 渐变对纯色: 位移恒在纯色一侧 (方案六.1: 渐变不外扩).
    if kind_a == PaintKind::Gradient && kind_b == PaintKind::Solid {
        return Ok(EdgeTrap { on_a: false, direction: TrapDirection::Spread, amount_mm: clamp_for_width(amount(b, a, spec), guide_line_width_mm) });
    }
    if kind_a == PaintKind::Solid && kind_b == PaintKind::Gradient {
        return Ok(EdgeTrap { on_a: true, direction: TrapDirection::Spread, amount_mm: clamp_for_width(amount(a, b, spec), guide_line_width_mm) });
    }
    // 纯色对纯色: 明度优先, 浅色一侧外胀; 明度接近则双向对半 (方案C, 生成时每侧各胀一半).
    let direction = direction(a, b, spec.equal_lightness);
    let try_side = |this: Color, other: Color, on_a: bool| {
        if this.luminance() >= other.luminance() { Some((on_a, clamp_for_width(amount(this, other, spec), guide_line_width_mm))) } else { None }
    };
    let (on_a, amount_mm) =
        try_side(a, b, true).or_else(|| try_side(b, a, false)).unwrap_or((true, clamp_for_width(spec.amount_mm, guide_line_width_mm)));
    Ok(EdgeTrap { on_a, direction, amount_mm })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> TrapSpec {
        TrapSpec::default()
    }

    #[test]
    fn should_trap_yields_to_overprint_and_images_and_gradients() {
        // 叠印优先 (方案二.1/八.3/十): 设了叠印陷印失效.
        assert_eq!(should_trap(PaintKind::Solid, PaintKind::Solid, true, false), Some(NoTrapReason::Overprint));
        // 图片内部不做手工陷印 (方案二.4/六.2).
        assert_eq!(should_trap(PaintKind::Image, PaintKind::Solid, false, false), Some(NoTrapReason::Image));
        // 渐变接渐变不做 (方案六.2).
        assert_eq!(should_trap(PaintKind::Gradient, PaintKind::Gradient, false, false), Some(NoTrapReason::Gradient));
        // 纯色对纯色、无叠印: 可以做.
        assert_eq!(should_trap(PaintKind::Solid, PaintKind::Solid, false, false), None);
    }

    #[test]
    fn lightness_puts_the_lighter_side_spread_and_close_goes_both() {
        let black = Color::cmyk(0.0, 0.0, 0.0, 1.0);
        let white = Color::WHITE;
        // 明度差明显: 浅色外胀 (方案A).
        assert_eq!(direction(white, black, spec().equal_lightness), TrapDirection::Spread);
        // 明度接近: 双向对半 (方案C).
        assert_eq!(direction(Color::rgb(0.9, 0.5, 0.5), Color::rgb(0.85, 0.5, 0.5), spec().equal_lightness), TrapDirection::Both);
    }

    #[test]
    fn rich_black_is_dark_and_gets_the_light_side_spread_into_it() {
        // 方案十: 实地纯黑 / 四色富黑都算深色, 彩色(浅)向黑色内胀, 黑不外扩.
        let red = Color::cmyk(0.0, 1.0, 1.0, 0.0);
        let rich_black = Color::cmyk(0.4, 0.4, 0.4, 1.0);
        let t = decide(red, PaintKind::Solid, false, rich_black, PaintKind::Solid, false, &spec(), None).unwrap();
        assert!(t.on_a, "红色较浅, 位移应发生在红色 a 一侧, 胀向富黑");
        assert_eq!(t.direction, TrapDirection::Spread);
    }

    #[test]
    fn gradient_never_spreads_the_trap_goes_on_the_solid_side() {
        let solid = Color::rgb(1.0, 0.0, 0.0);
        let gradient = Color::rgb(0.2, 0.2, 0.9);
        let t = decide(gradient, PaintKind::Gradient, false, solid, PaintKind::Solid, false, &spec(), None).unwrap();
        assert!(!t.on_a, "渐变在 a, 位移应在 b(纯色) 一侧");
        assert_eq!(t.direction, TrapDirection::Spread);
    }

    #[test]
    fn high_contrast_traps_smaller_and_thin_lines_are_protected() {
        let black = Color::BLACK;
        let white = Color::WHITE;
        let a = amount(white, black, &spec());
        assert!(a <= spec().contrast_floor_mm, "高反差取小(原则九), got {a}");
        // 细线: 陷印量 ≤ 线宽/3 (方案四.2).
        let t = decide(white, PaintKind::Solid, false, black, PaintKind::Solid, false, &spec(), Some(0.15)).unwrap();
        assert!(t.amount_mm <= 0.15 / 3.0 + 1e-6, "陷印量不得大于线宽1/3");
    }
}
