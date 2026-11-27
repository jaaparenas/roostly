//! Reparto geométrico del árbol de splits en rectángulos.

use crate::workspace::{LayoutNode, PaneId, SplitDirection, SplitId};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneRect {
    pub pane: PaneId,
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DividerRect {
    pub split: SplitId,
    pub direction: SplitDirection,
    pub rect: Rect,
    /// Rectángulo del split que contiene al divisor (para calcular el ratio al arrastrar).
    pub container: Rect,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LayoutGeometry {
    pub panes: Vec<PaneRect>,
    pub dividers: Vec<DividerRect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// Grosor de la zona de arrastre (incluye el píxel visible).
    pub divider: f32,
    /// Ancho mínimo deseable de un panel.
    pub min_width: f32,
    /// Alto mínimo deseable de un panel.
    pub min_height: f32,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            divider: 6.0,
            min_width: 0.0,
            min_height: 0.0,
        }
    }
}

pub fn compute_layout(layout: &LayoutNode, viewport: Rect, metrics: &Metrics) -> LayoutGeometry {
    let mut out = LayoutGeometry::default();
    walk(layout, viewport, metrics, &mut out);
    out
}

fn walk(node: &LayoutNode, rect: Rect, metrics: &Metrics, out: &mut LayoutGeometry) {
    match node {
        LayoutNode::Pane { id, .. } => out.panes.push(PaneRect { pane: *id, rect }),
        LayoutNode::Split {
            id,
            direction,
            ratio,
            first,
            second,
        } => {
            let divider = metrics.divider.max(0.0);
            match direction {
                SplitDirection::Row => {
                    let usable = (rect.w - divider).max(0.0);
                    let ratio = clamp_ratio(*ratio, usable, metrics.min_width);
                    let left_w = usable * ratio;
                    let right_w = (usable - left_w).max(0.0);
                    let left = Rect::new(rect.x, rect.y, left_w, rect.h);
                    let right = Rect::new(rect.x + left_w + divider, rect.y, right_w, rect.h);
                    out.dividers.push(DividerRect {
                        split: *id,
                        direction: *direction,
                        rect: Rect::new(rect.x + left_w, rect.y, divider, rect.h),
                        container: rect,
                    });
                    walk(first, left, metrics, out);
                    walk(second, right, metrics, out);
                }
                SplitDirection::Column => {
                    let usable = (rect.h - divider).max(0.0);
                    let ratio = clamp_ratio(*ratio, usable, metrics.min_height);
                    let top_h = usable * ratio;
                    let bottom_h = (usable - top_h).max(0.0);
                    let top = Rect::new(rect.x, rect.y, rect.w, top_h);
                    let bottom = Rect::new(rect.x, rect.y + top_h + divider, rect.w, bottom_h);
                    out.dividers.push(DividerRect {
                        split: *id,
                        direction: *direction,
                        rect: Rect::new(rect.x, rect.y + top_h, rect.w, divider),
                        container: rect,
                    });
                    walk(first, top, metrics, out);
                    walk(second, bottom, metrics, out);
                }
            }
        }
    }
}

fn clamp_ratio(ratio: f32, usable: f32, min_extent: f32) -> f32 {
    let ratio = if ratio.is_finite() {
        ratio.clamp(0.1, 0.9)
    } else {
        0.5
    };
    if usable <= f32::EPSILON || min_extent <= 0.0 {
        return ratio;
    }
    let min_ratio = (min_extent / usable).clamp(0.0, 0.5);
    ratio.clamp(min_ratio, 1.0 - min_ratio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn leaf() -> LayoutNode {
        LayoutNode::Pane {
            id: Uuid::new_v4(),
            session: None,
            restore: None,
        }
    }

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 0.01, "{a} != {b}");
    }

    #[test]
    fn row_split_adds_up_to_viewport() {
        let pane = leaf();
        let pane_id = pane.pane_id().unwrap();
        let other = leaf();
        let node = LayoutNode::Split {
            id: Uuid::new_v4(),
            direction: SplitDirection::Row,
            ratio: 0.3,
            first: Box::new(pane),
            second: Box::new(other),
        };

        let geo = compute_layout(
            &node,
            Rect::new(0.0, 0.0, 1000.0, 500.0),
            &Metrics::default(),
        );
        assert_eq!(geo.panes.len(), 2);
        assert_eq!(geo.dividers.len(), 1);
        approx(geo.panes[0].rect.w, 298.2);
        approx(geo.panes[1].rect.x, 304.2);
        approx(geo.panes[1].rect.right(), 1000.0);
        assert_eq!(geo.panes[0].pane, pane_id);
    }

    #[test]
    fn nested_layout_keeps_all_panes_inside() {
        let node = LayoutNode::Split {
            id: Uuid::new_v4(),
            direction: SplitDirection::Row,
            ratio: 0.4,
            first: Box::new(leaf()),
            second: Box::new(LayoutNode::Split {
                id: Uuid::new_v4(),
                direction: SplitDirection::Column,
                ratio: 0.6,
                first: Box::new(leaf()),
                second: Box::new(leaf()),
            }),
        };

        let viewport = Rect::new(10.0, 20.0, 800.0, 600.0);
        let geo = compute_layout(&node, viewport, &Metrics::default());
        assert_eq!(geo.panes.len(), 3);
        assert_eq!(geo.dividers.len(), 2);
        for pane in &geo.panes {
            assert!(pane.rect.x >= viewport.x - 0.01);
            assert!(pane.rect.y >= viewport.y - 0.01);
            assert!(pane.rect.right() <= viewport.right() + 0.01);
            assert!(pane.rect.bottom() <= viewport.bottom() + 0.01);
        }
    }

    #[test]
    fn min_width_clamps_ratio() {
        let node = LayoutNode::Split {
            id: Uuid::new_v4(),
            direction: SplitDirection::Row,
            ratio: 0.1,
            first: Box::new(leaf()),
            second: Box::new(leaf()),
        };
        let metrics = Metrics {
            divider: 0.0,
            min_width: 300.0,
            min_height: 0.0,
        };
        let geo = compute_layout(&node, Rect::new(0.0, 0.0, 1000.0, 100.0), &metrics);
        approx(geo.panes[0].rect.w, 300.0);
        approx(geo.panes[1].rect.w, 700.0);
    }

    #[test]
    fn degenerate_viewport_does_not_panic() {
        let node = LayoutNode::Split {
            id: Uuid::new_v4(),
            direction: SplitDirection::Column,
            ratio: 0.5,
            first: Box::new(leaf()),
            second: Box::new(leaf()),
        };
        let geo = compute_layout(&node, Rect::new(0.0, 0.0, 0.0, 0.0), &Metrics::default());
        assert_eq!(geo.panes.len(), 2);
        assert!(geo.panes.iter().all(|pane| pane.rect.w == 0.0));
    }
}
